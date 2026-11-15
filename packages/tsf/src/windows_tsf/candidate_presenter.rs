//! Candidate presentation across the native TSF UI element and custom IPC surface.

use super::super::bridge::{candidate_snapshot, ended_view};
use super::super::notify::ThreadWaker;
use super::super::transport::CandidateTransport;
use super::candidate_navigation::CandidateNavigationState;
use super::{runtime, tsf_debug, tsf_error, ObjectLifetime};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use windows::core::{implement, Interface, BSTR, GUID};
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_POINTER, S_FALSE};
use windows::Win32::UI::TextServices::{
    ITfCandidateListUIElementBehavior, ITfCandidateListUIElementBehavior_Impl,
    ITfCandidateListUIElement_Impl, ITfDocumentMgr, ITfThreadMgr, ITfUIElementMgr,
    ITfUIElement_Impl, TF_CLUIE_COUNT, TF_CLUIE_CURRENTPAGE, TF_CLUIE_DOCUMENTMGR,
    TF_CLUIE_PAGEINDEX, TF_CLUIE_SELECTION, TF_CLUIE_STRING,
};
use yivacy_ipc::engine::{CandidateUpdateKind, KeyCandidateViewport, SessionView};
use yivacy_ipc::{
    CandidateAction, CandidateIntent, CandidateItem, CandidateNav, CandidateSnapshot,
    CandidateStateUpdate, CandidateViewport, ScreenRect,
};

const VIEWPORT_UPDATED: u32 = TF_CLUIE_CURRENTPAGE | TF_CLUIE_PAGEINDEX | TF_CLUIE_SELECTION;
const UPDATED: u32 = TF_CLUIE_COUNT | TF_CLUIE_DOCUMENTMGR | TF_CLUIE_STRING | VIEWPORT_UPDATED;
const ELEMENT_GUID: GUID = GUID::from_u128(0x0323629e_73a0_4905_8e8f_7c6f85df419a);

pub(super) enum CandidatePresentation {
    Snapshot(CandidateSnapshot),
    State {
        composing: bool,
        selectable: bool,
        anchor: ScreenRect,
        appended: Vec<CandidateItem>,
    },
}

/// Owns candidate visibility, navigation projection, native COM UI element
/// negotiation, and the IPC transport to the custom candidate window.
pub(super) struct CandidatePresenter {
    self_weak: Weak<CandidatePresenter>,
    navigation: RefCell<CandidateNavigationState>,
    visible: Cell<bool>,
    transport: RefCell<Option<CandidateTransport>>,
    ui_element_mgr: RefCell<Option<ITfUIElementMgr>>,
    document_manager: RefCell<Option<ITfDocumentMgr>>,
    registration: RefCell<Option<(ITfUIElementMgr, u32)>>,
    custom_ui: Cell<bool>,
    shown: Cell<bool>,
    updated_flags: Cell<u32>,
    epoch: Cell<u64>,
    lifetime_id: Cell<u64>,
    actions: RefCell<VecDeque<(u64, CandidateAction)>>,
    waker: Cell<Option<ThreadWaker>>,
}

#[implement(ITfCandidateListUIElementBehavior)]
struct CandidateElement {
    owner: Weak<CandidatePresenter>,
    lifetime_id: u64,
    _lifetime: ObjectLifetime,
}

impl CandidateElement_Impl {
    fn owner(&self) -> windows::core::Result<Rc<CandidatePresenter>> {
        self.owner
            .upgrade()
            .filter(|owner| owner.lifetime_id.get() == self.lifetime_id)
            .ok_or_else(|| E_FAIL.into())
    }
}

impl ITfUIElement_Impl for CandidateElement_Impl {
    fn GetDescription(&self) -> windows::core::Result<BSTR> {
        Ok(BSTR::from("Yivacy candidates"))
    }

    fn GetGUID(&self) -> windows::core::Result<GUID> {
        Ok(ELEMENT_GUID)
    }

    fn Show(&self, show: windows::core::BOOL) -> windows::core::Result<()> {
        self.owner()?.show_host_ui(show.as_bool());
        Ok(())
    }

    fn IsShown(&self) -> windows::core::Result<windows::core::BOOL> {
        let owner = self.owner()?;
        let connected = owner
            .transport
            .borrow()
            .as_ref()
            .is_some_and(CandidateTransport::is_connected);
        Ok((owner.shown.get() && connected).into())
    }
}

