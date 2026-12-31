//! Native popup styles, visibility, hit-testing, pointer forwarding, and IME events.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Mutex, MutexGuard};
use tauri::{Emitter, Manager, WebviewWindow};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::UI::Accessibility::NotifyWinEvent;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    EnableWindow, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows::Win32::UI::WindowsAndMessaging::{
    EVENT_OBJECT_IME_CHANGE, EVENT_OBJECT_IME_HIDE, EVENT_OBJECT_IME_SHOW, GW_CHILD, GW_HWNDNEXT,
    GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GWLP_HWNDPARENT, GetCursorPos, GetWindow, GetWindowLongPtrW,
    GetWindowRect, HTCLIENT, HTTRANSPARENT, HWND_TOPMOST, IDC_ARROW, IDC_HAND, IsWindowVisible,
    LoadCursorW, MA_NOACTIVATE, OBJID_WINDOW, SWP_FRAMECHANGED, SWP_HIDEWINDOW, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SetCursor, SetWindowLongPtrW,
    SetWindowPos, WM_CONTEXTMENU, WM_CREATE, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_NCHITTEST, WM_PARENTNOTIFY, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR,
    WM_WINDOWPOSCHANGED, WM_XBUTTONDBLCLK, WM_XBUTTONDOWN, WM_XBUTTONUP, WS_CAPTION,
    WS_CLIPSIBLINGS, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_WINDOWEDGE,
    WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_POPUP, WS_SYSMENU, WS_THICKFRAME,
};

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

#[derive(Clone, Copy)]
struct SurfaceState {
    insets: RECT,
    passthrough: bool,
}

const EMPTY_SURFACE: SurfaceState = SurfaceState {
    insets: RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    },
    passthrough: false,
};

/// Shared between the UI thread (`WM_NCHITTEST`) and the menu outside-click watcher.
static SURFACES: [Mutex<SurfaceState>; 2] = [Mutex::new(EMPTY_SURFACE), Mutex::new(EMPTY_SURFACE)];

fn lock_surface(popup: Popup) -> MutexGuard<'static, SurfaceState> {
    SURFACES[popup as usize]
        .lock()
        .expect("popup surface lock poisoned")
}

pub(super) fn set_surface_insets(popup: Popup, left: i32, top: i32, right: i32, bottom: i32) {
    lock_surface(popup).insets = RECT {
        left: left.max(0),
        top: top.max(0),
        right: right.max(0),
        bottom: bottom.max(0),
    };
}

pub(super) fn set_passthrough(popup: Popup, passthrough: bool) {
    lock_surface(popup).passthrough = passthrough;
}

/// Returns the visible interactive surface of `window`, excluding transparent shadow padding.
fn surface_rect(window: HWND, popup: Popup) -> Option<RECT> {
    // SAFETY: only queries visibility of our own popup window.
    if !unsafe { IsWindowVisible(window).as_bool() } {
        return None;
    }
    let state = *lock_surface(popup);
    if state.passthrough {
        return None;
    }
    let mut bounds = RECT::default();
    // SAFETY: writes screen bounds of our own popup window into a stack `RECT`.
    unsafe { GetWindowRect(window, &mut bounds) }.ok()?;
    let left = bounds.left.saturating_add(state.insets.left);
    let top = bounds.top.saturating_add(state.insets.top);
    let right = bounds.right.saturating_sub(state.insets.right);
    let bottom = bounds.bottom.saturating_sub(state.insets.bottom);
    (right > left && bottom > top).then_some(RECT {
        left,
        top,
        right,
        bottom,
    })
}

/// Returns whether screen-space `point` hits the visible interactive surface of `window`.
pub(super) fn hit_visible_surface(window: HWND, popup: Popup, point: POINT) -> bool {
    surface_rect(window, popup).is_some_and(|rect| {
        point.x >= rect.left && point.x < rect.right && point.y >= rect.top && point.y < rect.bottom
    })
}

/// Binds a same-thread popup (the candidate menu) to its owner popup (the candidate window).
pub(super) fn set_owner(window: HWND, owner: HWND) -> windows::core::Result<()> {
    // SAFETY: both handles belong to this UI thread. A null previous owner is
    // also a valid return value, so verify the resulting owner directly.
    unsafe {
        SetWindowLongPtrW(window, GWLP_HWNDPARENT, owner.0 as isize);
        if GetWindow(window, GW_OWNER)? != owner {
            return Err(windows::Win32::Foundation::E_FAIL.into());
        }
    }
    Ok(())
}

