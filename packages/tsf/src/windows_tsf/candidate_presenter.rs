//! Native COM UIElement negotiation and UIless candidate list presenter.
//!
//! Custom candidate rendering lives server-side (`yivacy-server` <-> `yivacy-ui`).
//! TSF negotiates `ITfUIElementMgr::BeginUIElement` with the host application
//! and renders `ITfCandidateListUIElement` locally only when `custom_ui == false`.

use super::super::notify::ThreadWaker;
use super::candidate_navigation::HostCandidateList;
use super::{guard_com, tsf_error, ObjectLifetime};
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
use yivacy_ipc::engine::KeyCandidateViewport;
use yivacy_ipc::{CandidateNav, HostCandidateBatch};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LocalCandidateAction {
    Select { candidate_id: u32 },
    Cancel,
}

const VIEWPORT_UPDATED: u32 = TF_CLUIE_CURRENTPAGE | TF_CLUIE_PAGEINDEX | TF_CLUIE_SELECTION;
const UPDATED: u32 = TF_CLUIE_COUNT | TF_CLUIE_DOCUMENTMGR | TF_CLUIE_STRING | VIEWPORT_UPDATED;
const ELEMENT_GUID: GUID = GUID::from_u128(0x0323629e_73a0_4905_8e8f_7c6f85df419a);

/// Negotiates `ITfUIElementMgr` visibility and serves UIless candidate rows.
pub(super) struct CandidatePresenter {
    self_weak: Weak<CandidatePresenter>,
    host: RefCell<HostCandidateList>,
    ui_element_mgr: RefCell<Option<ITfUIElementMgr>>,
    document_manager: RefCell<Option<ITfDocumentMgr>>,
    registration: RefCell<Option<(ITfUIElementMgr, u32)>>,
    custom_ui: Cell<bool>,
    updated_flags: Cell<u32>,
    epoch: Cell<u64>,
    lifetime_id: Cell<u64>,
    actions: RefCell<VecDeque<(u64, LocalCandidateAction)>>,
    waker: Cell<Option<ThreadWaker>>,
    presentation_dirty: Cell<bool>,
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
        guard_com("CandidateElement::GetDescription", || {
            Ok(BSTR::from("Yivacy candidates"))
        })
    }

    fn GetGUID(&self) -> windows::core::Result<GUID> {
        guard_com("CandidateElement::GetGUID", || Ok(ELEMENT_GUID))
    }

    fn Show(&self, show: windows::core::BOOL) -> windows::core::Result<()> {
        guard_com("CandidateElement::Show", || {
            self.owner()?.show_host_ui(show.as_bool());
            Ok(())
        })
    }

    fn IsShown(&self) -> windows::core::Result<windows::core::BOOL> {
        guard_com("CandidateElement::IsShown", || {
            let owner = self.owner()?;
            Ok((owner.custom_ui.get() && owner.registration.borrow().is_some()).into())
        })
    }
}

impl ITfCandidateListUIElement_Impl for CandidateElement_Impl {
    fn GetUpdatedFlags(&self) -> windows::core::Result<u32> {
        guard_com("CandidateElement::GetUpdatedFlags", || {
            Ok(self.owner()?.updated_flags.get())
        })
    }

    fn GetDocumentMgr(&self) -> windows::core::Result<ITfDocumentMgr> {
        guard_com("CandidateElement::GetDocumentMgr", || {
            self.owner()?
                .document_manager
                .borrow()
                .clone()
                .ok_or_else(|| E_FAIL.into())
        })
    }

    fn GetCount(&self) -> windows::core::Result<u32> {
        guard_com("CandidateElement::GetCount", || {
            Ok(self.owner()?.host.borrow().count() as u32)
        })
    }

    fn GetSelection(&self) -> windows::core::Result<u32> {
        guard_com("CandidateElement::GetSelection", || {
            self.owner()?
                .host
                .borrow()
                .selection()
                .map(|index| index as u32)
                .ok_or_else(|| windows::core::Error::from_hresult(S_FALSE))
        })
    }

    fn GetString(&self, index: u32) -> windows::core::Result<BSTR> {
        guard_com("CandidateElement::GetString", || {
            self.owner()?
                .host
                .borrow()
                .candidate_text(index as usize)
                .map(BSTR::from)
                .ok_or_else(|| E_INVALIDARG.into())
        })
    }