impl ITfCandidateListUIElement_Impl for CandidateElement_Impl {
    fn GetUpdatedFlags(&self) -> windows::core::Result<u32> {
        Ok(self.owner()?.updated_flags.get())
    }

    fn GetDocumentMgr(&self) -> windows::core::Result<ITfDocumentMgr> {
        self.owner()?
            .document_manager
            .borrow()
            .clone()
            .ok_or_else(|| E_FAIL.into())
    }

    fn GetCount(&self) -> windows::core::Result<u32> {
        Ok(self.owner()?.navigation.borrow().count() as u32)
    }

    fn GetSelection(&self) -> windows::core::Result<u32> {
        self.owner()?
            .navigation
            .borrow()
            .selection()
            .map(|index| index as u32)
            .ok_or_else(|| windows::core::Error::from_hresult(S_FALSE))
    }

    fn GetString(&self, index: u32) -> windows::core::Result<BSTR> {
        self.owner()?
            .navigation
            .borrow()
            .candidate_text(index as usize)
            .map(BSTR::from)
            .ok_or_else(|| E_INVALIDARG.into())
    }

    fn GetPageIndex(
        &self,
        indexes: *mut u32,
        size: u32,
        count: *mut u32,
    ) -> windows::core::Result<()> {
        if count.is_null() || (size != 0 && indexes.is_null()) {
            return Err(E_POINTER.into());
        }
        let owner = self.owner()?;
        let navigation = owner.navigation.borrow();
        // SAFETY: `count` was verified non-null above.
        unsafe {
            *count = navigation.page_starts().len() as u32;
        }
        if size == 0 {
            return Ok(());
        }
        if (size as usize) < navigation.page_starts().len() {
            return Err(E_INVALIDARG.into());
        }
        // SAFETY: `indexes` is non-null and has space for at least `size >= page_starts().len()` elements.
        unsafe {
            std::ptr::copy_nonoverlapping(
                navigation.page_starts().as_ptr(),
                indexes,
                navigation.page_starts().len(),
            );
        }
        Ok(())
    }

    fn SetPageIndex(&self, indexes: *const u32, count: u32) -> windows::core::Result<()> {
        let owner = self.owner()?;
        // The custom window reports its measured pages; host-defined pages
        // apply when the application owns presentation.
        if owner.custom_ui.get() {
            return Err(E_FAIL.into());
        }
        if indexes.is_null() || count == 0 || count as usize > owner.navigation.borrow().count() {
            return Err(E_INVALIDARG.into());
        }
        // SAFETY: `indexes` is non-null and `count > 0` was checked above.
        let pages = unsafe { std::slice::from_raw_parts(indexes, count as usize) };
        owner.navigation.borrow_mut().set_pages(pages)?;
        owner.update_host_viewport();
        Ok(())
    }

    fn GetCurrentPage(&self) -> windows::core::Result<u32> {
        Ok(self.owner()?.navigation.borrow().page() as u32)
    }
}

impl ITfCandidateListUIElementBehavior_Impl for CandidateElement_Impl {
    fn SetSelection(&self, index: u32) -> windows::core::Result<()> {
        let owner = self.owner()?;
        if owner.navigation.borrow().selection() == Some(index as usize) {
            return Ok(());
        }
        owner.navigation.borrow_mut().select(index as usize)?;
        if owner.custom_ui.get() {
            owner.reset_navigation();
            owner.send_custom_snapshot();
        } else {
            owner.update_host_viewport();
        }
        Ok(())
    }

    fn Finalize(&self) -> windows::core::Result<()> {
        let owner = self.owner()?;
        let id = {
            let navigation = owner.navigation.borrow();
            if !navigation.selectable() {
                return Err(E_FAIL.into());
            }
            navigation.selected_candidate_id().ok_or(E_FAIL)?
        };
        owner.queue_host_action(CandidateAction::Select { candidate_id: id });
        Ok(())
    }

    fn Abort(&self) -> windows::core::Result<()> {
        self.owner()?.queue_host_action(CandidateAction::Cancel);
        Ok(())
    }
}

impl CandidatePresenter {
    pub(super) fn new() -> Rc<Self> {
        Rc::new_cyclic(|self_weak| Self {
            self_weak: self_weak.clone(),
            navigation: RefCell::new(CandidateNavigationState::default()),
            visible: Cell::new(false),
            transport: RefCell::new(None),
            ui_element_mgr: RefCell::new(None),
            document_manager: RefCell::new(None),
            registration: RefCell::new(None),
            custom_ui: Cell::new(false),
            shown: Cell::new(false),
            updated_flags: Cell::new(0),
            epoch: Cell::new(0),
            lifetime_id: Cell::new(0),
            actions: RefCell::new(VecDeque::new()),
            waker: Cell::new(None),
        })
    }

