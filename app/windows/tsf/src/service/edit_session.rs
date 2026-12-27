use super::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::{VT_UNKNOWN, VariantClear};
use windows::Win32::UI::TextServices::{
    GUID_PROP_INPUTSCOPE, IS_CHINESE_FULLWIDTH, IS_CHINESE_HALFWIDTH, IS_TEXT, ITfInputScope,
    ITfThreadMgrEx, InputScope, TF_ES_SYNC, TF_TMF_SECUREMODE, TS_SD_LOADING, TS_SD_READONLY,
    TS_SS_DISJOINTSEL, TS_SS_NOHIDDENTEXT, TS_SS_REGIONS, TS_SS_TRANSITORY,
};
use yivacy_ipc::engine::MAX_HOST_LEFT_CONTEXT_UTF16;

struct ScopeGuard<F: FnOnce()>(Option<F>);

impl<F: FnOnce()> ScopeGuard<F> {
    fn new(cleanup: F) -> Self {
        Self(Some(cleanup))
    }
}

impl<F: FnOnce()> Drop for ScopeGuard<F> {
    fn drop(&mut self) {
        if let Some(cleanup) = self.0.take() {
            cleanup();
        }
    }
}

type EditCallback = Box<dyn FnOnce(u32) -> windows::core::Result<()>>;

#[implement(ITfEditSession)]
struct ClosureEditSession {
    run: RefCell<Option<EditCallback>>,
    _lifetime: ObjectLifetime,
}

impl ClosureEditSession {
    fn into_interface(
        run: impl FnOnce(u32) -> windows::core::Result<()> + 'static,
    ) -> ITfEditSession {
        Self {
            run: RefCell::new(Some(Box::new(run))),
            _lifetime: ObjectLifetime::new(),
        }
        .into()
    }
}

pub(super) enum UpdateOutcome {
    Applied(RECT),
    Deferred,
}

pub(super) fn com_identity<T: Interface>(object: &T) -> usize {
    object.cast::<IUnknown>().map_or_else(
        |_| object.as_raw() as usize,
        |unknown| unknown.as_raw() as usize,
    )
}

impl ITfEditSession_Impl for ClosureEditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> windows::core::Result<()> {
        guard_com("ITfEditSession.DoEditSession", || {
            let Some(run) = self.run.borrow_mut().take() else {
                return Ok(());
            };
            run(ec)
        })
    }
}

#[implement(windows::Win32::UI::TextServices::ITfCompositionSink)]
struct CompositionSink {
    composition: std::rc::Weak<RefCell<CompositionSlot>>,
    state: Weak<SharedState>,
    context_key: usize,
    _lifetime: ObjectLifetime,
}

#[implement(ITfTextLayoutSink, ITfTextEditSink)]
struct TextLayoutSink {
    composition: Rc<RefCell<CompositionSlot>>,
    state: Weak<SharedState>,
    context_key: usize,
    thread_id: u32,
    _lifetime: ObjectLifetime,
}

fn can_request_anchor_on_layout_change(
    layout_code: TfLayoutCode,
    has_composition: bool,
    in_own_edit: bool,
    anchor_session_pending: bool,
) -> bool {
    layout_code != TF_LC_DESTROY && has_composition && !in_own_edit && !anchor_session_pending
}

impl ITfTextLayoutSink_Impl for TextLayoutSink_Impl {
    fn OnLayoutChange(
        &self,
        context: Ref<ITfContext>,
        layout_code: TfLayoutCode,
        _view: Ref<ITfContextView>,
    ) -> windows::core::Result<()> {
        guard_com("ITfTextLayoutSink.OnLayoutChange", || {
            let context = context.ok()?;
            let composition = {
                let mut slot = self.composition.borrow_mut();
                if !can_request_anchor_on_layout_change(
                    layout_code,
                    slot.composition.is_some(),
                    slot.in_own_edit,
                    slot.anchor_session_pending,
                ) {
                    return Ok(());
                }
                let Some(composition) = slot.composition.clone() else {
                    return Ok(());
                };
                slot.anchor_session_pending = true;
                composition
            };
            let pending_guard = ScopeGuard::new({
                let slot = Rc::clone(&self.composition);
                move || slot.borrow_mut().anchor_session_pending = false
            });
            let session = ClosureEditSession::into_interface({
                let context = context.clone();
                let composition_slot = Rc::clone(&self.composition);
                let state = self.state.clone();
                let context_key = self.context_key;
                move |ec| {
                    drop(pending_guard);
                    if !is_current_composition(&composition_slot, &composition) {
                        return Ok(());
                    }
                    let cursor = composition_slot.borrow().cursor_utf16;
                    let caret_range = composition_caret_range(ec, &composition, cursor)?;
                    let full_range = unsafe { composition.GetRange() }.ok();
                    let previous = composition_slot.borrow().anchor;
                    if let Some(rect) = measure_composition_anchor(
                        ec,
                        &context,
                        &caret_range,
                        full_range.as_ref(),
                        previous,
                    ) {
                        if !is_current_composition(&composition_slot, &composition) {
                            return Ok(());
                        }
                        composition_slot.borrow_mut().anchor = rect;
                        if let Some(state) = state.upgrade() {
                            state.send_candidate_anchor_if_current(context_key, rect);
                        }
                    }
                    Ok(())
                }
            });
            unsafe {
                context
                    .RequestEditSession(self.thread_id, &session, TF_ES_READ | TF_ES_ASYNC)?
                    .ok()?;
            }
            Ok(())
        })
    }
}

