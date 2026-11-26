use super::*;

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

impl ITfEditSession_Impl for ClosureEditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> windows::core::Result<()> {
        let Some(run) = self.run.borrow_mut().take() else {
            return Ok(());
        };
        run(ec)
    }
}

#[implement(windows::Win32::UI::TextServices::ITfCompositionSink)]
struct CompositionSink {
    composition: std::rc::Weak<RefCell<CompositionSlot>>,
    state: Weak<SharedState>,
    context_key: usize,
    _lifetime: ObjectLifetime,
}

#[implement(ITfTextLayoutSink)]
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
                let caret_range = composition_caret_range(ec, &composition, cursor_utf16.get())?;
                if let Ok(view) = unsafe { context.GetActiveView() } {
                    let mut rect = RECT::default();
                    let mut clipped = false.into();
                    if unsafe { view.GetTextExt(ec, &caret_range, &mut rect, &mut clipped) }.is_ok()
                    {
                        if !is_current_composition(&composition_slot, &composition) {
                            return Ok(());
                        }
                        *anchor.borrow_mut() = rect;
                        if let Some(state) = state.upgrade() {
                            state.send_candidate_anchor_if_current(context_key, rect);
                        }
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
    }
}

fn is_current_composition(
    slot: &Rc<RefCell<CompositionSlot>>,
    composition: &ITfComposition,
) -> bool {
    slot.borrow()
        .composition
        .as_ref()
        .is_some_and(|current| Interface::as_raw(current) == Interface::as_raw(composition))
}

pub(super) fn advise_layout_sink(
    context: &ITfContext,
    composition: Rc<RefCell<CompositionSlot>>,
    anchor: Rc<RefCell<RECT>>,
    cursor_utf16: Rc<Cell<u32>>,
    state: Weak<SharedState>,
    context_key: usize,
    thread_id: u32,
) -> windows::core::Result<(ITfSource, u32)> {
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
    Ok((source, cookie))
}

impl windows::Win32::UI::TextServices::ITfCompositionSink_Impl for CompositionSink_Impl {
    fn OnCompositionTerminated(
        &self,
        _ec: u32,
        composition: Ref<ITfComposition>,
    ) -> windows::core::Result<()> {
        let Ok(terminated) = composition.ok() else {
            return Ok(());
        };
        let is_current = if let Some(slot) = self.composition.upgrade() {
            let mut slot = slot.borrow_mut();
            let is_current = slot
                .composition
                .as_ref()
                .is_some_and(|current| Interface::as_raw(current) == Interface::as_raw(terminated));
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
    }
}

struct OwnEditGuard<'a> {
    composition: &'a RefCell<CompositionSlot>,
    active: bool,
}

impl<'a> OwnEditGuard<'a> {
    fn enter(composition: &'a RefCell<CompositionSlot>, active: bool) -> Self {
        if active {
            composition.borrow_mut().in_own_edit = true;
        }
        Self {
            composition,
            active,
        }
    }
}

impl Drop for OwnEditGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            self.composition.borrow_mut().in_own_edit = false;
        }
    }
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

struct DispatchEdit<'a> {
    context: &'a ITfContext,
    edit: TextEdit,
    composition: Rc<RefCell<CompositionSlot>>,
    anchor: Rc<RefCell<RECT>>,
    is_teardown: bool,
    state: Weak<SharedState>,
    context_key: usize,
    pending_counted: bool,
    flags: windows::Win32::UI::TextServices::TF_CONTEXT_EDIT_CONTEXT_FLAGS,
    log_stage: Option<&'a str>,
}

fn dispatch_edit(params: DispatchEdit<'_>) -> windows::core::Result<()> {
    let DispatchEdit {
        context,
        edit,
        composition,
        anchor,
        is_teardown,
        state,
        context_key,
        pending_counted,
        flags,
        log_stage,
    } = params;
    let composition_generation = composition.borrow().generation;
    let thread_id = if let Some(shared) = state.upgrade() {
        if pending_counted {
            shared.begin_pending_edit();
        }
        shared.thread_id.get()
    } else {
        0
    };
    let pending_guard = pending_counted.then(|| {
        ScopeGuard::new({
            let state = state.clone();
            move || {
                if let Some(shared) = state.upgrade() {
                    shared.finish_pending_edit();
                }
            }
        })
    });
    let session = ClosureEditSession::into_interface({
        let context = context.clone();
        move |ec| {
            tsf_debug!("DoEditSession entered");
            let run_edit = state.upgrade().is_some_and(|shared| {
                shared.should_run_async_edit(
                    context_key,
                    &composition,
                    composition_generation,
                    is_teardown,
                )
            });
            let result = if run_edit {
                let enter_guard = !is_teardown && !composition.borrow().in_own_edit;
                let _own_edit = OwnEditGuard::enter(&composition, enter_guard);
                apply_update(
                    ec,
                    &context,
                    &edit,
                    &composition,
                    is_teardown,
                    &anchor,
                    &state,
                    context_key,
                )
            } else {
                Ok(())
            };
            if pending_counted {
                if !is_teardown {
                    if let Some(shared) = state.upgrade().filter(|_| run_edit) {
                        shared.complete_async_edit(
                            context_key,
                            &composition,
                            composition_generation,
                            &edit,
                            *anchor.borrow(),
                            result.is_ok(),
                        );
                    }
                }
                if let Err(error) = &result {
                    tsf_error("asynchronous edit session", error);
                }
                drop(pending_guard);
            }
            result
        }
    });
    let result = unsafe { context.RequestEditSession(thread_id, &session, flags) }?;
    if result.is_err() {
        let error = windows::core::Error::from_hresult(result);
        if let Some(stage) = log_stage {
            tsf_error(stage, &error);
        }
        return Err(error);
    }
    Ok(())
}