    fn GetPageIndex(
        &self,
        indexes: *mut u32,
        size: u32,
        count: *mut u32,
    ) -> windows::core::Result<()> {
        guard_com("CandidateElement::GetPageIndex", || {
            if count.is_null() || (size != 0 && indexes.is_null()) {
                return Err(E_POINTER.into());
            }
            let owner = self.owner()?;
            let host = owner.host.borrow();
            // SAFETY: `count` was verified non-null above.
            unsafe {
                *count = host.page_starts().len() as u32;
            }
            if size == 0 {
                return Ok(());
            }
            if (size as usize) < host.page_starts().len() {
                return Err(E_INVALIDARG.into());
            }
            // SAFETY: `indexes` is non-null and has space for `page_starts().len()` elements.
            unsafe {
                std::ptr::copy_nonoverlapping(
                    host.page_starts().as_ptr(),
                    indexes,
                    host.page_starts().len(),
                );
            }
            Ok(())
        })
    }

    fn SetPageIndex(&self, indexes: *const u32, count: u32) -> windows::core::Result<()> {
        guard_com("CandidateElement::SetPageIndex", || {
            let owner = self.owner()?;
            if owner.custom_ui.get() {
                return Err(E_FAIL.into());
            }
            if indexes.is_null() || count == 0 || count as usize > owner.host.borrow().count() {
                return Err(E_INVALIDARG.into());
            }
            // SAFETY: `indexes` is non-null and `count > 0` was checked above.
            let pages = unsafe { std::slice::from_raw_parts(indexes, count as usize) };
            let result = owner.host.borrow_mut().set_pages(pages);
            result
        })
    }

    fn GetCurrentPage(&self) -> windows::core::Result<u32> {
        guard_com("CandidateElement::GetCurrentPage", || {
            Ok(self.owner()?.host.borrow().page() as u32)
        })
    }
}

impl ITfCandidateListUIElementBehavior_Impl for CandidateElement_Impl {
    fn SetSelection(&self, index: u32) -> windows::core::Result<()> {
        guard_com("CandidateElement::SetSelection", || {
            let owner = self.owner()?;
            if owner.custom_ui.get() {
                return Err(E_FAIL.into());
            }
            if owner.host.borrow().selection() == Some(index as usize) {
                return Ok(());
            }
            let result = owner.host.borrow_mut().select(index as usize);
            result
        })
    }

    fn Finalize(&self) -> windows::core::Result<()> {
        guard_com("CandidateElement::Finalize", || {
            let owner = self.owner()?;
            let id = {
                let host = owner.host.borrow();
                if !host.selectable() {
                    return Err(E_FAIL.into());
                }
                host.selected_candidate_id().ok_or(E_FAIL)?
            };
            owner.queue_host_action(LocalCandidateAction::Select { candidate_id: id });
            Ok(())
        })
    }

    fn Abort(&self) -> windows::core::Result<()> {
        guard_com("CandidateElement::Abort", || {
            self.owner()?
                .queue_host_action(LocalCandidateAction::Cancel);
            Ok(())
        })
    }
}

impl CandidatePresenter {
    pub(super) fn new() -> Rc<Self> {
        Rc::new_cyclic(|self_weak| Self {
            self_weak: self_weak.clone(),
            host: RefCell::new(HostCandidateList::default()),
            ui_element_mgr: RefCell::new(None),
            document_manager: RefCell::new(None),
            registration: RefCell::new(None),
            custom_ui: Cell::new(true),
            updated_flags: Cell::new(0),
            epoch: Cell::new(0),
            lifetime_id: Cell::new(0),
            actions: RefCell::new(VecDeque::new()),
            waker: Cell::new(None),
            presentation_dirty: Cell::new(false),
        })
    }

    pub(super) fn activate(&self, manager: &ITfThreadMgr) {
        super::replace_slot(&self.ui_element_mgr, manager.cast::<ITfUIElementMgr>().ok());
    }

    pub(super) fn set_waker(&self, waker: Option<ThreadWaker>) {
        self.waker.set(waker);
    }

    pub(super) fn deactivate(&self) {
        self.waker.set(None);
        self.clear();
        super::clear_slot(&self.ui_element_mgr);
        self.set_active_context(None);
    }

