//! Native COM UIElement negotiation and UIless candidate list presenter.
//!
//! Custom candidate rendering lives server-side (`yivacy-server` <-> `yivacy-ui`).
//! TSF negotiates `ITfUIElementMgr::BeginUIElement` with the host application
//! and supplies candidate rows only when the host takes over rendering.

use super::super::notify::ThreadWaker;
use super::candidate_navigation::HostCandidateList;
use super::{ObjectLifetime, guard_com, tsf_error};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::{Rc, Weak};
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_POINTER, S_FALSE};
use windows::Win32::UI::TextServices::{
    ITfCandidateListUIElement_Impl, ITfCandidateListUIElementBehavior,
    ITfCandidateListUIElementBehavior_Impl, ITfDocumentMgr, ITfThreadMgr, ITfUIElement_Impl,
    ITfUIElementMgr, TF_CLUIE_COUNT, TF_CLUIE_CURRENTPAGE, TF_CLUIE_DOCUMENTMGR,
    TF_CLUIE_PAGEINDEX, TF_CLUIE_SELECTION, TF_CLUIE_STRING,
};
use windows::core::{BSTR, GUID, Interface, implement};
use yivacy_ipc::engine::KeyCandidateViewport;
use yivacy_ipc::{CandidateNav, CandidatePresentation, HostCandidateBatch};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LocalCandidateAction {
    Select { candidate_id: u32 },
    Cancel,
}

const VIEWPORT_UPDATED: u32 = TF_CLUIE_CURRENTPAGE | TF_CLUIE_PAGEINDEX | TF_CLUIE_SELECTION;
const UPDATED: u32 = TF_CLUIE_COUNT | TF_CLUIE_DOCUMENTMGR | TF_CLUIE_STRING | VIEWPORT_UPDATED;
const ELEMENT_GUID: GUID = GUID::from_u128(0x0323629e_73a0_4905_8e8f_7c6f85df419a);

struct Registration {
    manager: ITfUIElementMgr,
    /// Held alive until `EndUIElement` returns so the host never sees a dangling element.
    _element: ITfCandidateListUIElementBehavior,
    id: u32,
    /// Decided once by `BeginUIElement`'s `pbShow`; never rewritten by `Show`.
    tip_draws: bool,
    /// Visibility toggled by `ITfUIElement::Show`.
    visible: bool,
}

