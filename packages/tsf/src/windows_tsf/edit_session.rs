use super::*;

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

impl ITfTextLayoutSink_Impl for TextLayoutSink_Impl {
    fn OnLayoutChange(
        &self,
        context: Ref<ITfContext>,
        _layout_code: TfLayoutCode,
        _view: Ref<ITfContextView>,
    ) -> windows::core::Result<()> {
        let context = context.ok()?;
        let Some(composition) = self.composition.borrow().composition.clone() else {
            return Ok(());
        };
        let session: ITfEditSession = AnchorEditSession {
            context: context.clone(),
            composition,
            composition_slot: Rc::clone(&self.composition),
            anchor: Rc::clone(&self.anchor),
            cursor_utf16: Rc::clone(&self.cursor_utf16),
            state: self.state.clone(),
            context_key: self.context_key,
            _lifetime: ObjectLifetime::new(),
        }
        .into();
        unsafe {
            context
                .RequestEditSession(self.thread_id, &session, TF_ES_READ | TF_ES_ASYNC)?
                .ok()?;
        }
        Ok(())
    }
}

#[implement(ITfEditSession)]
struct AnchorEditSession {
    context: ITfContext,
    composition: ITfComposition,
    composition_slot: Rc<RefCell<CompositionSlot>>,
    anchor: Rc<RefCell<RECT>>,
    cursor_utf16: Rc<Cell<u32>>,
    state: Weak<SharedState>,
    context_key: usize,
    _lifetime: ObjectLifetime,
}