    pub(super) fn set_active_context(&self, document_manager: Option<ITfDocumentMgr>) {
        let old = self.document_manager.replace(document_manager);
        drop(old);
    }

    pub(super) fn custom_ui(&self) -> bool {
        self.custom_ui.get()
    }

    pub(super) fn take_presentation_dirty(&self) -> bool {
        self.presentation_dirty.replace(false)
    }

    pub(super) fn ensure_negotiated(&self) {
        if self.registration.borrow().is_none() {
            if let Some(manager) = self.ui_element_mgr.borrow().clone() {
                self.begin_ui(manager);
            }
        }
    }

    pub(super) fn clear(&self) {
        self.epoch.set(self.epoch.get().wrapping_add(1));
        self.host.borrow_mut().clear();
        self.end_ui();
    }

    pub(super) fn on_document_focus(&self, matches_active_document: bool) {
        if !matches_active_document {
            self.clear();
        }
    }

    pub(super) fn apply_host_candidates(&self, batch: HostCandidateBatch) {
        self.epoch.set(self.epoch.get().wrapping_add(1));
        let empty = batch.candidates.is_empty();
        self.host.borrow_mut().replace(batch);
        if empty {
            self.end_ui();
            return;
        }
        self.ensure_negotiated();
        self.notify_ui(UPDATED);
    }

    pub(super) fn navigate_host(&self, nav: CandidateNav) -> bool {
        if self.custom_ui.get() {
            return false;
        }
        self.host.borrow_mut().navigate(nav);
        self.notify_ui(VIEWPORT_UPDATED);
        true
    }

    pub(super) fn host_key_context(&self, composing: bool) -> Option<KeyCandidateViewport> {
        if self.custom_ui.get() {
            return None;
        }
        self.host.borrow().key_context(composing)
    }

    pub(super) fn contains_host_candidate(&self, candidate_id: u32) -> bool {
        self.host.borrow().contains_candidate(candidate_id)
    }

    pub(super) fn collect_pending_actions(&self) -> Vec<LocalCandidateAction> {
        let current_epoch = self.epoch.get();
        self.actions
            .borrow_mut()
            .drain(..)
            .filter_map(|(epoch, action)| (epoch == current_epoch).then_some(action))
            .collect()
    }

    fn end_ui(&self) {
        self.lifetime_id.set(self.lifetime_id.get().wrapping_add(1));
        let registration = self.registration.borrow_mut().take();
        self.custom_ui.set(true);
        self.actions.borrow_mut().clear();
        if let Some((manager, id)) = registration {
            // SAFETY: `manager` and `id` came from a matching `BeginUIElement` call.
            let _ = unsafe { manager.EndUIElement(id) };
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
        // SAFETY: `element` is a live COM object and out pointers are stack-allocated.
        match unsafe { manager.BeginUIElement(&element, &mut show, &mut id) } {
            Ok(()) => {
                if self.lifetime_id.get() != lifetime_id {
                    // SAFETY: `id` was returned by `BeginUIElement`.
                    let _ = unsafe { manager.EndUIElement(id) };
                    return;
                }
                let custom_ui = show.as_bool();
                if self.custom_ui.replace(custom_ui) != custom_ui {
                    self.presentation_dirty.set(true);
                }
                super::replace_slot(&self.registration, Some((manager, id)));
            }
            Err(error) => {
                self.end_ui();
                tsf_error("BeginUIElement", &error);
            }
        }
    }

    fn notify_ui(&self, flags: u32) {
        self.updated_flags.set(flags);
        if let Some((manager, id)) = self.registration.borrow().clone() {
            // SAFETY: `manager` and `id` remain valid until `EndUIElement`.
            let _ = unsafe { manager.UpdateUIElement(id) };
        }
    }

    pub(super) fn show_host_ui(&self, show: bool) {
        if self.custom_ui.replace(show) == show {
            return;
        }
        self.presentation_dirty.set(true);
        if let Some(waker) = self.waker.get() {
            let _ = waker.wake();
        }
    }

    fn queue_host_action(&self, action: LocalCandidateAction) {
        self.actions
            .borrow_mut()
            .push_back((self.epoch.get(), action));
        if let Some(waker) = self.waker.get() {
            let _ = waker.wake();
        }
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(candidate_presenter);
}
