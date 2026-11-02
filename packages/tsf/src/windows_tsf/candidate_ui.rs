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
    model: RefCell<CandidateModel>,
    registration: RefCell<Option<(ITfUIElementMgr, u32)>>,
    custom_ui: Cell<bool>,
    shown: Cell<bool>,
    updated_flags: Cell<u32>,
    epoch: Cell<u64>,
    lifetime_id: Cell<u64>,
    actions: RefCell<VecDeque<(u64, CandidateAction)>>,
}

impl CandidateUi {
    fn viewport_for_navigation(&self, navigation: &mut CandidateNavigation) -> CandidateViewport {
        let mut viewport = self.model.borrow().viewport();
        if self.custom_ui.get() {
            viewport.navigation_id = navigation.navigation_id;
            navigation.acknowledge(viewport.navigation_id);
        } else {
            navigation.reset_view();
        }
        viewport
    }
}

#[derive(Default)]
struct CandidateModel {
    measured: bool,
    snapshot: CandidateSnapshot,
    pages: Vec<u32>,
    page: usize,
    selection: Option<usize>,
}

impl CandidateModel {
    fn update(&mut self, snapshot: CandidateSnapshot) {
        self.measured = false;
        self.pages = (0..snapshot.candidates.len() as u32).step_by(7).collect();
        self.selection = snapshot
            .selected_id
            .and_then(|id| snapshot.candidates.iter().position(|item| item.id == id));
        self.page = self.selection.map_or(0, |index| self.page_for(index));
        self.snapshot = snapshot;
    }

    fn count(&self) -> usize {
        self.snapshot.candidates.len()
    }

    fn update_state(&mut self, state: CandidateStateUpdate) -> bool {
        let changed = self.snapshot.visible != state.visible
            || self.snapshot.selectable != state.selectable
            || self.snapshot.anchor != state.anchor;
        self.snapshot.visible = state.visible;
        self.snapshot.selectable = state.selectable;
        self.snapshot.anchor = state.anchor;
        changed
    }

    /// The self-drawn window always shows a highlight: the model selection when
    /// there is one, otherwise the first candidate. The host viewport is built
    /// from `selection` directly, so this fallback never reaches it.
    fn custom_snapshot(&self, show: bool) -> CandidateSnapshot {
        let mut snapshot = self.snapshot.clone();
        snapshot.visible &= show;
        let selected = match self.selection {
            Some(index) => Some(snapshot.candidates[index].id),
            None => snapshot.candidates.first().map(|item| item.id),
        };
        snapshot.selected_id = selected;
        snapshot
    }

    fn page_for(&self, index: usize) -> usize {
        self.pages
            .partition_point(|start| *start as usize <= index)
            .saturating_sub(1)
    }

    fn set_pages(&mut self, pages: &[u32]) -> windows::core::Result<()> {
        if pages.is_empty()
            || pages[0] != 0
            || pages.windows(2).any(|pair| pair[0] >= pair[1])
            || pages
                .last()
                .is_some_and(|last| *last as usize >= self.count())
            || pages
                .iter()
                .copied()
                .zip(
                    pages
                        .iter()
                        .copied()
                        .skip(1)
                        .chain(std::iter::once(self.count() as u32)),
                )
                .any(|(start, end)| end.saturating_sub(start) > yivacy_ipc::MAX_CANDIDATES as u32)
        {
            return Err(E_INVALIDARG.into());
        }
        self.pages = pages.to_vec();
        self.measured = true;
        self.page = self.selection.map_or(0, |index| self.page_for(index));
        Ok(())
    }

    fn select(&mut self, index: usize) -> windows::core::Result<()> {
        if index >= self.count() {
            return Err(E_INVALIDARG.into());
        }
        self.selection = Some(index);
        self.page = self.page_for(index);
        Ok(())
    }

    fn navigate(&mut self, nav: CandidateNav) {
        if self.count() == 0 {
            return;
        }
        match nav {
            CandidateNav::Page { delta } => {
                self.page = self
                    .page
                    .saturating_add_signed(isize::from(delta))
                    .min(self.pages.len() - 1);
                self.selection = None;
            }
            CandidateNav::Move { delta } => {
                let start = self.pages[self.page] as usize;
                let index = self
                    .selection
                    .unwrap_or(start)
                    .saturating_add_signed(isize::from(delta))
                    .min(self.count() - 1);
                let _ = self.select(index);
            }
        }
    }