impl ITfTextEditSink_Impl for TextLayoutSink_Impl {
    fn OnEndEdit(
        &self,
        pic: Ref<ITfContext>,
        ecreadonly: u32,
        peditrecord: Ref<ITfEditRecord>,
    ) -> windows::core::Result<()> {
        guard_com("ITfTextEditSink.OnEndEdit", || {
            let Ok(context) = pic.ok() else {
                return Ok(());
            };
            let Ok(edit_record) = peditrecord.ok() else {
                return Ok(());
            };
            let active_composition = {
                let slot = self.composition.borrow();
                if slot.in_own_edit {
                    return Ok(());
                }
                let Some(composition) = slot.composition.clone() else {
                    return Ok(());
                };
                composition
            };
            if unsafe { edit_record.GetSelectionStatus() }.is_ok_and(|changed| !changed.as_bool()) {
                return Ok(());
            }
            let Ok(comp_range) = (unsafe { active_composition.GetRange() }) else {
                return Ok(());
            };
            if matches!(
                selection_in_composition(context, ecreadonly, &comp_range),
                Ok(false)
            ) && let Some(state) = self.state.upgrade()
            {
                state.end_session(
                    Some(self.context_key),
                    super::composition::EndSessionDisposition::TeardownCached,
                    false,
                    "selection_left_composition",
                );
            }
            Ok(())
        })
    }
}

fn selection_in_composition(
    context: &ITfContext,
    ec: u32,
    range: &ITfRange,
) -> windows::core::Result<bool> {
    let selection = default_selection_range(context, ec)?;
    // SAFETY: both ranges belong to the context locked by this edit cookie.
    unsafe {
        Ok(selection.CompareStart(ec, range, TF_ANCHOR_START)? >= 0
            && selection.CompareEnd(ec, range, TF_ANCHOR_END)? <= 0)
    }
}

fn default_selection_range(context: &ITfContext, ec: u32) -> windows::core::Result<ITfRange> {
    default_selection(context, ec).map(|(range, _)| range)
}

fn default_selection(context: &ITfContext, ec: u32) -> windows::core::Result<(ITfRange, bool)> {
    let mut selections = [TF_SELECTION {
        range: std::mem::ManuallyDrop::new(None),
        style: TF_SELECTIONSTYLE {
            ase: TF_AE_NONE,
            fInterimChar: false.into(),
        },
    }];
    let mut fetched = 0;
    unsafe { context.GetSelection(ec, TF_DEFAULT_SELECTION, &mut selections, &mut fetched) }?;
    if fetched == 0 {
        return Err(windows::core::Error::from_hresult(E_FAIL));
    }
    unsafe { std::mem::ManuallyDrop::take(&mut selections[0].range) }
        .map(|range| (range, selections[0].style.fInterimChar.as_bool()))
        .ok_or_else(|| windows::core::Error::from_hresult(E_FAIL))
}

/// Trial: try one synchronous, read-only lock. Nothing crosses the cookie
/// boundary except this bounded text value, and no IPC occurs under the lock.
pub(super) fn read_surrounding_prefix(
    state: &SharedState,
    context: &ITfContext,
    key: usize,
) -> String {
    let generation = state.generation.get();
    let still_current = || can_read_surrounding_prefix(state, key, generation);
    let manager = state.thread_manager.borrow().clone();
    let public_session = manager
        .and_then(|manager| manager.cast::<ITfThreadMgrEx>().ok())
        .and_then(|manager| unsafe { manager.GetActiveFlags() }.ok())
        .is_some_and(|flags| flags & TF_TMF_SECUREMODE == 0);
    if !public_session || !still_current() {
        return String::new();
    }
    let output = Rc::new(RefCell::new(String::new()));
    let in_flight = Rc::new(Cell::new(true));
    let session = ClosureEditSession::into_interface({
        let (context, output) = (context.clone(), Rc::clone(&output));
        let (state, in_flight) = (state.self_weak.clone(), Rc::clone(&in_flight));
        move |ec| {
            if !in_flight.get() {
                return Ok(());
            }
            *output.borrow_mut() = read_public_prefix(&context, ec, || {
                in_flight.get()
                    && state
                        .upgrade()
                        .is_some_and(|state| can_read_surrounding_prefix(&state, key, generation))
            })
            .unwrap_or_default();
            Ok(())
        }
    });
    let request_guard = ScopeGuard::new(|| in_flight.set(false));
    let result = unsafe {
        context.RequestEditSession(state.thread_id.get(), &session, TF_ES_READ | TF_ES_SYNC)
    };
    drop(request_guard);
    // Strict S_OK prevents accepting an asynchronous or rejected lock. Never retry.
    if !result.is_ok_and(|status| status == windows::Win32::Foundation::S_OK) || !still_current() {
        return String::new();
    }
    output.take()
}

