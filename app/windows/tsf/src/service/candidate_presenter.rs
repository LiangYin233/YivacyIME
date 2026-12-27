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
use std::sync::atomic::{AtomicU32, Ordering};
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_POINTER, HANDLE, HWND, S_FALSE};
use windows::Win32::UI::TextServices::{
    ITfCandidateListUIElement_Impl, ITfCandidateListUIElementBehavior,
    ITfCandidateListUIElementBehavior_Impl, ITfDocumentMgr, ITfThreadMgr, ITfUIElement_Impl,
    ITfUIElementMgr, TF_CLUIE_COUNT, TF_CLUIE_CURRENTPAGE, TF_CLUIE_DOCUMENTMGR,
    TF_CLUIE_PAGEINDEX, TF_CLUIE_SELECTION, TF_CLUIE_STRING,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowExW, GetPropW, IsWindowVisible, RemovePropW, SetPropW,
};
use windows::core::{BSTR, GUID, Interface, implement, w};
use yivacy_ipc::engine::KeyCandidateViewport;
use yivacy_ipc::{CandidateNav, CandidatePresentation, CandidateTarget, HostCandidateBatch};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum LocalCandidateAction {
    Select { candidate_id: u32 },
    Cancel,
}

const VIEWPORT_UPDATED: u32 = TF_CLUIE_CURRENTPAGE | TF_CLUIE_PAGEINDEX | TF_CLUIE_SELECTION;
const UPDATED: u32 = TF_CLUIE_COUNT | TF_CLUIE_DOCUMENTMGR | TF_CLUIE_STRING | VIEWPORT_UPDATED;
const ELEMENT_GUID: GUID = GUID::from_u128(0x0323629e_73a0_4905_8e8f_7c6f85df419a);

static NEXT_ELEMENT: AtomicU32 = AtomicU32::new(1);

#[derive(Clone, Copy)]
struct PopupIdentity {
    source: HWND,
    element: u32,
}

impl PopupIdentity {
    fn grant(self, owner: u32) -> bool {
        // SAFETY: only the owning TSF thread writes to its own message window.
        unsafe {
            SetPropW(
                self.source,
                w!("YivacyIME.Owner"),
                Some(HANDLE(owner as usize as *mut _)),
            )
            .is_ok()
                && SetPropW(
                    self.source,
                    w!("YivacyIME.Grant"),
                    Some(HANDLE(self.element as usize as *mut _)),
                )
                .is_ok()
        }
    }

    fn revoke(self) {
        // SAFETY: never remove a newer registration's permission.
        unsafe {
            if GetPropW(self.source, w!("YivacyIME.Grant")).0 as u32 == self.element {
                let _ = RemovePropW(self.source, w!("YivacyIME.Grant"));
                let _ = RemovePropW(self.source, w!("YivacyIME.Owner"));
            }
        }
    }

    fn is_shown(self) -> bool {
        // Match the actual popup independently of the next requested owner.
        // SAFETY: these queries only inspect borrowed native handles.
        unsafe {
            let mut after = None;
            while let Ok(window) = FindWindowExW(None, after, w!("YivacyCandidateWindow"), None) {
                if GetPropW(window, w!("YivacyIME.Source")).0 as u32 == self.source.0 as u32
                    && GetPropW(window, w!("YivacyIME.Element")).0 as u32 == self.element
                    && IsWindowVisible(window).as_bool()
                {
                    return true;
                }
                after = Some(window);
            }
        }
        false
    }
}

struct Registration {
    manager: ITfUIElementMgr,
    id: u32,
    popup: Option<PopupIdentity>,
    custom_ui: bool,
}

/// Negotiates `ITfUIElementMgr` visibility and serves UIless candidate rows.
pub(super) struct CandidatePresenter {
    self_weak: Weak<CandidatePresenter>,
    host: RefCell<HostCandidateList>,
    ui_element_mgr: RefCell<Option<ITfUIElementMgr>>,
    document_manager: RefCell<Option<ITfDocumentMgr>>,
    registration: RefCell<Option<Registration>>,
    closing: RefCell<Vec<Registration>>,
    updated_flags: Cell<u32>,
    epoch: Cell<u64>,
    lifetime_id: Cell<u64>,
    actions: RefCell<VecDeque<(u64, LocalCandidateAction)>>,
    waker: Cell<Option<ThreadWaker>>,
    presentation_dirty: Cell<bool>,
}

