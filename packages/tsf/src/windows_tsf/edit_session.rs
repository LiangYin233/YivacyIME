use super::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::{VariantClear, VT_UNKNOWN};
use windows::Win32::UI::TextServices::{
    ITfInputScope, ITfThreadMgrEx, InputScope, GUID_PROP_INPUTSCOPE, IS_CHINESE_FULLWIDTH,
    IS_CHINESE_HALFWIDTH, IS_TEXT, TF_ES_SYNC, TF_TMF_SECUREMODE, TS_SD_LOADING, TS_SD_READONLY,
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
    anchor: Rc<RefCell<RECT>>,
    cursor_utf16: Rc<Cell<u32>>,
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
                let anchor = Rc::clone(&self.anchor);
                let cursor_utf16 = Rc::clone(&self.cursor_utf16);
                let state = self.state.clone();
                let context_key = self.context_key;
                move |ec| {
                    drop(pending_guard);
                    if !is_current_composition(&composition_slot, &composition) {
                        return Ok(());
                    }
                    let caret_range =
                        composition_caret_range(ec, &composition, cursor_utf16.get())?;
                    let full_range = unsafe { composition.GetRange() }.ok();
                    let previous = *anchor.borrow();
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
                        *anchor.borrow_mut() = rect;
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
            let Ok(sel_range) = default_selection_range(context, ecreadonly) else {
                return Ok(());
            };
            let outside = unsafe {
                let start_cmp = sel_range
                    .CompareStart(ecreadonly, &comp_range, TF_ANCHOR_START)
                    .unwrap_or(0);
                let end_cmp = sel_range
                    .CompareEnd(ecreadonly, &comp_range, TF_ANCHOR_END)
                    .unwrap_or(0);
                start_cmp < 0 || end_cmp > 0
            };
            if outside {
                if let Some(state) = self.state.upgrade() {
                    state.end_session(
                        Some(self.context_key),
                        super::composition::EndSessionDisposition::TeardownCached,
                        false,
                        "selection_left_composition",
                    );
                }
            }
            Ok(())
        })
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
    anchor: Rc<RefCell<RECT>>,
    cursor_utf16: Rc<Cell<u32>>,
    state: Weak<SharedState>,
    context_key: usize,
    thread_id: u32,
) -> windows::core::Result<(ITfSource, u32, Option<u32>)> {
    let source: ITfSource = context.cast()?;
    let sink: ITfTextLayoutSink = TextLayoutSink {
        composition,
        anchor,
        cursor_utf16,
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
            if is_current {
                if let Some(state) = self.state.upgrade() {
                    state.on_composition_terminated(self.context_key);
                }
            }
            Ok(())
        })
    }
}

fn enter_own_edit(composition: &RefCell<CompositionSlot>) -> impl Drop + '_ {
    let previous = std::mem::replace(&mut composition.borrow_mut().in_own_edit, true);
    ScopeGuard::new(move || composition.borrow_mut().in_own_edit = previous)
}

pub(super) struct UpdateSession<'a> {
    pub(super) context: &'a ITfContext,
    pub(super) edit: TextEdit,
    pub(super) composition: Rc<RefCell<CompositionSlot>>,
    pub(super) anchor: Rc<RefCell<RECT>>,
    pub(super) cursor: Rc<Cell<u32>>,
    pub(super) is_teardown: bool,
    pub(super) state: Weak<SharedState>,
    pub(super) context_key: usize,
    pub(super) force_async: bool,
}

struct EditRequest {
    context: ITfContext,
    edit: TextEdit,
    composition: Rc<RefCell<CompositionSlot>>,
    anchor: Rc<RefCell<RECT>>,
    is_teardown: bool,
    state: Weak<SharedState>,
    context_key: usize,
}