fn can_read_surrounding_prefix(state: &SharedState, key: usize, generation: u64) -> bool {
    // Focus queries may themselves reenter the host; check local state afterward.
    state
        .focused_context()
        .is_some_and(|focus| com_identity(&focus) == key)
        && state.generation.get() == generation
        && state.is_active_context(key)
        && !state.pending_disabled_cancellation.get()
        && !state.has_pending_edits()
}

fn is_public_text_scope(scopes: &[InputScope]) -> bool {
    // Do not infer safety from IS_DEFAULT, NOHIDDENTEXT, or the process name.
    // Password/PIN/private and any unknown or mixed scope fail closed.
    matches!(
        scopes,
        [IS_TEXT | IS_CHINESE_FULLWIDTH | IS_CHINESE_HALFWIDTH]
    )
}

fn read_public_prefix(
    context: &ITfContext,
    ec: u32,
    still_current: impl FnOnce() -> bool,
) -> Option<String> {
    let status = unsafe { context.GetStatus() }.ok()?;
    if status.dwDynamicFlags & (TS_SD_READONLY | TS_SD_LOADING) != 0
        || status.dwStaticFlags & (TS_SS_DISJOINTSEL | TS_SS_REGIONS | TS_SS_TRANSITORY) != 0
        || status.dwStaticFlags & TS_SS_NOHIDDENTEXT == 0
    {
        return None;
    }
    let (range, interim) = default_selection(context, ec).ok()?;
    if interim || !unsafe { range.IsEmpty(ec) }.ok()?.as_bool() {
        return None;
    }
    let property = unsafe { context.GetAppProperty(&GUID_PROP_INPUTSCOPE) }.ok()?;
    let scope_allowed = || {
        let Ok(mut value) = (unsafe { property.GetValue(ec, &range) }) else {
            return false;
        };
        // SAFETY: GetValue initialized the VARIANT; access the union member
        // only for VT_UNKNOWN and release the owned value after QueryInterface.
        let scope = unsafe {
            let raw = &*value.Anonymous.Anonymous;
            (raw.vt == VT_UNKNOWN)
                .then(|| {
                    (*raw.Anonymous.punkVal)
                        .as_ref()?
                        .cast::<ITfInputScope>()
                        .ok()
                })
                .flatten()
        };
        let _ = unsafe { VariantClear(&mut value) };
        let Some(scope) = scope else { return false };
        let (mut scopes, mut count) = (std::ptr::null_mut(), 0);
        let result = unsafe { scope.GetInputScopes(&mut scopes, &mut count) };
        // SAFETY: Read only the first result when exactly one item is returned.
        let allowed = result.is_ok()
            && count == 1
            && !scopes.is_null()
            && is_public_text_scope(std::slice::from_ref(unsafe { &*scopes }));
        unsafe { CoTaskMemFree(Some(scopes.cast())) };
        allowed
    };
    if !scope_allowed() {
        return None;
    }
    let mut shifted = 0;
    unsafe {
        range.ShiftStart(
            ec,
            -(MAX_HOST_LEFT_CONTEXT_UTF16 as i32),
            &mut shifted,
            std::ptr::null(),
        )
    }
    .ok()?;
    if !(-(MAX_HOST_LEFT_CONTEXT_UTF16 as i32)..0).contains(&shifted)
        || !scope_allowed()
        || !still_current()
    {
        return None;
    }
    let mut text = [0u16; MAX_HOST_LEFT_CONTEXT_UTF16];
    let mut read = 0;
    unsafe { range.GetText(ec, 0, &mut text, &mut read) }.ok()?;
    // Reject partial or embedded-object reads rather than guessing the caret boundary.
    if read != shifted.unsigned_abs() {
        return None;
    }
    decode_prefix(text.get(..read as usize)?)
}

fn decode_prefix(text: &[u16]) -> Option<String> {
    // Moving a fixed number of UTF-16 units can land on a low surrogate.
    let text = if matches!(text.first(), Some(0xdc00..=0xdfff)) {
        &text[1..]
    } else {
        text
    };
    if text.contains(&0) || text.contains(&0xfffc) {
        return None;
    }
    String::from_utf16(text).ok()
}

fn is_current_composition(
    slot: &Rc<RefCell<CompositionSlot>>,
    composition: &ITfComposition,
) -> bool {
    let expected = com_identity(composition);
    slot.borrow()
        .composition
        .as_ref()
        .is_some_and(|current| com_identity(current) == expected)
}

pub(super) fn advise_layout_sink(
    context: &ITfContext,
    composition: Rc<RefCell<CompositionSlot>>,
    state: Weak<SharedState>,
    context_key: usize,
    thread_id: u32,
) -> windows::core::Result<(ITfSource, u32, Option<u32>)> {
    let source: ITfSource = context.cast()?;
    let sink: ITfTextLayoutSink = TextLayoutSink {
        composition,
        state,
        context_key,
        thread_id,
        _lifetime: ObjectLifetime::new(),
    }
    .into();
    let unknown: IUnknown = sink.cast()?;
    let cookie = unsafe { source.AdviseSink(&ITfTextLayoutSink::IID, &unknown) }?;
    let edit_cookie = unsafe { source.AdviseSink(&ITfTextEditSink::IID, &unknown) }.ok();
    Ok((source, cookie, edit_cookie))
}