    fn viewport(&self) -> CandidateViewport {
        let start = self.pages.get(self.page).copied().unwrap_or(0) as usize;
        let end = self
            .pages
            .get(self.page + 1)
            .copied()
            .map_or(self.count(), |end| end as usize);
        let candidates = &self.snapshot.candidates;
        CandidateViewport {
            page_starts: self.pages.clone(),
            navigation_id: 0,
            page_index: self.page as u16,
            visible_ids: candidates[start..end].iter().map(|item| item.id).collect(),
            selected_id: self.selection.map(|index| candidates[index].id),
        }
    }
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
        Ok(self.owner()?.candidate_ui.model.borrow().count() as u32)
    }
    fn GetSelection(&self) -> windows::core::Result<u32> {
        self.owner()?
            .candidate_ui
            .model
            .borrow()
            .selection
            .map(|index| index as u32)
            .ok_or_else(|| windows::core::Error::from_hresult(S_FALSE))
    }
    fn GetString(&self, index: u32) -> windows::core::Result<BSTR> {
        self.owner()?
            .candidate_ui
            .model
            .borrow()
            .snapshot
            .candidates
            .get(index as usize)
            .map(|item| BSTR::from(item.text.as_str()))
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
        let model = owner.candidate_ui.model.borrow();
        unsafe {
            *count = model.pages.len() as u32;
        }
        if size == 0 {
            return Ok(());
        }
        if (size as usize) < model.pages.len() {
            return Err(E_INVALIDARG.into());
        }
        unsafe {
            std::ptr::copy_nonoverlapping(model.pages.as_ptr(), indexes, model.pages.len());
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
            || count as usize > owner.candidate_ui.model.borrow().count()
        {
            return Err(E_INVALIDARG.into());
        }
        let pages = unsafe { std::slice::from_raw_parts(indexes, count as usize) };
        owner.candidate_ui.model.borrow_mut().set_pages(pages)?;
        owner.update_host_viewport();
        Ok(())
    }
    fn GetCurrentPage(&self) -> windows::core::Result<u32> {
        Ok(self.owner()?.candidate_ui.model.borrow().page as u32)
    }
}

impl ITfCandidateListUIElementBehavior_Impl for CandidateElement_Impl {
    fn SetSelection(&self, index: u32) -> windows::core::Result<()> {
        let owner = self.owner()?;
        if owner.candidate_ui.model.borrow().selection == Some(index as usize) {
            return Ok(());
        }
        owner
            .candidate_ui
            .model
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
            let model = owner.candidate_ui.model.borrow();
            let snapshot = &model.snapshot;
            if !snapshot.selectable {
                return Err(E_FAIL.into());
            }
            model
                .selection
                .and_then(|index| snapshot.candidates.get(index))
                .map(|item| item.id)
                .ok_or(E_FAIL)?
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
            let mut model = self.candidate_ui.model.borrow_mut();
            model.snapshot.candidates.extend_from_slice(&candidates);
            model.measured = false;
            model.pages = (0..model.count() as u32).step_by(7).collect();
            model.page = model.selection.map_or(0, |index| model.page_for(index));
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
        self.candidate_ui.model.borrow_mut().update(snapshot);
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
            let mut model = self.candidate_ui.model.borrow_mut();
            let was_active = model.snapshot.visible && !model.snapshot.candidates.is_empty();
            let changed = model.update_state(state);
            let active = model.snapshot.visible && !model.snapshot.candidates.is_empty();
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
        if let Some(state) = self.active_context.borrow_mut().as_mut() {
            state.navigation.reset_view();
            state.viewport = None;
        }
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
            .model
            .borrow()
            .custom_snapshot(self.custom_candidate_ui());
        self.send_candidate_snapshot_raw(snapshot);
    }

    pub(super) fn update_candidate_anchor(&self, anchor: ScreenRect) -> bool {
        let mut model = self.candidate_ui.model.borrow_mut();
        if model.snapshot.anchor == anchor {
            return false;
        }
        model.snapshot.anchor = anchor;
        true
    }

    pub(super) fn project_candidate_navigation(
        &self,
        nav: CandidateNav,
        navigation_id: u32,
    ) -> CandidateViewport {
        let mut model = self.candidate_ui.model.borrow_mut();
        let old_page = model.page;
        let old_selection = model.selection;
        model.navigate(nav);
        if matches!(nav, CandidateNav::Page { .. }) {
            model.selection = if model.page == old_page {
                old_selection
            } else {
                Some(model.pages[model.page] as usize)
            };
        }
        let mut viewport = model.viewport();
        viewport.navigation_id = navigation_id;
        viewport
    }

    pub(super) fn update_host_viewport(&self) {
        if let Some(state) = self.active_context.borrow_mut().as_mut() {
            state.viewport = Some(
                self.candidate_ui
                    .viewport_for_navigation(&mut state.navigation),
            );
        }
    }

    pub(super) fn navigate_host_candidates(&self, nav: CandidateNav) -> bool {
        if self.candidate_ui.custom_ui.get() {
            return false;
        }
        self.candidate_ui.model.borrow_mut().navigate(nav);
        self.update_host_viewport();
        self.notify_candidate_ui(VIEWPORT_UPDATED);
        true
    }

    pub(super) fn custom_candidate_ui(&self) -> bool {
        self.candidate_ui.custom_ui.get()
    }

    pub(super) fn accept_custom_viewport(&self, viewport: &CandidateViewport) -> bool {
        let mut model = self.candidate_ui.model.borrow_mut();
        if viewport.validate().is_err() {
            return false;
        }
        let page = usize::from(viewport.page_index);
        let Some(&start) = viewport.page_starts.get(page) else {
            return false;
        };
        let end = viewport
            .page_starts
            .get(page + 1)
            .copied()
            .map_or(model.count(), |end| end as usize);
        if model
            .snapshot
            .candidates
            .get(start as usize..end)
            .is_none_or(|items| {
                !items
                    .iter()
                    .map(|item| item.id)
                    .eq(viewport.visible_ids.iter().copied())
            })
            || model.set_pages(&viewport.page_starts).is_err()
        {
            return false;
        }
        model.page = page;
        model.selection = model
            .snapshot
            .candidates
            .iter()
            .position(|item| Some(item.id) == viewport.selected_id);
        self.candidate_ui.shown.set(true);
        true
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