#[implement(ITfCandidateListUIElementBehavior)]
struct CandidateElement {
    popup: Option<PopupIdentity>,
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
            Ok(self.popup.is_some_and(PopupIdentity::is_shown).into())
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
            closing: RefCell::new(Vec::new()),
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
        if waker.is_none()
            && let Some(reg) = self.registration.borrow_mut().as_mut()
            && let Some(popup) = reg.popup.take()
        {
            popup.revoke();
        }
        self.waker.set(waker);
    }

    pub(super) fn deactivate(&self) {
        self.set_waker(None);
        self.clear();
        self.finish_hidden();
        super::clear_slot(&self.ui_element_mgr);
        self.set_active_context(None);
    }

    pub(super) fn set_active_context(&self, document_manager: Option<ITfDocumentMgr>) {
        let old = self.document_manager.replace(document_manager);
        drop(old);
    }

    fn host_ui(&self) -> bool {
        self.registration
            .borrow()
            .as_ref()
            .is_some_and(|reg| !reg.custom_ui)
    }

    pub(super) fn presentation(
        &self,
        owner: impl FnOnce() -> Option<u32>,
    ) -> CandidatePresentation {
        let lifetime = self.lifetime_id.get();
        match self.registration.borrow().as_ref() {
            None => return CandidatePresentation::Hidden,
            Some(reg) if !reg.custom_ui => return CandidatePresentation::Host,
            Some(_) => {}
        }
        // GetWnd can reenter TSF. Do not hold a registration borrow across it.
        let owner = owner();
        let mut slot = self.registration.borrow_mut();
        let Some(reg) = slot.as_mut().filter(|_| self.lifetime_id.get() == lifetime) else {
            return CandidatePresentation::Hidden;
        };
        if !reg.custom_ui {
            return CandidatePresentation::Host;
        }
        // A pair of Show calls may coalesce before the next wake. Keep the
        // host's list until we actually switch away from host rendering.
        self.host.borrow_mut().clear();
        let Some(popup) = reg.popup else {
            return CandidatePresentation::Hidden;
        };
        let Some(owner) = owner.filter(|&owner| popup.grant(owner)) else {
            popup.revoke();
            return CandidatePresentation::Hidden;
        };
        CandidatePresentation::Custom(CandidateTarget {
            owner,
            element: popup.element,
            source: popup.source.0 as u32,
        })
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
            if let Some(popup) = reg.popup {
                popup.revoke();
            }
            self.closing.borrow_mut().push(reg);
            self.finish_hidden();
        }
    }

    pub(super) fn finish_hidden(&self) {
        // Never block the input thread on the separate UI process. Keep the
        // COM registration live through native hide, up to apartment teardown.
        let pending = self.closing.take();
        for reg in pending {
            if reg.popup.is_some_and(PopupIdentity::is_shown)
                && self.waker.get().is_some_and(ThreadWaker::wake_after_frame)
            {
                self.closing.borrow_mut().push(reg);
                continue;
            }
            // SAFETY: the matching successful Begin belongs to this apartment.
            let _ = unsafe { reg.manager.EndUIElement(reg.id) };
        }
    }

    fn begin_ui(&self, manager: ITfUIElementMgr) {
        self.updated_flags.set(UPDATED);
        let lifetime_id = self.lifetime_id.get();
        let popup = self.waker.get().map(|waker| PopupIdentity {
            source: waker.hwnd(),
            element: NEXT_ELEMENT.fetch_add(1, Ordering::Relaxed),
        });
        let element: ITfCandidateListUIElementBehavior = CandidateElement {
            popup,
            owner: self.self_weak.clone(),
            lifetime_id,
            _lifetime: ObjectLifetime::new(),
        }
        .into();
        // pbShow is in/out. Request the normal UI, but publish no permission
        // unless Begin succeeds and leaves the request enabled.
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
                super::replace_slot(
                    &self.registration,
                    Some(Registration {
                        manager,
                        id,
                        custom_ui: show.as_bool(),
                        popup,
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

    pub(super) fn show_host_ui(&self, show: bool) {
        let changed = self
            .registration
            .borrow_mut()
            .as_mut()
            .is_some_and(|reg| std::mem::replace(&mut reg.custom_ui, show) != show);
        if !changed {
            return;
        }
        if show {
            self.epoch.set(self.epoch.get().wrapping_add(1));
        } else {
            if let Some(popup) = self
                .registration
                .borrow()
                .as_ref()
                .and_then(|reg| reg.popup)
            {
                popup.revoke();
            }
            self.notify_ui(UPDATED);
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