impl windows::Win32::UI::TextServices::ITfCompositionSink_Impl for CompositionSink_Impl {
    fn OnCompositionTerminated(
        &self,
        _ec: u32,
        composition: Ref<ITfComposition>,
    ) -> windows::core::Result<()> {
        guard_com("ITfCompositionSink.OnCompositionTerminated", || {
            let Ok(terminated) = composition.ok() else {
                return Ok(());
            };
            let terminated_identity = com_identity(terminated);
            let is_current = if let Some(slot) = self.composition.upgrade() {
                let mut slot = slot.borrow_mut();
                let is_current = slot
                    .composition
                    .as_ref()
                    .is_some_and(|current| com_identity(current) == terminated_identity);
                if is_current {
                    slot.composition = None;
                    slot.generation = slot.generation.wrapping_add(1);
                    slot.in_own_edit = false;
                    slot.anchor_session_pending = false;
                }
                is_current
            } else {
                false
            };
            if is_current && let Some(state) = self.state.upgrade() {
                state.on_composition_terminated(self.context_key);
            }
            Ok(())
        })
    }
}

fn enter_own_edit(composition: &RefCell<CompositionSlot>) -> impl Drop + '_ {
    let previous = std::mem::replace(&mut composition.borrow_mut().in_own_edit, true);
    ScopeGuard::new(move || composition.borrow_mut().in_own_edit = previous)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EditKind {
    Update {
        force_async: bool,
    },
    Teardown,
    /// The host disabled input; cancel without forcing an asynchronous lock.
    CancelDisabled,
}

impl EditKind {
    fn is_teardown(self) -> bool {
        !matches!(self, Self::Update { .. })
    }

    fn force_async(self) -> bool {
        matches!(self, Self::Teardown | Self::Update { force_async: true })
    }
}

fn should_place_caret(kind: EditKind, selection_inside: Option<bool>) -> bool {
    selection_inside.unwrap_or(!kind.is_teardown())
}

pub(super) struct EditRequest {
    pub(super) context: ITfContext,
    pub(super) edit: TextEdit,
    pub(super) symbol: Option<char>,
    pub(super) composition: Rc<RefCell<CompositionSlot>>,
    pub(super) kind: EditKind,
    pub(super) state: Weak<SharedState>,
    pub(super) context_key: usize,
}

fn track_pending_edit(state: &Weak<SharedState>) -> (u32, impl Drop + 'static) {
    let thread_id = if let Some(shared) = state.upgrade() {
        shared.begin_pending_edit();
        shared.thread_id.get()
    } else {
        0
    };
    let state = state.clone();
    (
        thread_id,
        ScopeGuard::new(move || {
            if let Some(shared) = state.upgrade() {
                shared.finish_pending_edit();
            }
        }),
    )
}

pub(super) fn request_update(request: EditRequest) -> windows::core::Result<UpdateOutcome> {
    let kind = request.kind;
    let composition = Rc::clone(&request.composition);
    if kind != EditKind::CancelDisabled {
        let preedit_utf16_len = request.edit.preedit.encode_utf16().count() as u32;
        composition.borrow_mut().cursor_utf16 = request.edit.cursor_utf16.min(preedit_utf16_len);
    }
    let asynchronous = kind.force_async()
        || request
            .state
            .upgrade()
            .is_some_and(|shared| shared.has_pending_edits());
    let _own_edit =
        (!asynchronous && kind != EditKind::CancelDisabled).then(|| enter_own_edit(&composition));
    let flags = TF_ES_READWRITE
        | if asynchronous {
            TF_ES_ASYNC
        } else {
            TF_ES_ASYNCDONTCARE
        };
    let context = request.context.clone();
    let state = &request.state;
    let composition_generation = composition.borrow().generation;
    let (thread_id, pending_guard) = track_pending_edit(state);
    let sync_in_flight = Rc::new(Cell::new(true));
    let session = ClosureEditSession::into_interface({
        let sync_in_flight = Rc::clone(&sync_in_flight);
        move |ec| {
            tsf_log!(Debug, "DoEditSession entered");
            let EditRequest {
                state,
                composition,
                edit,
                kind,
                context_key,
                ..
            } = &request;
            let context_key = *context_key;
            let is_teardown = kind.is_teardown();
            let run_edit = state.upgrade().is_some_and(|shared| {
                shared.should_run_async_edit(
                    context_key,
                    composition,
                    composition_generation,
                    is_teardown,
                )
            });
            let result = if run_edit {
                let _own_edit = enter_own_edit(composition);
                apply_update(ec, &request)
            } else {
                Ok(())
            };
            if !sync_in_flight.get() {
                if !is_teardown && let Some(shared) = state.upgrade().filter(|_| run_edit) {
                    // Completion may tear this composition down reentrantly.
                    let anchor = composition.borrow().anchor;
                    shared.complete_async_edit(
                        context_key,
                        composition,
                        composition_generation,
                        edit,
                        anchor,
                        result.is_ok(),
                    );
                }
                if let Err(error) = &result {
                    tsf_error("asynchronous edit session", error);
                }
            }
            drop(pending_guard);
            result
        }
    });
    let _in_flight_guard = ScopeGuard::new({
        let sync_in_flight = Rc::clone(&sync_in_flight);
        move || sync_in_flight.set(false)
    });
    let result = unsafe { context.RequestEditSession(thread_id, &session, flags) }?;
    if result.is_err() {
        let error = windows::core::Error::from_hresult(result);
        if kind != EditKind::CancelDisabled {
            tsf_error("RequestEditSession edit session", &error);
        }
        return Err(error);
    }
    if result == TF_S_ASYNC {
        Ok(UpdateOutcome::Deferred)
    } else {
        Ok(UpdateOutcome::Applied(composition.borrow().anchor))
    }
}