impl ITfEditSession_Impl for AnchorEditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> windows::core::Result<()> {
        if !is_current_composition(&self.composition_slot, &self.composition) {
            return Ok(());
        }
        let caret_range = composition_caret_range(ec, &self.composition, self.cursor_utf16.get())?;
        if let Ok(view) = unsafe { self.context.GetActiveView() } {
            let mut rect = RECT::default();
            let mut clipped = false.into();
            if unsafe { view.GetTextExt(ec, &caret_range, &mut rect, &mut clipped) }.is_ok() {
                if !is_current_composition(&self.composition_slot, &self.composition) {
                    return Ok(());
                }
                *self.anchor.borrow_mut() = rect;
                if let Some(state) = self.state.upgrade() {
                    state.send_candidate_anchor_if_current(self.context_key, rect);
                }
            }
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

#[implement(ITfEditSession)]
struct EditSession {
    context: ITfContext,
    update: SessionView,
    composition: Rc<RefCell<CompositionSlot>>,
    require_existing_composition: bool,
    anchor: Rc<RefCell<RECT>>,
    state: Weak<SharedState>,
    context_key: usize,
    composition_generation: u64,
    pending: Option<Rc<PendingEditCompletion>>,
    _lifetime: ObjectLifetime,
}

struct PendingEditCompletion {
    state: Weak<SharedState>,
    pending: Cell<bool>,
}

impl PendingEditCompletion {
    fn begin(state: Weak<SharedState>) -> Rc<Self> {
        if let Some(state) = state.upgrade() {
            state.begin_pending_edit();
        }
        Rc::new(Self {
            state,
            pending: Cell::new(true),
        })
    }

    fn finish(&self) {
        if self.pending.replace(false) {
            if let Some(state) = self.state.upgrade() {
                state.finish_pending_edit();
            }
        }
    }
}

impl Drop for PendingEditCompletion {
    fn drop(&mut self) {
        self.finish();
    }
}

impl ITfEditSession_Impl for EditSession_Impl {
    fn DoEditSession(&self, ec: u32) -> windows::core::Result<()> {
        tsf_debug("DoEditSession entered");
        let run_edit = self.pending.as_ref().is_none_or(|_| {
            self.state.upgrade().is_some_and(|state| {
                state.should_run_async_edit(
                    self.context_key,
                    &self.composition,
                    self.composition_generation,
                    self.require_existing_composition,
                )
            })
        });
        let result = if run_edit {
            apply_update(ec, self)
        } else {
            Ok(())
        };
        if let Some(pending) = &self.pending {
            if let Some(state) = self.state.upgrade().filter(|_| run_edit) {
                let repair = state.complete_async_edit(
                    self.context_key,
                    &self.composition,
                    self.composition_generation,
                    &self.update,
                    *self.anchor.borrow(),
                    result.is_ok(),
                );
                if let Some(commit) = repair {
                    let current = self.composition.borrow().composition.clone();
                    if let Some(current) = current {
                        if let Err(error) = commit_composition(
                            ec,
                            &self.context,
                            &self.composition,
                            &current,
                            commit,
                        ) {
                            tsf_error("commit repair", &error);
                        }
                    }
                }
            }
            if let Err(error) = &result {
                tsf_error("asynchronous edit session", error);
            }
            pending.finish();
        }
        result
    }
}

/// Everything one edit session needs beyond the context it runs against.
struct EditSessionRequest {
    update: SessionView,
    composition: Rc<RefCell<CompositionSlot>>,
    require_existing_composition: bool,
    anchor: Rc<RefCell<RECT>>,
    state: Weak<SharedState>,
    context_key: usize,
    pending: Option<Rc<PendingEditCompletion>>,
}

/// Builds and submits one edit session, settling the pending completion when
/// the request fails. `log_stage` keeps the update path's diagnostic without
/// adding one to cancellation.
fn dispatch_edit_session(
    context: &ITfContext,
    thread_id: u32,
    request: EditSessionRequest,
    flags: windows::Win32::UI::TextServices::TF_CONTEXT_EDIT_CONTEXT_FLAGS,
    log_stage: Option<&str>,
) -> windows::core::Result<()> {
    let EditSessionRequest {
        update,
        composition,
        require_existing_composition,
        anchor,
        state,
        context_key,
        pending,
    } = request;
    let composition_generation = composition.borrow().generation;
    let session: ITfEditSession = EditSession {
        context: context.clone(),
        update,
        composition,
        require_existing_composition,
        anchor,
        state,
        context_key,
        composition_generation,
        pending: pending.clone(),
        _lifetime: ObjectLifetime::new(),
    }
    .into();
    let result = match unsafe { context.RequestEditSession(thread_id, &session, flags) } {
        Ok(result) => result,
        Err(error) => {
            if let Some(pending) = &pending {
                pending.finish();
            }
            return Err(error);
        }
    };
    if result.is_err() {
        let error = windows::core::Error::from_hresult(result);
        if let Some(stage) = log_stage {
            tsf_error(stage, &error);
        }
        if let Some(pending) = &pending {
            pending.finish();
        }
        return Err(error);
    }
    Ok(())
}

pub(super) struct UpdateSession<'a> {
    pub(super) context: &'a ITfContext,
    pub(super) thread_id: u32,
    pub(super) update: &'a SessionView,
    pub(super) composition: Rc<RefCell<CompositionSlot>>,
    pub(super) anchor: Rc<RefCell<RECT>>,
    pub(super) cursor: Rc<Cell<u32>>,
    pub(super) require_existing_composition: bool,
    pub(super) state: Weak<SharedState>,
    pub(super) context_key: usize,
    pub(super) force_async: bool,
}

pub(super) fn request_update(params: UpdateSession<'_>) -> windows::core::Result<RECT> {
    let UpdateSession {
        context,
        thread_id,
        update,
        composition,
        anchor,
        cursor,
        require_existing_composition,
        state,
        context_key,
        force_async,
    } = params;
    cursor.set(preedit_cursor_offset(update.cursor_utf16, &update.preedit_utf16) as u32);
    let asynchronous = force_async
        || state
            .upgrade()
            .is_some_and(|state| state.has_pending_edits());
    let pending = asynchronous.then(|| PendingEditCompletion::begin(state.clone()));
    let flags = if asynchronous {
        TF_ES_ASYNC | TF_ES_READWRITE
    } else {
        TF_ES_SYNC | TF_ES_READWRITE
    };
    dispatch_edit_session(
        context,
        thread_id,
        EditSessionRequest {
            update: update.clone(),
            composition,
            require_existing_composition,
            anchor: Rc::clone(&anchor),
            state,
            context_key,
            pending,
        },
        flags,
        Some("RequestEditSession edit session"),
    )?;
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
    thread_id: u32,
    composition: Rc<RefCell<CompositionSlot>>,
    state: Weak<SharedState>,
    context_key: usize,
) -> windows::core::Result<()> {
    let has_pending_edits = state
        .upgrade()
        .is_some_and(|state| state.has_pending_edits());
    let pending = PendingEditCompletion::begin(state.clone());
    let flags = TF_ES_READWRITE
        | if has_pending_edits {
            TF_ES_ASYNC
        } else {
            windows::Win32::UI::TextServices::TF_ES_ASYNCDONTCARE
        };
    dispatch_edit_session(
        context,
        thread_id,
        EditSessionRequest {
            update: ended_view(),
            composition,
            require_existing_composition: true,
            anchor: Rc::new(RefCell::new(RECT::default())),
            state,
            context_key,
            pending: Some(pending),
        },
        flags,
        None,
    )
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

pub(super) fn should_skip_edit_without_composition(
    require_existing_composition: bool,
    has_existing_composition: bool,
) -> bool {
    require_existing_composition && !has_existing_composition
}

fn preedit_cursor_offset(cursor_utf16: u32, preedit_utf16: &[u16]) -> i32 {
    cursor_utf16.min(preedit_utf16.len() as u32) as i32
}

fn apply_update(ec: u32, session: &EditSession) -> windows::core::Result<()> {
    let EditSession {
        context,
        update,
        composition,
        require_existing_composition,
        anchor,
        state,
        context_key,
        ..
    } = session;
    let existing = composition.borrow().composition.clone();
    if should_skip_edit_without_composition(*require_existing_composition, existing.is_some()) {
        return Ok(());
    }
    let current = if let Some(current) = existing {
        current
    } else if update.preedit_utf16.is_empty() && update.commit_utf16.is_none() {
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

    if let Some(commit) = &update.commit_utf16 {
        return commit_composition(ec, context, composition, &current, commit);
    }
    let range: ITfRange = tsf_result("Composition.GetRange", unsafe { current.GetRange() })?;
    if update.end_composition {
        unsafe {
            range.SetText(ec, 0, &[])?;
            current.EndComposition(ec)?;
        }
        composition.borrow_mut().composition = None;
    } else {
        tsf_result("Range.SetText(preedit)", unsafe {
            range.SetText(ec, 0, &update.preedit_utf16)
        })?;
        tsf_result(
            "Range.SetCompositionAttribute",
            apply_display_attribute(context, ec, &range),
        )?;
        let cursor_offset = preedit_cursor_offset(update.cursor_utf16, &update.preedit_utf16);
        let caret_range = tsf_result(
            "Range.SetCaretPosition",
            composition_caret_range(ec, &current, cursor_offset as u32),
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