fn normalize_styles(window: HWND) {
    // Tao creates undecorated windows with WS_CAPTION|WS_SYSMENU and
    // WS_EX_APPWINDOW|WS_EX_WINDOWEDGE. Normalize to a true non-activating
    // topmost tool popup so Windows never treats it as an activatable app window.
    // SAFETY: `window` is our own UI-thread popup window.
    unsafe {
        let style = GetWindowLongPtrW(window, GWL_STYLE) as u32;
        let normalized_style = (style
            & !(WS_CAPTION.0
                | WS_SYSMENU.0
                | WS_THICKFRAME.0
                | WS_MINIMIZEBOX.0
                | WS_MAXIMIZEBOX.0))
            | WS_POPUP.0
            | WS_CLIPSIBLINGS.0;
        if normalized_style != style {
            SetWindowLongPtrW(window, GWL_STYLE, normalized_style as isize);
        }
        let ex_style = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
        let normalized_ex = (ex_style & !(WS_EX_APPWINDOW.0 | WS_EX_WINDOWEDGE.0))
            | WS_EX_NOACTIVATE.0
            | WS_EX_TOOLWINDOW.0;
        if normalized_ex != ex_style {
            SetWindowLongPtrW(window, GWL_EXSTYLE, normalized_ex as isize);
        }
        let _ = SetWindowPos(
            window,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

fn disable_children(window: HWND) {
    // WebView2's renderer can activate the popup on button down even after
    // MA_NOACTIVATE. Disabling direct child containers keeps rendering live
    // while routing mouse hit-testing and input through the popup's own WndProc.
    // SAFETY: enumerates and disables direct children of our own popup window.
    unsafe {
        let mut child = GetWindow(window, GW_CHILD).ok();
        while let Some(current) = child {
            let _ = EnableWindow(current, false);
            child = GetWindow(current, GW_HWNDNEXT).ok();
        }
    }
}

/// Shows a popup without activating it and reasserts topmost Z-order.
///
/// Keep both transitions native, like popup geometry: Tao's `show()` can
/// activate a window even when created with `WS_EX_NOACTIVATE`.
pub(super) fn show(window: HWND) -> windows::core::Result<()> {
    disable_children(window);
    // SAFETY: `window` is this UI thread's own popup; flags preserve geometry and focus.
    unsafe {
        SetWindowPos(
            window,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_SHOWWINDOW | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
        )
    }
}

/// Hides a popup without activating it.
pub(super) fn hide(window: HWND) -> windows::core::Result<()> {
    // SAFETY: `window` is this UI thread's own popup.
    if !unsafe { IsWindowVisible(window).as_bool() } {
        return Ok(());
    }
    // SAFETY: hides the popup without changing Z-order, size, position, or focus.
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
    window: Cell<isize>,
    hand_cursor: Cell<bool>,
}

impl PopupSlot {
    const fn new() -> Self {
        Self {
            pointer: RefCell::new(None),
            tracking: Cell::new(false),
            bounds: Cell::new(None),
            window: Cell::new(0),
            hand_cursor: Cell::new(false),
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
    normalize_styles(window);
    disable_children(window);
    // SAFETY: installs the subclass on our own UI-thread popup window.
    unsafe {
        SetWindowSubclass(window, Some(window_proc), 1, popup as usize).ok()?;
    }
    with_slot(popup, |slot| {
        slot.pointer.replace(Some(send));
        slot.tracking.set(false);
        slot.bounds.set(None);
        slot.window.set(window.0 as isize);
        slot.hand_cursor.set(false);
    });
    Ok(())
}

fn apply_cursor(hand: bool) {
    let id = if hand { IDC_HAND } else { IDC_ARROW };
    // SAFETY: standard system cursor identifiers require no module handle.
    unsafe {
        if let Ok(cursor) = LoadCursorW(None, id) {
            SetCursor(Some(cursor));
        }
    }
}

/// Updates the native cursor shape for a popup when hovered clickability changes.
pub(super) fn set_hand_cursor(popup: Popup, hand: bool) {
    let (raw, next) = with_slot(popup, |slot| {
        let next = hand && slot.tracking.get();
        slot.hand_cursor.set(next);
        (slot.window.get(), next)
    });
    if raw == 0 {
        return;
    }
    let window = HWND(raw as *mut _);
    let mut cursor = POINT::default();
    // SAFETY: writes screen coordinates into a stack `POINT` for our own popup HWND.
    if unsafe { GetCursorPos(&mut cursor) }.is_ok() && hit_visible_surface(window, popup, cursor) {
        apply_cursor(next);
    }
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
    let current = if msg == WM_DESTROY {
        with_slot(popup, |slot| {
            slot.pointer.take();
            slot.tracking.set(false);
            slot.window.set(0);
            slot.hand_cursor.set(false);
        });
        *lock_surface(popup) = EMPTY_SURFACE;
        // SAFETY: comctl32 supplies the live subclass HWND and id during teardown.
        let _ = unsafe { RemoveWindowSubclass(window, Some(window_proc), id) };
        None
    } else {
        // SAFETY: comctl32 supplies the live subclass HWND for this UI-thread popup.
        let visible = unsafe { IsWindowVisible(window).as_bool() };
        if visible {
            let mut bounds = RECT::default();
            // SAFETY: writes screen bounds of our live popup window into a stack `RECT`.
            if unsafe { GetWindowRect(window, &mut bounds) }.is_err() {
                return;
            }
            Some(bounds)
        } else {
            None
        }
    };
    // Update cached bounds before notifying a potentially reentrant WinEvent hook.
    let previous = with_slot(popup, |slot| slot.bounds.replace(current));
    let Some(event) = transition(previous, current) else {
        return;
    };
    if event == EVENT_OBJECT_IME_HIDE {
        with_slot(popup, |slot| {
            slot.tracking.set(false);
            slot.hand_cursor.set(false);
        });
        set_passthrough(popup, false);
        pointer(popup, "leave", LPARAM(0));
    } else if event == EVENT_OBJECT_IME_CHANGE && with_slot(popup, |slot| slot.tracking.get()) {
        let mut cursor = POINT::default();
        // SAFETY: writes screen coordinates into a valid stack `POINT`.
        if unsafe { GetCursorPos(&mut cursor) }.is_ok()
            && !hit_visible_surface(window, popup, cursor)
        {
            with_slot(popup, |slot| {
                slot.tracking.set(false);
                slot.hand_cursor.set(false);
            });
            pointer(popup, "leave", LPARAM(0));
        }
    }
    // Only the primary candidate window emits system IME window events.
    if popup == Popup::Candidate {
        // SAFETY: `window` is our live candidate popup HWND on this UI thread.
        unsafe { NotifyWinEvent(event, window, OBJID_WINDOW.0, 0) };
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
        WM_NCHITTEST => {
            let point = POINT {
                x: (lp.0 as i16) as i32,
                y: ((lp.0 >> 16) as i16) as i32,
            };
            let hit = if hit_visible_surface(window, popup, point) {
                HTCLIENT as isize
            } else {
                HTTRANSPARENT as isize
            };
            return LRESULT(hit);
        }
        WM_PARENTNOTIFY if (wp.0 as u32 & 0xffff) == WM_CREATE => {
            let child = HWND(lp.0 as *mut _);
            if !child.0.is_null() {
                // SAFETY: `lParam` for WM_PARENTNOTIFY(WM_CREATE) is the new child HWND.
                let _ = unsafe { EnableWindow(child, false) };
            }
        }
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_MOUSEMOVE => {
            track_mouse_leave(window, popup);
            pointer(popup, "move", lp);
        }
        WM_MOUSELEAVE => {
            with_slot(popup, |slot| {
                slot.tracking.set(false);
                slot.hand_cursor.set(false);
            });
            pointer(popup, "leave", lp);
        }
        WM_SETCURSOR => {
            if (lp.0 as u32 & 0xffff) == HTCLIENT {
                let hand = with_slot(popup, |slot| slot.hand_cursor.get());
                apply_cursor(hand);
                return LRESULT(1);
            }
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