/// Negotiates `ITfUIElementMgr` visibility and serves UIless candidate rows.
pub(super) struct CandidatePresenter {
    self_weak: Weak<CandidatePresenter>,
    host: RefCell<HostCandidateList>,
    ui_element_mgr: RefCell<Option<ITfUIElementMgr>>,
    document_manager: RefCell<Option<ITfDocumentMgr>>,
    registration: RefCell<Option<Registration>>,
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
            self.owner()?.set_ui_visible(show.as_bool());
            Ok(())
        })
    }

    fn IsShown(&self) -> windows::core::Result<windows::core::BOOL> {
        guard_com("CandidateElement::IsShown", || {
            Ok(self.owner().is_ok_and(|owner| owner.is_shown()).into())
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
            if !owner.host_ui() {
                return Err(E_FAIL.into());
            }
            if indexes.is_null() || count == 0 || count as usize > owner.host.borrow().count() {
                return Err(E_INVALIDARG.into());
            }
            // SAFETY: `indexes` is non-null and `count > 0` was checked above.
            let pages = unsafe { std::slice::from_raw_parts(indexes, count as usize) };

            owner.host.borrow_mut().set_pages(pages)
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
            if !owner.host_ui() {
                return Err(E_FAIL.into());
            }
            if owner.host.borrow().selection() == Some(index as usize) {
                return Ok(());
            }

            owner.host.borrow_mut().select(index as usize)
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
        self.set_waker(None);
        self.clear();
        super::clear_slot(&self.ui_element_mgr);
        self.set_active_context(None);
    }

    pub(super) fn set_active_context(&self, document_manager: Option<ITfDocumentMgr>) {
        super::replace_slot(&self.document_manager, document_manager);
    }

    fn host_ui(&self) -> bool {
        self.registration
            .borrow()
            .as_ref()
            .is_some_and(|reg| !reg.tip_draws)
    }

    fn is_shown(&self) -> bool {
        self.registration
            .borrow()
            .as_ref()
            .is_some_and(|reg| reg.visible && (reg.tip_draws || self.host.borrow().count() > 0))
    }

    pub(super) fn presentation(&self) -> CandidatePresentation {
        match self.registration.borrow().as_ref() {
            None => CandidatePresentation::Hidden,
            Some(reg) if !reg.visible => CandidatePresentation::Hidden,
            Some(reg) if reg.tip_draws => CandidatePresentation::Custom,
            Some(_) => CandidatePresentation::Host,
        }
    }

    pub(super) fn take_presentation_dirty(&self) -> bool {
        self.presentation_dirty.replace(false)
    }

    pub(super) fn ensure_negotiated(&self) {
        if self.registration.borrow().is_some() {
            return;
        }
        let manager = self.ui_element_mgr.borrow().clone();
        if let Some(manager) = manager {
            self.begin_ui(manager);
        }
    }

    pub(super) fn clear(&self) {
        self.epoch.set(self.epoch.get().wrapping_add(1));
        self.host.borrow_mut().clear();
        self.end_ui();
    }

    pub(super) fn apply_host_candidates(&self, batch: HostCandidateBatch) {
        if !self.host_ui() {
            return;
        }
        self.epoch.set(self.epoch.get().wrapping_add(1));
        // A result set can temporarily be empty while the composition is live.
        // Its lifetime ends in clear(), independently of row delivery.
        self.host.borrow_mut().replace(batch);
        self.notify_ui(UPDATED);
    }

    pub(super) fn navigate_host(&self, nav: CandidateNav) -> bool {
        if !self.host_ui() {
            return false;
        }
        self.host.borrow_mut().navigate(nav);
        self.notify_ui(VIEWPORT_UPDATED);
        true
    }

    pub(super) fn host_key_context(&self, composing: bool) -> Option<KeyCandidateViewport> {
        if !self.host_ui() {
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
        self.actions.borrow_mut().clear();
        if let Some(reg) = registration {
            // SAFETY: `reg.id` came from `BeginUIElement` on this apartment, and
            // `reg._element` stays alive until after `EndUIElement` returns.
            let _ = unsafe { reg.manager.EndUIElement(reg.id) };
            drop(reg);
        }
    }

    fn begin_ui(&self, manager: ITfUIElementMgr) {
        if self.registration.borrow().is_some() {
            self.end_ui();
        }
        self.updated_flags.set(UPDATED);
        let lifetime_id = self.lifetime_id.get();
        let element: ITfCandidateListUIElementBehavior = CandidateElement {
            owner: self.self_weak.clone(),
            lifetime_id,
            _lifetime: ObjectLifetime::new(),
        }
        .into();
        // pbShow is in/out: true lets the TIP draw its own popup; false hands
        // candidate rendering to the host (UIless mode).
        let mut show = true.into();
        let mut id = 0;
        // SAFETY: `element` is a live COM object and out pointers are stack-allocated.
        match unsafe { manager.BeginUIElement(&element, &mut show, &mut id) } {
            Ok(()) => {
                if self.lifetime_id.get() != lifetime_id {
                    // SAFETY: `id` was returned by `BeginUIElement`, and `element` stays alive across the call.
                    let _ = unsafe { manager.EndUIElement(id) };
                    drop(element);
                    return;
                }
                super::replace_slot(
                    &self.registration,
                    Some(Registration {
                        manager,
                        _element: element,
                        id,
                        tip_draws: show.as_bool(),
                        visible: true,
                    }),
                );
                self.presentation_dirty.set(true);
                if !show.as_bool() {
                    self.notify_ui(UPDATED);
                }
            }
            Err(error) => {
                if self.lifetime_id.get() == lifetime_id {
                    self.end_ui();
                }
                tsf_error("BeginUIElement", &error);
            }
        }
    }

    fn notify_ui(&self, flags: u32) {
        self.updated_flags.set(flags);
        let registration = self
            .registration
            .borrow()
            .as_ref()
            .map(|reg| (reg.manager.clone(), reg.id));
        if let Some((manager, id)) = registration {
            // SAFETY: `manager` and `id` remain valid until `EndUIElement`.
            let _ = unsafe { manager.UpdateUIElement(id) };
        }
    }

    fn set_ui_visible(&self, visible: bool) {
        // Release the registration borrow before UpdateUIElement can reenter.
        let tip_draws = {
            let mut slot = self.registration.borrow_mut();
            let Some(reg) = slot.as_mut().filter(|reg| reg.visible != visible) else {
                return;
            };
            reg.visible = visible;
            reg.tip_draws
        };
        if !tip_draws {
            self.notify_ui(UPDATED);
        }
        self.presentation_dirty.set(true);
        self.wake();
    }

    fn queue_host_action(&self, action: LocalCandidateAction) {
        self.actions
            .borrow_mut()
            .push_back((self.epoch.get(), action));
        self.wake();
    }

    fn wake(&self) {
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
