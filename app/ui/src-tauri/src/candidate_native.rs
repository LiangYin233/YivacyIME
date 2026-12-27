//! Native popup ownership, visibility, pointer forwarding, and light-dismiss events.
use crate::error::UiError;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use tauri::{Emitter, Manager, WebviewWindow};
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::UI::Accessibility::NotifyWinEvent;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_IME_CHANGE, EVENT_OBJECT_IME_HIDE, EVENT_OBJECT_IME_SHOW, GW_CHILD, GW_HWNDNEXT,
    GW_OWNER, GWL_EXSTYLE, GWLP_HWNDPARENT, GetForegroundWindow, GetPropW, GetWindow,
    GetWindowLongPtrW, GetWindowRect, HWND_NOTOPMOST, HWND_TOP, HWND_TOPMOST, IsWindowVisible,
    MA_NOACTIVATE, OBJID_WINDOW, RemovePropW, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOOWNERZORDER, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetPropW, SetWindowLongPtrW,
    SetWindowPos, WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_WINDOWPOSCHANGED, WM_XBUTTONDBLCLK,
    WM_XBUTTONDOWN, WM_XBUTTONUP, WS_EX_TOPMOST,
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

/// Shows a popup without activating it and orders it above its owner.
///
/// Keep both transitions native, like popup geometry: Tao's `show()` can
/// activate an owned window even if it was created unfocused with `WS_EX_NOACTIVATE`.
pub(super) fn show(window: HWND) -> windows::core::Result<()> {
    // SAFETY: this is the UI thread's popup.
    if unsafe { IsWindowVisible(window).as_bool() } {
        return Ok(());
    }
    // Mirror the owner's topmost band so the popup renders above topmost hosts
    // while demoting it back to the normal band for non-topmost owners.
    // SAFETY: only inspects the owner's extended style for our own popup.
    let after = match unsafe { GetWindow(window, GW_OWNER) } {
        Ok(owner) if is_topmost(owner) => HWND_TOPMOST,
        Ok(_) => {
            clear_topmost(window);
            HWND_TOP
        }
        Err(_) => HWND_TOP,
    };
    // A reused popup can still be behind its new owner. On show, let Windows
    // order the whole owned group without activation or permanent topmost status.
    // SAFETY: the flags preserve the popup's existing geometry and owner.
    unsafe {
        SetWindowPos(
            window,
            Some(after),
            0,
            0,
            0,
            0,
            SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        )
    }
}

/// Hides a popup without activating it and releases stale candidate bindings.
pub(super) fn hide(window: HWND) -> windows::core::Result<()> {
    // SAFETY: this is the UI thread's popup.
    if !unsafe { IsWindowVisible(window).as_bool() } {
        // Binding may have been revoked before the first show.
        release_when_hidden(window);
        return Ok(());
    }
    // SAFETY: the flags preserve the popup's existing geometry and owner.
    unsafe {
        SetWindowPos(
            window,
            None,
            0,
            0,
            0,
            0,
            SWP_HIDEWINDOW | SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        )
    }
}

fn is_topmost(window: HWND) -> bool {
    // SAFETY: reading a window's extended style has no side effects.
    unsafe { GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 }
}