fn apply_display_attribute(
    context: &ITfContext,
    ec: u32,
    range: &ITfRange,
) -> windows::core::Result<()> {
    let atom = register_composition_attribute()?;
    let property: ITfProperty = unsafe { context.GetProperty(&GUID_PROP_ATTRIBUTE)? };
    let value = variant_i4(atom as i32);
    unsafe { property.SetValue(ec, range, &value)? };
    Ok(())
}

fn clear_display_attribute(context: &ITfContext, ec: u32, range: &ITfRange) {
    if let Ok(property) = unsafe { context.GetProperty(&GUID_PROP_ATTRIBUTE) } {
        let _ = unsafe { property.Clear(ec, range) };
    }
}

/// Registers the composition attribute through TSF's COM-independent manager.
///
/// The GUID is a compile-time constant and the atom is stable for the process,
/// so the registration runs once instead of on every preedit update.
fn register_composition_attribute() -> windows::core::Result<u32> {
    static ATOM: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    if let Some(atom) = ATOM.get() {
        return Ok(*atom);
    }
    #[cfg_attr(
        target_arch = "x86",
        link(name = "msctf", kind = "raw-dylib", import_name_type = "undecorated")
    )]
    #[cfg_attr(not(target_arch = "x86"), link(name = "msctf", kind = "raw-dylib"))]
    unsafe extern "system" {
        #[link_name = "TF_CreateCategoryMgr"]
        fn create_category(category: *mut *mut std::ffi::c_void) -> windows::core::HRESULT;
    }
    let mut raw_category = std::ptr::null_mut();
    unsafe { create_category(&mut raw_category) }.ok()?;
    let category: ITfCategoryMgr = unsafe { Interface::from_raw(raw_category) };
    let atom = unsafe { category.RegisterGUID(&GUID_YIVACY_COMPOSITION_ATTRIBUTE) }?;
    let _ = ATOM.set(atom);
    Ok(atom)
}

pub(super) fn is_valid_anchor_rect(rect: RECT) -> bool {
    rect.right >= rect.left
        && rect.bottom >= rect.top
        && (rect.right > rect.left || rect.bottom > rect.top)
}

fn rect_on_real_monitor(rect: RECT) -> bool {
    if !is_valid_anchor_rect(rect) {
        return false;
    }
    let monitor = unsafe {
        windows::Win32::Graphics::Gdi::MonitorFromPoint(
            windows::Win32::Foundation::POINT {
                x: rect.left,
                y: rect.top,
            },
            windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONULL,
        )
    };
    !monitor.is_invalid()
}

pub(super) fn resolve_anchor(
    caret: Option<RECT>,
    previous: RECT,
    full_range: impl FnOnce() -> Option<RECT>,
    cursor_fallback: impl FnOnce() -> Option<RECT>,
    is_usable: impl Fn(RECT) -> bool,
) -> Option<RECT> {
    if let Some(rect) = caret.filter(|&rect| is_usable(rect)) {
        return Some(rect);
    }
    if is_usable(previous) {
        return Some(previous);
    }
    if let Some(rect) = full_range().filter(|&rect| is_usable(rect)) {
        return Some(rect);
    }
    cursor_fallback().filter(|&rect| is_usable(rect))
}

fn cursor_anchor_rect() -> Option<RECT> {
    let mut point = windows::Win32::Foundation::POINT::default();
    unsafe { windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut point) }.ok()?;
    Some(RECT {
        left: point.x,
        top: point.y,
        right: point.x + 1,
        bottom: point.y + 1,
    })
}

fn measure_range_rect(ec: u32, view: &ITfContextView, range: &ITfRange) -> Option<RECT> {
    let mut rect = RECT::default();
    let mut clipped = false.into();
    (unsafe { view.GetTextExt(ec, range, &mut rect, &mut clipped) }.is_ok()
        && rect_on_real_monitor(rect))
    .then_some(rect)
}