    pub(super) fn activate(&self, manager: &ITfThreadMgr) {
        self.ui_element_mgr
            .replace(manager.cast::<ITfUIElementMgr>().ok());
        match CandidateTransport::start() {
            Ok(transport) => {
                runtime::runtime_log("candidate transport started");
                self.transport.borrow_mut().replace(transport);
            }
            Err(error) => {
                runtime::runtime_log(&format!("candidate transport startup failed error={error}"));
                tsf_debug(&format!(
                    "candidate transport startup failed (error {})",
                    error.raw_os_error().unwrap_or_default()
                ));
            }
        }
    }

    pub(super) fn set_waker(&self, waker: Option<ThreadWaker>) {
        self.waker.set(waker);
        if let Some(waker) = waker {
            if let Some(transport) = self.transport.borrow().as_ref() {
                transport.set_action_waker(move || {
                    if !waker.wake() {
                        tsf_debug("candidate wake lost; the click waits for the next key");
                    }
                });
            }
        }
    }

    pub(super) fn deactivate(&self) {
        self.waker.set(None);
        self.end_ui();
        self.transport.borrow_mut().take();
        self.ui_element_mgr.borrow_mut().take();
        self.set_active_context(None);
        self.reset_navigation();
        self.visible.set(false);
    }

    pub(super) fn set_active_context(&self, document_manager: Option<ITfDocumentMgr>) {
        self.document_manager.replace(document_manager);
    }

    #[cfg(test)]
    pub(super) fn is_visible(&self) -> bool {
        self.visible.get()
    }

    pub(super) fn hide(&self) {
        self.visible.set(false);
    }

    /// Leaving the owning document hides the surface; returning does not restore it.
    pub(super) fn on_document_focus(&self, matches_active_document: bool) {
        if !matches_active_document {
            self.hide();
        }
    }

    pub(super) fn on_composition_terminated(&self) {
        self.hide();
        self.drain_transport_queues();
    }

    pub(super) fn cancel_session(&self, send_ended_snapshot: bool) {
        self.reset_navigation();
        self.drain_transport_queues();
        self.hide();
        self.set_active_context(None);
        if send_ended_snapshot {
            let _ = self.present(CandidatePresentation::Snapshot(candidate_snapshot(
                &ended_view(),
                ScreenRect::default(),
            )));
        }
    }

    pub(super) fn reset_navigation(&self) {
        self.navigation.borrow_mut().reset_view();
    }

    pub(super) fn on_view_stored(&self, update_kind: CandidateUpdateKind, has_appended: bool) {
        match update_kind {
            CandidateUpdateKind::Keep => {}
            CandidateUpdateKind::Append => {
                if has_appended {
                    self.navigation.borrow_mut().invalidate_viewport();
                }
            }
            CandidateUpdateKind::Replace => {
                self.reset_navigation();
            }
        }
    }

    pub(super) fn present(&self, presentation: CandidatePresentation) -> bool {
        match presentation {
            CandidatePresentation::Snapshot(snapshot) => {
                let visible = snapshot.visible;
                self.visible.set(visible);
                self.update_ui(snapshot);
                self.send_custom_snapshot();
                visible
            }
            CandidatePresentation::State {
                composing,
                selectable,
                anchor,
                appended,
            } => {
                self.visible.set(composing);
                let state = CandidateStateUpdate {
                    visible: composing,
                    selectable,
                    anchor,
                };
                self.update_ui_state(state);
                if let Some(transport) = self.transport.borrow().as_ref() {
                    let _ = transport.send_state(state);
                }
                if !appended.is_empty() {
                    self.append_ui(appended);
                }
                composing
            }
        }
    }

    pub(super) fn update_anchor(&self, anchor: ScreenRect) {
        if !self.visible.get() || !self.navigation.borrow_mut().update_anchor(anchor) {
            return;
        }
        if let Some(transport) = self.transport.borrow().as_ref() {
            let _ = transport.send_anchor(anchor);
        }
    }

