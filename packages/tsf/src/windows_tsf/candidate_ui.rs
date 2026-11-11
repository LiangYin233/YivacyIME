use super::candidate_navigation::CandidateNavigationState;
use super::*;
use std::collections::VecDeque;
use windows::Win32::Foundation::E_INVALIDARG;
use windows::Win32::UI::TextServices::{
    ITfCandidateListUIElementBehavior, ITfCandidateListUIElementBehavior_Impl,
    ITfCandidateListUIElement_Impl, ITfUIElementMgr, ITfUIElement_Impl, TF_CLUIE_COUNT,
    TF_CLUIE_CURRENTPAGE, TF_CLUIE_DOCUMENTMGR, TF_CLUIE_PAGEINDEX, TF_CLUIE_SELECTION,
    TF_CLUIE_STRING,
};
use yivacy_ipc::CandidateStateUpdate;

pub(super) const VIEWPORT_UPDATED: u32 =
    TF_CLUIE_CURRENTPAGE | TF_CLUIE_PAGEINDEX | TF_CLUIE_SELECTION;
const UPDATED: u32 = TF_CLUIE_COUNT | TF_CLUIE_DOCUMENTMGR | TF_CLUIE_STRING | VIEWPORT_UPDATED;
const ELEMENT_GUID: GUID = GUID::from_u128(0x0323629e_73a0_4905_8e8f_7c6f85df419a);

#[derive(Default)]
pub(super) struct CandidateUi {
    navigation: RefCell<CandidateNavigationState>,
    registration: RefCell<Option<(ITfUIElementMgr, u32)>>,
    custom_ui: Cell<bool>,
    shown: Cell<bool>,
    updated_flags: Cell<u32>,
    epoch: Cell<u64>,
    lifetime_id: Cell<u64>,
    actions: RefCell<VecDeque<(u64, CandidateAction)>>,
}

#[implement(ITfCandidateListUIElementBehavior)]
struct CandidateElement {
    owner: Weak<SharedState>,
    lifetime_id: u64,
    _lifetime: ObjectLifetime,
}

impl CandidateElement_Impl {
    fn owner(&self) -> windows::core::Result<Rc<SharedState>> {
        self.owner
            .upgrade()
            .filter(|owner| owner.candidate_ui.lifetime_id.get() == self.lifetime_id)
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
        self.owner()?.show_candidate_ui(show.as_bool());
        Ok(())
    }
    fn IsShown(&self) -> windows::core::Result<windows::core::BOOL> {
        let owner = self.owner()?;
        let connected = owner
            .transport
            .borrow()
            .as_ref()
            .is_some_and(CandidateTransport::is_connected);
        Ok((owner.candidate_ui.shown.get() && connected).into())
    }
}

impl ITfCandidateListUIElement_Impl for CandidateElement_Impl {
    fn GetUpdatedFlags(&self) -> windows::core::Result<u32> {
        Ok(self.owner()?.candidate_ui.updated_flags.get())
    }
    fn GetDocumentMgr(&self) -> windows::core::Result<ITfDocumentMgr> {
        self.owner()?
            .active_context
            .borrow()
            .as_ref()
            .and_then(|state| state.document_manager.clone())
            .ok_or_else(|| E_FAIL.into())
    }
    fn GetCount(&self) -> windows::core::Result<u32> {
        Ok(self.owner()?.candidate_ui.navigation.borrow().count() as u32)
    }
    fn GetSelection(&self) -> windows::core::Result<u32> {
        self.owner()?
            .candidate_ui
            .navigation
            .borrow()
            .selection()
            .map(|index| index as u32)
            .ok_or_else(|| windows::core::Error::from_hresult(S_FALSE))
    }
    fn GetString(&self, index: u32) -> windows::core::Result<BSTR> {
        self.owner()?
            .candidate_ui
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
        let navigation = owner.candidate_ui.navigation.borrow();
        unsafe {
            *count = navigation.page_starts().len() as u32;
        }
        if size == 0 {
            return Ok(());
        }
        if (size as usize) < navigation.page_starts().len() {
            return Err(E_INVALIDARG.into());
        }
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
        if owner.custom_candidate_ui() {
            return Err(E_FAIL.into());
        }
        if indexes.is_null()
            || count == 0
            || count as usize > owner.candidate_ui.navigation.borrow().count()
        {
            return Err(E_INVALIDARG.into());
        }
        let pages = unsafe { std::slice::from_raw_parts(indexes, count as usize) };
        owner
            .candidate_ui
            .navigation
            .borrow_mut()
            .set_pages(pages)?;
        owner.update_host_viewport();
        Ok(())
    }
    fn GetCurrentPage(&self) -> windows::core::Result<u32> {
        Ok(self.owner()?.candidate_ui.navigation.borrow().page() as u32)
    }
}