fn measure_composition_anchor(
    ec: u32,
    context: &ITfContext,
    caret_range: &ITfRange,
    fallback_range: Option<&ITfRange>,
    previous: RECT,
) -> Option<RECT> {
    let view = unsafe { context.GetActiveView() }.ok();
    let caret = view
        .as_ref()
        .and_then(|view| measure_range_rect(ec, view, caret_range));
    resolve_anchor(
        caret,
        previous,
        || {
            view.as_ref()
                .zip(fallback_range)
                .and_then(|(view, range)| measure_range_rect(ec, view, range))
        },
        cursor_anchor_rect,
        rect_on_real_monitor,
    )
}

fn apply_update(ec: u32, request: &EditRequest) -> windows::core::Result<()> {
    let EditRequest {
        context,
        edit,
        composition,
        kind,
        state,
        context_key,
        ..
    } = request;
    let existing = composition.borrow().composition.clone();
    if kind.is_teardown() && existing.is_none() {
        return Ok(());
    }
    if existing.is_none()
        && let Some(symbol) = request.symbol
        && edit.commit.is_some()
        && wrap_selection(context, ec, symbol)?
    {
        return Ok(());
    }
    let mut initial_anchor = None;
    let current = if let Some(current) = existing {
        current
    } else if edit.preedit.is_empty() && edit.commit.is_none() {
        return Ok(());
    } else {
        let range = if let Ok(insert) = context.cast::<ITfInsertAtSelection>() {
            unsafe { insert.InsertTextAtSelection(ec, TF_IAS_QUERYONLY, &[]) }.ok()
        } else {
            None
        };
        let range = match range {
            Some(range) => range,
            None => tsf_result("GetSelection", default_selection_range(context, ec))?,
        };
        let previous = composition.borrow().anchor;
        if edit.commit.is_none() && !edit.end_composition && !rect_on_real_monitor(previous) {
            initial_anchor = unsafe { context.GetActiveView() }
                .ok()
                .and_then(|view| measure_range_rect(ec, &view, &range));
        }
        let composition_context: ITfContextComposition = context.cast()?;
        let sink: windows::Win32::UI::TextServices::ITfCompositionSink = CompositionSink {
            composition: Rc::downgrade(composition),
            state: state.clone(),
            context_key: *context_key,
            _lifetime: ObjectLifetime::new(),
        }
        .into();
        let started = tsf_result("StartComposition", unsafe {
            composition_context.StartComposition(ec, &range, &sink)
        })?;
        composition.borrow_mut().composition = Some(started.clone());
        started
    };

    if let Some(commit) = &edit.commit {
        let commit_utf16: Vec<u16> = commit.encode_utf16().collect();
        return finish_composition(ec, request, &current, Some(commit_utf16));
    }
    if edit.end_composition {
        return finish_composition(ec, request, &current, None);
    }
    let range: ITfRange = tsf_result("Composition.GetRange", unsafe { current.GetRange() })?;
    // Check live selection before SetText mutates endpoints so an async update
    // never drags a moved caret back into an existing composition.
    let place_caret = should_place_caret(
        request.kind,
        selection_in_composition(context, ec, &range).ok(),
    );
    let preedit_utf16: Vec<u16> = edit.preedit.encode_utf16().collect();
    tsf_result("Range.SetText(preedit)", unsafe {
        range.SetText(ec, 0, &preedit_utf16)
    })?;
    tsf_result(
        "Range.SetCompositionAttribute",
        apply_display_attribute(context, ec, &range),
    )?;
    let cursor_offset = edit.cursor_utf16.min(preedit_utf16.len() as u32);
    let caret_range = tsf_result(
        "Range.SetCaretPosition",
        composition_caret_range(ec, &current, cursor_offset),
    )?;
    if place_caret {
        tsf_result(
            "Context.SetSelection",
            set_selection_range(context, ec, caret_range.clone()),
        )?;
    }
    let previous = initial_anchor.unwrap_or_else(|| composition.borrow().anchor);
    if let Some(rect) =
        measure_composition_anchor(ec, context, &caret_range, Some(&range), previous)
    {
        composition.borrow_mut().anchor = rect;
    }
    Ok(())
}

// All supported delimiters occupy a single UTF-16 code unit.
const PAIRS: [(char, char); 6] = [
    ('（', '）'),
    ('【', '】'),
    ('「', '」'),
    ('《', '》'),
    ('‘', '’'),
    ('“', '”'),
];

fn closing_symbol(open: char) -> Option<u16> {
    PAIRS
        .iter()
        .find(|(left, _)| *left == open)
        .map(|(_, right)| *right as u16)
}

/// Return the caret displacement from the end of the replacement. The
/// engine may have prefixed the symbol with a committed candidate.
fn adjust_symbol_commit(
    text: &mut Vec<u16>,
    symbol: char,
    next: impl FnOnce() -> Option<u16>,
) -> i32 {
    if let Some(close) = closing_symbol(symbol) {
        if !matches!(symbol, '‘' | '“') || next() != Some(close) {
            text.push(close);
            return -1;
        }
    } else if next() != Some(symbol as u16) {
        return 0;
    }
    text.pop();
    1
}

