//! Native ownership and light-dismiss events for the candidate and its menu.
use crate::error::UiError;
use std::cell::Cell;
use tauri::WebviewWindow;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Accessibility::NotifyWinEvent;
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_IME_CHANGE, EVENT_OBJECT_IME_HIDE, EVENT_OBJECT_IME_SHOW, GW_OWNER,
    GWLP_HWNDPARENT, GetForegroundWindow, GetPropW, GetWindow, GetWindowRect, IsWindowVisible,
    OBJID_WINDOW, RemovePropW, SetPropW, SetWindowLongPtrW, WM_DESTROY, WM_WINDOWPOSCHANGED,
};
use windows::core::{PCWSTR, w};
use yivacy_ipc::CandidateTarget;

const ELEMENT: PCWSTR = w!("YivacyIME.Element");
const SOURCE: PCWSTR = w!("YivacyIME.Source");

pub(super) fn permitted(target: CandidateTarget) -> bool {
    let source = HWND(target.source as usize as *mut _);
    // SAFETY: a destroyed message window or a revoked property yields zero.
    unsafe {
        target.element != 0
            && target.owner != 0
            && GetPropW(source, w!("YivacyIME.Grant")).0 as u32 == target.element
            && GetPropW(source, w!("YivacyIME.Owner")).0 as u32 == target.owner
    }
}

pub(super) fn matches_target(window: HWND, target: CandidateTarget) -> bool {
    // SAFETY: only reads the popup's owner and opaque registration tag.
    unsafe {
        GetWindow(window, GW_OWNER).is_ok_and(|owner| owner.0 as u32 == target.owner)
            && GetPropW(window, SOURCE).0 as u32 == target.source
            && GetPropW(window, ELEMENT).0 as u32 == target.element
    }
}

pub(super) fn bind(window: &WebviewWindow, target: CandidateTarget) -> Result<(), UiError> {
    let hwnd = window
        .hwnd()
        .map_err(|_| UiError::new("candidate_window_missing"))?;
    // Use the native handle only if the original host still has the foreground
    // when the asynchronous layout report arrives.
    // SAFETY: GetForegroundWindow returns a borrowed top-level window.
    let owner = unsafe { GetForegroundWindow() };
    if owner.0.is_null() || owner.0 as u32 != target.owner || owner == hwnd || !permitted(target) {
        return Err(UiError::new("candidate_owner_changed"));
    }
    if !matches_target(hwnd, target) {
        attach(hwnd, owner, target)?;
        // Changing the owner can dispatch window messages. Recheck the
        // apartment's permission before handing the popup back to Tauri.
        // SAFETY: the foreground HWND is borrowed only for comparison.
        if !permitted(target) || unsafe { GetForegroundWindow() } != owner {
            return Err(UiError::new("candidate_owner_changed"));
        }
    }
    Ok(())
}

pub(super) fn set_owner(window: HWND, owner: HWND) -> windows::core::Result<()> {
    // SAFETY: only change our own top-level popup. A null previous owner is
    // a successful result too, so check the resulting relationship directly.
    unsafe {
        SetWindowLongPtrW(window, GWLP_HWNDPARENT, owner.0 as isize);
        if GetWindow(window, GW_OWNER)? != owner {
            return Err(windows::Win32::Foundation::E_FAIL.into());
        }
    }
    Ok(())
}

fn attach(window: HWND, owner: HWND, target: CandidateTarget) -> Result<(), UiError> {
    // SAFETY: store opaque integer tags on our own popup.
    unsafe {
        if set_owner(window, owner).is_err()
            || SetPropW(
                window,
                SOURCE,
                Some(HANDLE(target.source as usize as *mut _)),
            )
            .is_err()
            || SetPropW(
                window,
                ELEMENT,
                Some(HANDLE(target.element as usize as *mut _)),
            )
            .is_err()
        {
            let _ = RemovePropW(window, SOURCE);
            let _ = RemovePropW(window, ELEMENT);
            SetWindowLongPtrW(window, GWLP_HWNDPARENT, 0);
            return Err(UiError::new("candidate_owner_failed"));
        }
    }
    Ok(())
}

pub(super) fn release_when_hidden(window: HWND) {
    // SAFETY: release our own popup's cross-thread owner only after it disappears.
    unsafe {
        if !IsWindowVisible(window).as_bool() && RemovePropW(window, ELEMENT).is_ok() {
            let _ = RemovePropW(window, SOURCE);
            SetWindowLongPtrW(window, GWLP_HWNDPARENT, 0);
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Popup {
    Candidate,
    Menu,
}

pub(super) fn observe(window: HWND, popup: Popup) -> windows::core::Result<()> {
    // SAFETY: called on the popup's UI thread. The subclass has no borrowed data.
    unsafe { SetWindowSubclass(window, Some(window_proc), 1, popup as usize).ok() }
}

fn transition(previous: Option<RECT>, current: Option<RECT>) -> Option<u32> {
    match (previous, current) {
        (None, Some(_)) => Some(EVENT_OBJECT_IME_SHOW),
        (Some(_), None) => Some(EVENT_OBJECT_IME_HIDE),
        (Some(before), Some(after)) if before != after => Some(EVENT_OBJECT_IME_CHANGE),
        _ => None,
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    popup: usize,
) -> LRESULT {
    // Each UI thread owns one candidate and one menu. Update before notifying a reentrant hook.
    thread_local! {
        static BOUNDS: [Cell<Option<RECT>>; 2] = const { [Cell::new(None), Cell::new(None)] };
    }
    // SAFETY: comctl32 supplies the live subclass HWND and original arguments.
    unsafe {
        if msg == WM_WINDOWPOSCHANGED || msg == WM_DESTROY {
            let current = if msg == WM_DESTROY {
                let _ = RemoveWindowSubclass(window, Some(window_proc), id);
                let _ = RemovePropW(window, ELEMENT);
                let _ = RemovePropW(window, SOURCE);
                None
            } else if IsWindowVisible(window).as_bool() {
                let mut bounds = RECT::default();
                if GetWindowRect(window, &mut bounds).is_err() {
                    return DefSubclassProc(window, msg, wp, lp);
                }
                Some(bounds)
            } else {
                None
            };
            let previous = BOUNDS.with(|bounds| bounds[popup].replace(current));
            if let Some(event) = transition(previous, current) {
                if event == EVENT_OBJECT_IME_HIDE
                    && msg != WM_DESTROY
                    && popup == Popup::Candidate as usize
                {
                    release_when_hidden(window);
                }
                NotifyWinEvent(event, window, OBJID_WINDOW.0, 0);
            }
        }
        DefSubclassProc(window, msg, wp, lp)
    }
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(candidate_native);
}