impl ITfCandidateListUIElementBehavior_Impl for CandidateElement_Impl {
    fn SetSelection(&self, index: u32) -> windows::core::Result<()> {
        let owner = self.owner()?;
        if owner.candidate_ui.navigation.borrow().selection() == Some(index as usize) {
            return Ok(());
        }
        owner
            .candidate_ui
            .navigation
            .borrow_mut()
            .select(index as usize)?;
        if owner.candidate_ui.custom_ui.get() {
            owner.reset_candidate_navigation();
            owner.send_custom_candidate_snapshot();
        } else {
            owner.update_host_viewport();
        }
        Ok(())
    }
    fn Finalize(&self) -> windows::core::Result<()> {
        let owner = self.owner()?;
        let id = {
            let navigation = owner.candidate_ui.navigation.borrow();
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

impl SharedState {
    pub(super) fn append_candidate_ui(&self, candidates: Vec<yivacy_ipc::CandidateItem>) {
        {
            self.candidate_ui
                .navigation
                .borrow_mut()
                .append(&candidates);
        }
        if self.custom_candidate_ui() {
            if let Some(transport) = self.transport.borrow().as_ref() {
                transport.append_candidates(candidates);
            }
        }
        self.update_host_viewport();
        self.notify_candidate_ui(UPDATED);
    }
    pub(super) fn end_candidate_ui(&self) {
        self.candidate_ui
            .lifetime_id
            .set(self.candidate_ui.lifetime_id.get().wrapping_add(1));
        let registration = self.candidate_ui.registration.borrow_mut().take();
        self.candidate_ui.custom_ui.set(false);
        self.candidate_ui.shown.set(false);
        self.candidate_ui.actions.borrow_mut().clear();
        if let Some((manager, id)) = registration {
            let _ = unsafe { manager.EndUIElement(id) };
        }
    }

    pub(super) fn update_candidate_ui(&self, snapshot: CandidateSnapshot) {
        let active = snapshot.visible && !snapshot.candidates.is_empty();
        self.candidate_ui
            .epoch
            .set(self.candidate_ui.epoch.get().wrapping_add(1));
        self.candidate_ui.navigation.borrow_mut().update(snapshot);
        if !active {
            self.end_candidate_ui();
            return;
        }
        if self.candidate_ui.registration.borrow().is_none() {
            let manager = self
                .thread_manager
                .borrow()
                .as_ref()
                .and_then(|manager| manager.cast::<ITfUIElementMgr>().ok());
            if let Some(manager) = manager {
                self.begin_candidate_ui(manager);
            }
        }
        self.update_host_viewport();
        self.notify_candidate_ui(UPDATED);
    }

    /// Applies visibility and selectability changes while retaining the current
    /// rows, measured pages, host selection, and candidate-window navigation.
    pub(super) fn update_candidate_ui_state(&self, state: CandidateStateUpdate) {
        let (changed, was_active, active) = {
            let mut navigation = self.candidate_ui.navigation.borrow_mut();
            let was_active = navigation.visible() && navigation.count() != 0;
            let changed = navigation.update_state(state);
            let active = navigation.visible() && navigation.count() != 0;
            (changed, was_active, active)
        };
        if !active {
            if self.candidate_ui.registration.borrow().is_some() {
                self.end_candidate_ui();
            }
            if changed {
                self.notify_candidate_ui(UPDATED);
            }
            return;
        }
        if !was_active && self.candidate_ui.registration.borrow().is_none() {
            let manager = self
                .thread_manager
                .borrow()
                .as_ref()
                .and_then(|manager| manager.cast::<ITfUIElementMgr>().ok());
            if let Some(manager) = manager {
                self.begin_candidate_ui(manager);
            }
        }
        if changed {
            self.notify_candidate_ui(UPDATED);
        }
    }

    fn begin_candidate_ui(&self, manager: ITfUIElementMgr) {
        self.candidate_ui.updated_flags.set(UPDATED);
        let lifetime_id = self.candidate_ui.lifetime_id.get();
        let element: ITfCandidateListUIElementBehavior = CandidateElement {
            owner: self.self_weak.clone(),
            lifetime_id,
            _lifetime: ObjectLifetime::new(),
        }
        .into();
        let mut show = true.into();
        let mut id = 0;
        match unsafe { manager.BeginUIElement(&element, &mut show, &mut id) } {
            Ok(()) => {
                if self.candidate_ui.lifetime_id.get() != lifetime_id {
                    let _ = unsafe { manager.EndUIElement(id) };
                    return;
                }
                self.candidate_ui.custom_ui.set(show.as_bool());
                self.candidate_ui
                    .registration
                    .borrow_mut()
                    .replace((manager, id));
            }
            Err(error) => {
                self.end_candidate_ui();
                tsf_error("BeginUIElement", &error);
            }
        }
    }

    pub(super) fn notify_candidate_ui(&self, flags: u32) {
        self.candidate_ui.updated_flags.set(flags);
        let registration = self.candidate_ui.registration.borrow().clone();
        if let Some((manager, id)) = registration {
            let _ = unsafe { manager.UpdateUIElement(id) };
        }
    }

    pub(super) fn reset_candidate_navigation(&self) {
        self.candidate_ui.navigation.borrow_mut().reset_view();
    }

    pub(super) fn invalidate_candidate_viewport(&self) {
        self.candidate_ui
            .navigation
            .borrow_mut()
            .invalidate_viewport();
    }

    fn show_candidate_ui(&self, show: bool) {
        if self.candidate_ui.custom_ui.replace(show) == show {
            return;
        }
        self.candidate_ui.shown.set(false);
        // BeginUIElement may synchronously call Show before permission is final.
        if self.candidate_ui.registration.borrow().is_none() {
            return;
        }
        self.reset_candidate_navigation();
        self.send_custom_candidate_snapshot();
        if !show {
            self.update_host_viewport();
            if let Some(waker) = self.action_waker() {
                let _ = waker.wake();
            }
        }
    }

    pub(super) fn send_custom_candidate_snapshot(&self) {
        let snapshot = self
            .candidate_ui
            .navigation
            .borrow()
            .custom_snapshot(self.custom_candidate_ui());
        self.send_candidate_snapshot_raw(snapshot);
    }

    pub(super) fn update_candidate_anchor(&self, anchor: ScreenRect) -> bool {
        self.candidate_ui
            .navigation
            .borrow_mut()
            .update_anchor(anchor)
    }

    pub(super) fn update_host_viewport(&self) {
        if self.active_context.borrow().is_some() {
            self.candidate_ui
                .navigation
                .borrow_mut()
                .project_viewport(self.custom_candidate_ui());
        }
    }

    pub(super) fn project_custom_candidate_navigation(
        &self,
        nav: CandidateNav,
    ) -> Option<(u32, Option<u32>)> {
        self.candidate_ui
            .navigation
            .borrow_mut()
            .project_custom_navigation(nav)
    }

    pub(super) fn accept_custom_candidate_viewport(&self, viewport: CandidateViewport) -> bool {
        let accepted = self
            .candidate_ui
            .navigation
            .borrow_mut()
            .accept_custom_viewport(viewport);
        if accepted {
            self.candidate_ui.shown.set(true);
        }
        accepted
    }

    pub(super) fn candidate_key_context(
        &self,
        view: Option<&SessionView>,
    ) -> Option<yivacy_ipc::engine::KeyCandidateViewport> {
        self.candidate_ui
            .navigation
            .borrow()
            .current_key_context(view)
    }

    pub(super) fn navigate_host_candidates(&self, nav: CandidateNav) -> bool {
        if self.candidate_ui.custom_ui.get() {
            return false;
        }
        self.candidate_ui.navigation.borrow_mut().navigate_host(nav);
        self.notify_candidate_ui(VIEWPORT_UPDATED);
        true
    }

    pub(super) fn custom_candidate_ui(&self) -> bool {
        self.candidate_ui.custom_ui.get()
    }

    fn queue_host_action(&self, action: CandidateAction) {
        self.candidate_ui
            .actions
            .borrow_mut()
            .push_back((self.candidate_ui.epoch.get(), action));
        if let Some(waker) = self.action_waker() {
            let _ = waker.wake();
        }
    }

    pub(super) fn apply_host_actions(&self) {
        let actions: Vec<_> = self.candidate_ui.actions.borrow_mut().drain(..).collect();
        for (epoch, action) in actions {
            if epoch == self.candidate_ui.epoch.get() {
                self.apply_candidate_action(action);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(candidate_ui);
}