fn next_unit(ec: u32, range: &ITfRange) -> Option<u16> {
    let mut shifted = 0;
    let mut unit = [0];
    let mut read = 0;
    // Work on an independent range so probing the closing character cannot
    // enlarge the range that will be replaced by the composition commit.
    unsafe {
        let probe = range.Clone().ok()?;
        probe.Collapse(ec, TF_ANCHOR_END).ok()?;
        probe.ShiftEnd(ec, 1, &mut shifted, std::ptr::null()).ok()?;
        if shifted != 1 {
            return None;
        }
        probe.GetText(ec, 0, &mut unit, &mut read).ok()?;
    }
    (read == 1).then_some(unit[0])
}

fn wrap_selection(context: &ITfContext, ec: u32, symbol: char) -> windows::core::Result<bool> {
    let Some(close) = closing_symbol(symbol) else {
        return Ok(false);
    };
    let (selection, interim) = default_selection(context, ec)?;
    if interim || unsafe { selection.IsEmpty(ec)? }.as_bool() {
        return Ok(false);
    }
    // Insert only at the boundaries. The selected text and its formatting
    // stay in the application, including selections containing objects.
    unsafe {
        let end = selection.Clone()?;
        end.Collapse(ec, TF_ANCHOR_END)?;
        selection.Collapse(ec, TF_ANCHOR_START)?;
        write_wrapped_selection(
            close,
            |text| end.SetText(ec, 0, text),
            || selection.SetText(ec, 0, &[symbol as u16]),
            || {
                end.Collapse(ec, TF_ANCHOR_START)?;
                set_selection_range(context, ec, end.clone())
            },
        )?;
    }
    Ok(true)
}

// Keep the end range covering the inserted closer until the opener
// succeeds so rollback touches only the newly inserted character.
fn write_wrapped_selection(
    close: u16,
    write_end: impl Fn(&[u16]) -> windows::core::Result<()>,
    write_start: impl FnOnce() -> windows::core::Result<()>,
    place_caret: impl FnOnce() -> windows::core::Result<()>,
) -> windows::core::Result<()> {
    write_end(&[close])?;
    if let Err(error) = write_start() {
        if let Err(rollback) = write_end(&[]) {
            tsf_error("undo closing symbol", &rollback);
        }
        return Err(error);
    }
    // The text is committed. Returning a failure here could replay the key.
    let _ = tsf_result("place caret after wrapping", place_caret());
    Ok(())
}

fn is_empty_pair(units: [u16; 2]) -> bool {
    PAIRS
        .iter()
        .any(|&(left, right)| units == [left as u16, right as u16])
}

pub(super) struct EmptyPair {
    range: ITfRange,
    units: [u16; 2],
}

fn empty_pair_range(context: &ITfContext, ec: u32) -> windows::core::Result<Option<EmptyPair>> {
    let (range, interim) = default_selection(context, ec)?;
    let mut shifted = 0;
    let mut units = [0; 2];
    let mut read = 0;
    unsafe {
        if interim || !range.IsEmpty(ec)?.as_bool() {
            return Ok(None);
        }
        range.ShiftStart(ec, -1, &mut shifted, std::ptr::null())?;
        if shifted != -1 {
            return Ok(None);
        }
        range.ShiftEnd(ec, 1, &mut shifted, std::ptr::null())?;
        if shifted != 1 {
            return Ok(None);
        }
        range.GetText(ec, 0, &mut units, &mut read)?;
    }
    Ok((read == 2 && is_empty_pair(units)).then_some(EmptyPair { range, units }))
}

// Check write access before claiming Backspace, but only inspect a detached
// range. TestKeyDown alone must never change the document or its selection.
pub(super) fn probe_empty_pair(state: &SharedState, context: &ITfContext) -> Option<EmptyPair> {
    if state.has_pending_edits() {
        return None;
    }
    let found = Rc::new(Cell::new(None));
    let session = ClosureEditSession::into_interface({
        let context = context.clone();
        let found = Rc::clone(&found);
        move |ec| {
            found.set(empty_pair_range(&context, ec)?);
            Ok(())
        }
    });
    let status = unsafe {
        context.RequestEditSession(
            state.thread_id.get(),
            &session,
            TF_ES_READWRITE | TF_ES_SYNC,
        )
    }
    .ok()?;
    if status != S_OK {
        return None;
    }
    found.take()
}

fn erase_matching_pair(
    context: &ITfContext,
    ec: u32,
    expected: &EmptyPair,
) -> windows::core::Result<bool> {
    let Some(live) = empty_pair_range(context, ec)? else {
        return Ok(false);
    };
    // Compare both endpoints under this edit cookie. A different pair at
    // another caret position can have exactly the same two characters.
    unsafe {
        if live.units != expected.units
            || expected
                .range
                .CompareStart(ec, &live.range, TF_ANCHOR_START)?
                != 0
            || expected.range.CompareEnd(ec, &live.range, TF_ANCHOR_END)? != 0
        {
            return Ok(false);
        }
        live.range.SetText(ec, 0, &[])?;
    }
    Ok(true)
}