fn dispatch_edit(
    request: EditRequest,
    asynchronous: bool,
    log_stage: Option<&str>,
) -> windows::core::Result<HRESULT> {
    let flags = TF_ES_READWRITE
        | if asynchronous {
            TF_ES_ASYNC
        } else {
            TF_ES_ASYNCDONTCARE
        };
    let context = request.context.clone();
    let state = &request.state;
    let composition = &request.composition;
    let composition_generation = composition.borrow().generation;
    let thread_id = if let Some(shared) = state.upgrade() {
        shared.begin_pending_edit();
        shared.thread_id.get()
    } else {
        0
    };
    let pending_guard = ScopeGuard::new({
        let state = state.clone();
        move || {
            if let Some(shared) = state.upgrade() {
                shared.finish_pending_edit();
            }
        }
    });
    let sync_in_flight = Rc::new(Cell::new(true));
    let session = ClosureEditSession::into_interface({
        let sync_in_flight = Rc::clone(&sync_in_flight);
        move |ec| {
            tsf_debug!("DoEditSession entered");
            let EditRequest {
                state,
                composition,
                anchor,
                edit,
                is_teardown,
                context_key,
                ..
            } = &request;
            let (context_key, is_teardown) = (*context_key, *is_teardown);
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
                if !is_teardown {
                    if let Some(shared) = state.upgrade().filter(|_| run_edit) {
                        shared.complete_async_edit(
                            context_key,
                            composition,
                            composition_generation,
                            edit,
                            *anchor.borrow(),
                            result.is_ok(),
                        );
                    }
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
        if let Some(stage) = log_stage {
            tsf_error(stage, &error);
        }
        return Err(error);
    }
    Ok(result)
}

pub(super) fn request_update(params: UpdateSession<'_>) -> windows::core::Result<UpdateOutcome> {
    let UpdateSession {
        context,
        edit,
        composition,
        anchor,
        cursor,
        is_teardown,
        state,
        context_key,
        force_async,
    } = params;
    let preedit_utf16_len = edit.preedit.encode_utf16().count() as u32;
    cursor.set(edit.cursor_utf16.min(preedit_utf16_len));
    let asynchronous = force_async || has_pending_edits(&state);
    let _own_edit = (!asynchronous).then(|| enter_own_edit(&composition));
    let request = EditRequest {
        context: context.clone(),
        edit,
        composition: Rc::clone(&composition),
        anchor: Rc::clone(&anchor),
        is_teardown,
        state,
        context_key,
    };
    let result = dispatch_edit(
        request,
        asynchronous,
        Some("RequestEditSession edit session"),
    )?;
    if result == TF_S_ASYNC {
        Ok(UpdateOutcome::Deferred)
    } else {
        Ok(UpdateOutcome::Applied(*anchor.borrow()))
    }
}

fn has_pending_edits(state: &Weak<SharedState>) -> bool {
    state
        .upgrade()
        .is_some_and(|shared| shared.has_pending_edits())
}

/// Focus callbacks may run while the host cannot grant a synchronous write
/// lock. Keep the old composition slot alive until cancellation can run.
pub(super) fn request_cancellation(
    context: &ITfContext,
    composition: Rc<RefCell<CompositionSlot>>,
    state: Weak<SharedState>,
    context_key: usize,
) -> windows::core::Result<()> {
    let asynchronous = has_pending_edits(&state);
    let request = EditRequest {
        context: context.clone(),
        edit: TextEdit::ended(),
        composition,
        anchor: Rc::new(RefCell::new(RECT::default())),
        is_teardown: true,
        state,
        context_key,
    };
    dispatch_edit(request, asynchronous, None).map(|_| ())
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
        is_teardown,
        anchor,
        state,
        context_key,
    } = request;
    let existing = composition.borrow().composition.clone();
    if *is_teardown && existing.is_none() {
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
        if edit.commit.is_none() && !edit.end_composition && !rect_on_real_monitor(*anchor.borrow())
        {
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
        return commit_composition(ec, context, composition, &current, &commit_utf16);
    }
    let range: ITfRange = tsf_result("Composition.GetRange", unsafe { current.GetRange() })?;
    if edit.end_composition {
        clear_display_attribute(context, ec, &range);
        unsafe {
            range.SetText(ec, 0, &[])?;
        }
        composition.borrow_mut().composition = None;
        unsafe {
            current.EndComposition(ec)?;
        }
    } else {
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
        tsf_result(
            "Context.SetSelection",
            set_selection_range(caret_range.clone(), |selection| unsafe {
                context.SetSelection(ec, std::slice::from_ref(selection))
            }),
        )?;
        let previous = initial_anchor.unwrap_or_else(|| *anchor.borrow());
        if let Some(rect) =
            measure_composition_anchor(ec, context, &caret_range, Some(&range), previous)
        {
            *anchor.borrow_mut() = rect;
        }
    }
    Ok(())
}

fn commit_composition(
    ec: u32,
    context: &ITfContext,
    composition: &RefCell<CompositionSlot>,
    current: &ITfComposition,
    commit: &[u16],
) -> windows::core::Result<()> {
    let range = tsf_result("Composition.GetRange", unsafe { current.GetRange() })?;
    clear_display_attribute(context, ec, &range);
    unsafe {
        range.SetText(ec, 0, commit)?;
    }
    tsf_result("Range.Collapse(commit)", unsafe {
        range.Collapse(ec, TF_ANCHOR_END)
    })?;
    tsf_result(
        "Context.SetSelection(commit)",
        set_selection_range(range, |selection| unsafe {
            context.SetSelection(ec, std::slice::from_ref(selection))
        }),
    )?;
    composition.borrow_mut().composition = None;
    tsf_result("Composition.EndComposition", unsafe {
        current.EndComposition(ec)
    })
}

fn set_selection_range(
    range: ITfRange,
    set_selection: impl FnOnce(&TF_SELECTION) -> windows::core::Result<()>,
) -> windows::core::Result<()> {
    let mut selection = TF_SELECTION {
        range: std::mem::ManuallyDrop::new(Some(range)),
        style: TF_SELECTIONSTYLE {
            ase: TF_AE_NONE,
            fInterimChar: false.into(),
        },
    };
    let result = set_selection(&selection);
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