    pub(super) fn navigate(&self, nav: CandidateNav, has_current_view: bool) {
        if self.navigate_host(nav) {
            return;
        }
        if !has_current_view {
            return;
        }
        let Some((navigation_id, selected_id)) =
            self.navigation.borrow_mut().project_custom_navigation(nav)
        else {
            return;
        };
        if let Some(transport) = self.transport.borrow().as_ref() {
            transport.remember_selection(selected_id);
            if transport.is_connected() {
                transport.send_intent(CandidateIntent::new(navigation_id, nav));
            }
        }
        self.notify_ui(VIEWPORT_UPDATED);
    }

    pub(super) fn key_context(&self, view: Option<&SessionView>) -> Option<KeyCandidateViewport> {
        self.navigation.borrow().current_key_context(view)
    }

    pub(super) fn collect_pending_actions(&self, selectable: bool) -> Vec<CandidateAction> {
        let mut pending = Vec::new();
        let current_epoch = self.epoch.get();
        let host_actions: Vec<_> = self.actions.borrow_mut().drain(..).collect();
        for (epoch, action) in host_actions {
            if epoch == current_epoch {
                pending.push(action);
            }
        }

        let reconnected = self
            .transport
            .borrow()
            .as_ref()
            .is_some_and(CandidateTransport::take_reconnected);
        if reconnected {
            self.reset_navigation();
            self.update_host_viewport();
        }

        let (actions, viewports) = {
            let transport = self.transport.borrow();
            match transport.as_ref() {
                Some(transport) => (transport.drain_actions(), transport.drain_viewports()),
                None => (Vec::new(), Vec::new()),
            }
        };

        if self.custom_ui.get() {
            for (revision, action) in actions {
                let current = self
                    .transport
                    .borrow()
                    .as_ref()
                    .is_some_and(|transport| transport.is_current_snapshot(revision));
                if current {
                    pending.push(action);
                }
            }
            for viewport in viewports {
                self.apply_viewport(viewport, selectable);
            }
        }
        pending
    }

    fn apply_viewport(&self, viewport: CandidateViewport, selectable: bool) {
        let selected_id = viewport.selected_id;
        let accepted = selectable && self.accept_custom_viewport(viewport);
        if accepted {
            if let Some(transport) = self.transport.borrow().as_ref() {
                transport.remember_selection(selected_id);
            }
            self.notify_ui(VIEWPORT_UPDATED);
        }
    }

    fn drain_transport_queues(&self) {
        if let Some(transport) = self.transport.borrow().as_ref() {
            transport.drain_actions();
            transport.drain_viewports();
        }
    }

    fn append_ui(&self, candidates: Vec<CandidateItem>) {
        self.navigation.borrow_mut().append(&candidates);
        if self.custom_ui.get() {
            if let Some(transport) = self.transport.borrow().as_ref() {
                transport.append_candidates(candidates);
            }
        } else {
            self.update_host_viewport();
        }
        self.notify_ui(UPDATED);
    }

    fn end_ui(&self) {
        self.lifetime_id.set(self.lifetime_id.get().wrapping_add(1));
        let registration = self.registration.borrow_mut().take();
        self.custom_ui.set(false);
        self.shown.set(false);
        self.actions.borrow_mut().clear();
        if let Some((manager, id)) = registration {
            // SAFETY: `manager` and `id` were obtained from a prior `BeginUIElement` call on this thread.
            let _ = unsafe { manager.EndUIElement(id) };
        }
    }

    fn ui_active(visible: bool, selectable: bool, count: usize, registered: bool) -> bool {
        visible && (count != 0 || (!selectable && registered))
    }

    fn update_ui(&self, snapshot: CandidateSnapshot) {
        let active = Self::ui_active(
            snapshot.visible,
            snapshot.selectable,
            snapshot.candidates.len(),
            self.registration.borrow().is_some(),
        );
        self.epoch.set(self.epoch.get().wrapping_add(1));
        self.navigation.borrow_mut().update(snapshot);
        if !active {
            self.end_ui();
            return;
        }
        self.ensure_registered();
        self.update_host_viewport();
        self.notify_ui(UPDATED);
    }

    /// Applies visibility and selectability changes while retaining the current
    /// rows, measured pages, host selection, and candidate-window navigation.
    fn update_ui_state(&self, state: CandidateStateUpdate) {
        let registered = self.registration.borrow().is_some();
        let nav_active = |navigation: &CandidateNavigationState| {
            Self::ui_active(
                navigation.visible(),
                navigation.selectable(),
                navigation.count(),
                registered,
            )
        };
        let (changed, was_active, active) = {
            let mut navigation = self.navigation.borrow_mut();
            let was_active = nav_active(&navigation);
            let changed = navigation.update_state(state);
            let active = nav_active(&navigation);
            (changed, was_active, active)
        };
        if !active {
            if self.registration.borrow().is_some() {
                self.end_ui();
            }
            if changed {
                self.notify_ui(UPDATED);
            }
            return;
        }
        if !was_active {
            self.ensure_registered();
        }
        if changed {
            self.notify_ui(UPDATED);
        }
    }