pub(super) fn delete_empty_pair(
    state: &SharedState,
    context: &ITfContext,
    pair: EmptyPair,
) -> bool {
    if state.has_pending_edits() {
        return false;
    }
    let removed = Rc::new(Cell::new(false));
    let synchronous = Rc::new(Cell::new(true));
    let generation = state.generation.get();
    let mode_generation = state.mode.generation();
    let (thread_id, pending) = track_pending_edit(&state.self_weak);
    let session = ClosureEditSession::into_interface({
        let context = context.clone();
        let state = state.self_weak.clone();
        let removed = Rc::clone(&removed);
        let synchronous = Rc::clone(&synchronous);
        move |ec| {
            let _pending = pending;
            if !synchronous.get() {
                let Some(state) = state.upgrade() else {
                    return Ok(());
                };
                if state
                    .focused_context()
                    .is_none_or(|focus| com_identity(&focus) != com_identity(&context))
                    || state.generation.get() != generation
                    || state.mode.generation() != mode_generation
                    || state.is_context_disabled(&context)
                {
                    return Ok(());
                }
            }
            removed.set(tsf_result(
                "delete empty symbol pair",
                erase_matching_pair(&context, ec, &pair),
            )?);
            Ok(())
        }
    });
    // TSF can queue the actual edit if a synchronous write lock is temporarily
    // busy. Later edits observe the same pending-edit ordering as composition.
    let result = unsafe {
        context.RequestEditSession(thread_id, &session, TF_ES_READWRITE | TF_ES_ASYNCDONTCARE)
    };
    synchronous.set(false);
    matches!(result, Ok(TF_S_ASYNC)) || (matches!(result, Ok(S_OK)) && removed.get())
}

fn checked_caret_shift(requested: i32, shifted: i32) -> windows::core::Result<()> {
    if shifted == requested {
        Ok(())
    } else {
        Err(E_FAIL.into())
    }
}

fn finish_composition(
    ec: u32,
    request: &EditRequest,
    current: &ITfComposition,
    mut commit: Option<Vec<u16>>,
) -> windows::core::Result<()> {
    let context = &request.context;
    let range = tsf_result("Composition.GetRange", unsafe { current.GetRange() })?;
    // Check live selection before SetText mutates endpoints so a queued commit
    // or teardown leaves a moved caret alone.
    let place_caret = commit.is_some()
        && should_place_caret(
            request.kind,
            selection_in_composition(context, ec, &range).ok(),
        );
    let caret_delta =
        if place_caret && let (Some(symbol), Some(text)) = (request.symbol, &mut commit) {
            adjust_symbol_commit(text, symbol, || next_unit(ec, &range))
        } else {
            0
        };
    clear_display_attribute(context, ec, &range);
    let text_result = tsf_result("Range.SetText(finish)", unsafe {
        range.SetText(ec, 0, commit.as_deref().unwrap_or(&[]))
    });
    if text_result.is_ok() && place_caret {
        let _ = tsf_result("Range.Collapse(commit)", unsafe {
            range.Collapse(ec, TF_ANCHOR_END)?;
            let mut shifted = 0;
            if caret_delta < 0 {
                range.ShiftStart(ec, caret_delta, &mut shifted, std::ptr::null())?;
                checked_caret_shift(caret_delta, shifted)?;
                range.Collapse(ec, TF_ANCHOR_START)?;
            } else if caret_delta > 0 {
                range.ShiftEnd(ec, caret_delta, &mut shifted, std::ptr::null())?;
                checked_caret_shift(caret_delta, shifted)?;
                range.Collapse(ec, TF_ANCHOR_END)?;
            }
            Ok(())
        })
        .and_then(|()| {
            tsf_result(
                "Context.SetSelection(commit)",
                set_selection_range(context, ec, range),
            )
        });
    }
    // Always end the composition even if SetText failed, preventing an orphan.
    request.composition.borrow_mut().composition = None;
    let end_result = tsf_result("Composition.EndComposition", unsafe {
        current.EndComposition(ec)
    });
    text_result.and(end_result)
}

fn set_selection_range(
    context: &ITfContext,
    ec: u32,
    range: ITfRange,
) -> windows::core::Result<()> {
    let mut selection = TF_SELECTION {
        range: std::mem::ManuallyDrop::new(Some(range)),
        style: TF_SELECTIONSTYLE {
            ase: TF_AE_NONE,
            fInterimChar: false.into(),
        },
    };
    let result = unsafe { context.SetSelection(ec, std::slice::from_ref(&selection)) };
    // SetSelection borrows the selection, so release the range reference that
    // this TF_SELECTION owns before returning either its success or error.
    drop(unsafe { std::mem::ManuallyDrop::take(&mut selection.range) });
    result
}

fn composition_caret_range(
    ec: u32,
    composition: &ITfComposition,
    cursor_utf16: u32,
) -> windows::core::Result<ITfRange> {
    let caret_range = unsafe { composition.GetRange() }?;
    let mut shifted = 0;
    unsafe {
        caret_range.Collapse(ec, TF_ANCHOR_START)?;
        caret_range.ShiftEnd(ec, cursor_utf16 as i32, &mut shifted, std::ptr::null())?;
        caret_range.Collapse(ec, TF_ANCHOR_END)?;
    }
    Ok(caret_range)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(edit_session);
}