pub(super) fn request_update(params: UpdateSession<'_>) -> windows::core::Result<RECT> {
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
    let asynchronous = force_async
        || state
            .upgrade()
            .is_some_and(|state| state.has_pending_edits());
    let flags = if asynchronous {
        TF_ES_ASYNC | TF_ES_READWRITE
    } else {
        TF_ES_SYNC | TF_ES_READWRITE
    };
    let _own_edit = OwnEditGuard::enter(&composition, !asynchronous && !is_teardown);
    dispatch_edit(DispatchEdit {
        context,
        edit,
        composition: Rc::clone(&composition),
        anchor: Rc::clone(&anchor),
        is_teardown,
        state,
        context_key,
        pending_counted: asynchronous,
        flags,
        log_stage: Some("RequestEditSession edit session"),
    })?;
    let rect = *anchor.borrow();
    Ok(rect)
}

pub(super) fn context_key(context: &ITfContext) -> usize {
    Interface::as_raw(context) as usize
}

/// Focus callbacks may run while the host cannot grant a synchronous write
/// lock. Keep the old composition slot alive until cancellation can run.
pub(super) fn request_cancellation(
    context: &ITfContext,
    composition: Rc<RefCell<CompositionSlot>>,
    state: Weak<SharedState>,
    context_key: usize,
) -> windows::core::Result<()> {
    let has_pending_edits = state
        .upgrade()
        .is_some_and(|state| state.has_pending_edits());
    let flags = TF_ES_READWRITE
        | if has_pending_edits {
            TF_ES_ASYNC
        } else {
            windows::Win32::UI::TextServices::TF_ES_ASYNCDONTCARE
        };
    dispatch_edit(DispatchEdit {
        context,
        edit: TextEdit::ended(),
        composition,
        anchor: Rc::new(RefCell::new(RECT::default())),
        is_teardown: true,
        state,
        context_key,
        pending_counted: true,
        flags,
        log_stage: None,
    })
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

/// Registers the composition attribute through TSF's COM-independent manager.
///
/// The GUID is a compile-time constant and the atom is stable for the process,
/// so the registration runs once instead of on every preedit update.
fn register_composition_attribute() -> windows::core::Result<u32> {
    static ATOM: std::sync::OnceLock<u32> = std::sync::OnceLock::new();
    if let Some(atom) = ATOM.get() {
        return Ok(*atom);
    }
    #[link(name = "msctf", kind = "raw-dylib")]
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

#[allow(clippy::too_many_arguments)]
fn apply_update(
    ec: u32,
    context: &ITfContext,
    edit: &TextEdit,
    composition: &Rc<RefCell<CompositionSlot>>,
    is_teardown: bool,
    anchor: &Rc<RefCell<RECT>>,
    state: &Weak<SharedState>,
    context_key: usize,
) -> windows::core::Result<()> {
    let existing = composition.borrow().composition.clone();
    if is_teardown && existing.is_none() {
        return Ok(());
    }
    let current = if let Some(current) = existing {
        current
    } else if edit.preedit.is_empty() && edit.commit.is_none() {
        return Ok(());
    } else {
        let mut selections = [TF_SELECTION {
            range: std::mem::ManuallyDrop::new(None),
            style: TF_SELECTIONSTYLE {
                ase: TF_AE_NONE,
                fInterimChar: false.into(),
            },
        }];
        let mut fetched = 0;
        tsf_result("GetSelection", unsafe {
            context.GetSelection(ec, 0, &mut selections, &mut fetched)
        })?;
        if fetched == 0 {
            return Err(windows::core::Error::from_hresult(E_FAIL));
        }
        let range = unsafe { std::mem::ManuallyDrop::take(&mut selections[0].range) }
            .ok_or_else(|| windows::core::Error::from_hresult(E_FAIL))?;
        let composition_context: ITfContextComposition = context.cast()?;
        let sink: windows::Win32::UI::TextServices::ITfCompositionSink = CompositionSink {
            composition: Rc::downgrade(composition),
            state: state.clone(),
            context_key,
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
        unsafe {
            range.SetText(ec, 0, &[])?;
            current.EndComposition(ec)?;
        }
        composition.borrow_mut().composition = None;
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
        if let Ok(view) = unsafe { context.GetActiveView() } {
            // GetTextExt must use a range fetched after SetText; the range
            // captured before the update can be empty for the first key.
            let mut rect = RECT::default();
            let mut clipped = false.into();
            if unsafe { view.GetTextExt(ec, &caret_range, &mut rect, &mut clipped) }.is_ok() {
                *anchor.borrow_mut() = rect;
            }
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
    unsafe {
        range.SetText(ec, 0, commit)?;
        current.EndComposition(ec)?;
    }
    composition.borrow_mut().composition = None;
    tsf_result("Range.Collapse(commit)", unsafe {
        range.Collapse(ec, TF_ANCHOR_END)
    })?;
    tsf_result(
        "Context.SetSelection(commit)",
        set_selection_range(range, |selection| unsafe {
            context.SetSelection(ec, std::slice::from_ref(selection))
        }),
    )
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