    fn ensure_registered(&self) {
        if self.registration.borrow().is_none() {
            let manager = self.ui_element_mgr.borrow().clone();
            if let Some(manager) = manager {
                self.begin_ui(manager);
            }
        }
    }

    fn begin_ui(&self, manager: ITfUIElementMgr) {
        self.updated_flags.set(UPDATED);
        let lifetime_id = self.lifetime_id.get();
        let element: ITfCandidateListUIElementBehavior = CandidateElement {
            owner: self.self_weak.clone(),
            lifetime_id,
            _lifetime: ObjectLifetime::new(),
        }
        .into();
        let mut show = true.into();
        let mut id = 0;
        // SAFETY: all out-pointers are valid stack references and `element` is a live COM object.
        match unsafe { manager.BeginUIElement(&element, &mut show, &mut id) } {
            Ok(()) => {
                if self.lifetime_id.get() != lifetime_id {
                    // SAFETY: `id` was returned by the matching `BeginUIElement` call above.
                    let _ = unsafe { manager.EndUIElement(id) };
                    return;
                }
                self.custom_ui.set(show.as_bool());
                self.registration.borrow_mut().replace((manager, id));
            }
            Err(error) => {
                self.end_ui();
                tsf_error("BeginUIElement", &error);
            }
        }
    }

    fn notify_ui(&self, flags: u32) {
        self.updated_flags.set(flags);
        let registration = self.registration.borrow().clone();
        if let Some((manager, id)) = registration {
            // SAFETY: `manager` and `id` remain valid until `EndUIElement` takes them.
            let _ = unsafe { manager.UpdateUIElement(id) };
        }
    }

    fn show_host_ui(&self, show: bool) {
        if self.custom_ui.replace(show) == show {
            return;
        }
        self.shown.set(false);
        // BeginUIElement may synchronously call Show before permission is final.
        if self.registration.borrow().is_none() {
            return;
        }
        self.reset_navigation();
        self.send_custom_snapshot();
        if !show {
            self.update_host_viewport();
            if let Some(waker) = self.waker.get() {
                let _ = waker.wake();
            }
        }
    }

    fn send_custom_snapshot(&self) {
        let snapshot = self
            .navigation
            .borrow()
            .custom_snapshot(self.custom_ui.get());
        if let Some(transport) = self.transport.borrow().as_ref() {
            let _ = transport.send_snapshot(snapshot);
        }
    }

    fn update_host_viewport(&self) {
        let mut navigation = self.navigation.borrow_mut();
        if navigation.visible() && navigation.count() != 0 {
            navigation.project_viewport(self.custom_ui.get());
        }
    }

    fn accept_custom_viewport(&self, viewport: CandidateViewport) -> bool {
        let accepted = self
            .navigation
            .borrow_mut()
            .accept_custom_viewport(viewport);
        if accepted {
            self.shown.set(true);
        }
        accepted
    }

    fn navigate_host(&self, nav: CandidateNav) -> bool {
        if self.custom_ui.get() {
            return false;
        }
        self.navigation.borrow_mut().navigate_host(nav);
        self.notify_ui(VIEWPORT_UPDATED);
        true
    }

    fn queue_host_action(&self, action: CandidateAction) {
        self.actions
            .borrow_mut()
            .push_back((self.epoch.get(), action));
        if let Some(waker) = self.waker.get() {
            let _ = waker.wake();
        }
    }

    #[cfg(test)]
    pub(super) fn project_custom_navigation_for_test(
        &self,
        nav: CandidateNav,
    ) -> Option<(u32, Option<u32>)> {
        self.navigation.borrow_mut().project_custom_navigation(nav)
    }

    #[cfg(test)]
    pub(super) fn apply_viewport_for_test(&self, viewport: CandidateViewport, selectable: bool) {
        self.apply_viewport(viewport, selectable);
    }

    #[cfg(test)]
    pub(super) fn set_visible_for_test(&self, visible: bool) {
        self.visible.set(visible);
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(candidate_presenter);
}