fn clear_topmost(window: HWND) {
    if !is_topmost(window) {
        return;
    }
    // SAFETY: only demotes our own popup without touching its owner or activation.
    let _ = unsafe {
        SetWindowPos(
            window,
            Some(HWND_NOTOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_NOOWNERZORDER,
        )
    };
}

fn release_when_hidden(window: HWND) {
    // SAFETY: release our own popup's cross-thread owner only after it disappears.
    unsafe {
        if !IsWindowVisible(window).as_bool() && RemovePropW(window, ELEMENT).is_ok() {
            let _ = RemovePropW(window, SOURCE);
            SetWindowLongPtrW(window, GWLP_HWNDPARENT, 0);
            clear_topmost(window);
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Popup {
    Candidate = 0,
    Menu = 1,
}

impl Popup {
    fn from_index(index: usize) -> Option<Self> {
        match index {
            0 => Some(Self::Candidate),
            1 => Some(Self::Menu),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
struct PopupPointer {
    kind: &'static str,
    x: i16,
    y: i16,
}

type PointerSink = Rc<dyn Fn(PopupPointer)>;

struct PopupSlot {
    pointer: RefCell<Option<PointerSink>>,
    tracking: Cell<bool>,
    bounds: Cell<Option<RECT>>,
}

impl PopupSlot {
    const fn new() -> Self {
        Self {
            pointer: RefCell::new(None),
            tracking: Cell::new(false),
            bounds: Cell::new(None),
        }
    }
}

// Each UI thread owns one candidate popup and one menu popup.
thread_local! {
    static SLOTS: [PopupSlot; 2] = const { [PopupSlot::new(), PopupSlot::new()] };
}

fn with_slot<R>(popup: Popup, f: impl FnOnce(&PopupSlot) -> R) -> R {
    SLOTS.with(|slots| f(&slots[popup as usize]))
}

pub(super) fn install(window: &WebviewWindow, popup: Popup) -> tauri::Result<()> {
    let event = match popup {
        Popup::Candidate => "candidate-pointer",
        Popup::Menu => "candidate-menu-pointer",
    };
    let label = window.label().to_owned();
    let app = window.app_handle().clone();
    observe(
        window.hwnd()?,
        popup,
        Rc::new(move |pointer| {
            let _ = app.emit_to(&label, event, pointer);
        }),
    )
    .map_err(|error| tauri::Error::Io(error.into()))
}

fn observe(window: HWND, popup: Popup, send: PointerSink) -> windows::core::Result<()> {
    // WebView2's renderer can activate the popup on button down even after
    // MA_NOACTIVATE. Leave the popup enabled and hit-test its client area
    // locally. The disabled children continue to render the candidate page.
    // SAFETY: each popup hosts its WebView container child on this UI thread.
    unsafe {
        let first_child = GetWindow(window, GW_CHILD)?;
        SetWindowSubclass(window, Some(window_proc), 1, popup as usize).ok()?;
        with_slot(popup, |slot| {
            slot.pointer.replace(Some(send));
            slot.tracking.set(false);
        });
        let mut child = Some(first_child);
        while let Some(current) = child {
            let _ = EnableWindow(current, false);
            child = GetWindow(current, GW_HWNDNEXT).ok();
        }
    }
    Ok(())
}

fn track_mouse_leave(window: HWND, popup: Popup) {
    if with_slot(popup, |slot| slot.tracking.get()) {
        return;
    }
    let mut request = TRACKMOUSEEVENT {
        cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
        dwFlags: TME_LEAVE,
        hwndTrack: window,
        dwHoverTime: 0,
    };
    // SAFETY: `window` is a live popup HWND owned by this UI thread.
    if unsafe { TrackMouseEvent(&mut request) }.is_ok() {
        with_slot(popup, |slot| slot.tracking.set(true));
    }
}

fn pointer(popup: Popup, kind: &'static str, lp: LPARAM) {
    let send = with_slot(popup, |slot| slot.pointer.borrow().clone());
    if let Some(send) = send {
        send(PopupPointer {
            kind,
            x: lp.0 as i16,
            y: (lp.0 >> 16) as i16,
        });
    }
}

fn transition(previous: Option<RECT>, current: Option<RECT>) -> Option<u32> {
    match (previous, current) {
        (None, Some(_)) => Some(EVENT_OBJECT_IME_SHOW),
        (Some(_), None) => Some(EVENT_OBJECT_IME_HIDE),
        (Some(before), Some(after)) if before != after => Some(EVENT_OBJECT_IME_CHANGE),
        _ => None,
    }
}

fn sync_visibility(window: HWND, msg: u32, id: usize, popup: Popup) {
    // SAFETY: comctl32 supplies the live subclass HWND for this UI-thread popup.
    unsafe {
        let current = if msg == WM_DESTROY {
            with_slot(popup, |slot| {
                slot.pointer.take();
                slot.tracking.set(false);
            });
            let _ = RemoveWindowSubclass(window, Some(window_proc), id);
            let _ = RemovePropW(window, ELEMENT);
            let _ = RemovePropW(window, SOURCE);
            None
        } else if IsWindowVisible(window).as_bool() {
            let mut bounds = RECT::default();
            if GetWindowRect(window, &mut bounds).is_err() {
                return;
            }
            Some(bounds)
        } else {
            None
        };
        // Update cached bounds before notifying a potentially reentrant hook.
        let previous = with_slot(popup, |slot| slot.bounds.replace(current));
        let Some(event) = transition(previous, current) else {
            return;
        };
        if event == EVENT_OBJECT_IME_HIDE {
            with_slot(popup, |slot| slot.tracking.set(false));
            if msg != WM_DESTROY {
                match popup {
                    Popup::Candidate => release_when_hidden(window),
                    Popup::Menu => clear_topmost(window),
                }
            }
            pointer(popup, "leave", LPARAM(0));
        }
        NotifyWinEvent(event, window, OBJID_WINDOW.0, 0);
    }
}

fn handle_window_message(
    window: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    popup: Popup,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            track_mouse_leave(window, popup);
            pointer(popup, "move", lp);
        }
        WM_MOUSELEAVE => {
            with_slot(popup, |slot| slot.tracking.set(false));
            pointer(popup, "leave", lp);
        }
        // Never let Tao capture or focus on any mouse button press.
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_LBUTTONUP => {
            if msg != WM_LBUTTONUP {
                track_mouse_leave(window, popup);
            }
            pointer(popup, if msg == WM_LBUTTONUP { "up" } else { "down" }, lp);
            return LRESULT(0);
        }
        WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_RBUTTONUP | WM_MBUTTONDOWN | WM_MBUTTONDBLCLK
        | WM_MBUTTONUP | WM_XBUTTONDOWN | WM_XBUTTONDBLCLK | WM_XBUTTONUP | WM_CONTEXTMENU => {
            return LRESULT(0);
        }
        WM_WINDOWPOSCHANGED | WM_DESTROY => sync_visibility(window, msg, id, popup),
        _ => {}
    }
    // SAFETY: comctl32 supplies the live subclass HWND and original arguments.
    unsafe { DefSubclassProc(window, msg, wp, lp) }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    id: usize,
    popup: usize,
) -> LRESULT {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(popup) = Popup::from_index(popup) else {
            // SAFETY: comctl32 supplies the live subclass HWND and original arguments.
            return unsafe { DefSubclassProc(window, msg, wp, lp) };
        };
        handle_window_message(window, msg, wp, lp, id, popup)
    }));
    match result {
        Ok(value) => value,
        Err(_) => {
            log::error!("panic in candidate popup subclass handler msg={msg:#x}");
            // SAFETY: default fallback return after catching an unwind.
            unsafe { DefSubclassProc(window, msg, wp, lp) }
        }
    }
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(candidate_native);
}
