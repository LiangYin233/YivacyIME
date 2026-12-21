use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::time::Duration;
use tauri::WebviewWindow;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetWindowRect, HHOOK, MSLLHOOKSTRUCT, PostMessageW, SetWindowsHookExW,
    UnhookWindowsHookEx, WH_MOUSE_LL, WM_CLOSE, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEMOVE,
    WM_RBUTTONDOWN, WM_XBUTTONDOWN,
};

/// How long the pointer may rest outside both popups before the menu closes.
const OUTSIDE_GRACE: Duration = Duration::from_millis(500);

/// Raw menu window handle while the menu is open.
static MENU_HWND: AtomicIsize = AtomicIsize::new(0);
/// Raw candidate window handle while the menu is open.
static CANDIDATE_HWND: AtomicIsize = AtomicIsize::new(0);
/// Raw hook handle while the hook is installed.
static HOOK: AtomicIsize = AtomicIsize::new(0);
/// Whether the pointer was last seen over one of the two popups.
static INSIDE: AtomicBool = AtomicBool::new(true);
/// Bumped on every pointer transition, which cancels a pending close.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Watches for the click or the pointer rest that dismisses the menu.
///
/// The hook belongs to the thread that installs it, which is the main
/// thread for every caller.
pub(super) fn watch(menu: &WebviewWindow, candidate: &WebviewWindow) {
    let (Ok(menu_hwnd), Ok(candidate_hwnd)) = (menu.hwnd(), candidate.hwnd()) else {
        return;
    };
    MENU_HWND.store(menu_hwnd.0 as isize, Ordering::Relaxed);
    CANDIDATE_HWND.store(candidate_hwnd.0 as isize, Ordering::Relaxed);
    // The menu opens while the pointer rests on a candidate.
    INSIDE.store(true, Ordering::Relaxed);
    GENERATION.fetch_add(1, Ordering::Relaxed);
    if HOOK.load(Ordering::Relaxed) != 0 {
        return;
    }
    // SAFETY: `hook_proc` matches `HOOKPROC` and the calling thread runs the
    // Tauri message loop that dispatches low-level mouse events.
    if let Ok(hook) = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(hook_proc), None, 0) } {
        HOOK.store(hook.0 as isize, Ordering::Relaxed);
    }
}

pub(super) fn unwatch() {
    MENU_HWND.store(0, Ordering::Relaxed);
    CANDIDATE_HWND.store(0, Ordering::Relaxed);
    GENERATION.fetch_add(1, Ordering::Relaxed);
    let raw = HOOK.swap(0, Ordering::Relaxed);
    if raw != 0 {
        // SAFETY: the handle was returned by `SetWindowsHookExW` on this thread.
        let _ = unsafe { UnhookWindowsHookEx(HHOOK(raw as *mut std::ffi::c_void)) };
    }
}

fn is_button_down(message: u32) -> bool {
    matches!(
        message,
        WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN
    )
}

fn contains(rect: RECT, point: POINT) -> bool {
    point.x >= rect.left && point.x < rect.right && point.y >= rect.top && point.y < rect.bottom
}

fn over_window(raw: isize, point: POINT) -> bool {
    if raw == 0 {
        return false;
    }
    let mut rect = RECT::default();
    // SAFETY: `raw` is a live window handle stored while the menu is open.
    let measured = unsafe { GetWindowRect(HWND(raw as *mut std::ffi::c_void), &mut rect).is_ok() };
    measured && contains(rect, point)
}

fn over_popups(point: POINT) -> bool {
    over_window(MENU_HWND.load(Ordering::Relaxed), point)
        || over_window(CANDIDATE_HWND.load(Ordering::Relaxed), point)
}

fn close_menu() {
    let raw = MENU_HWND.load(Ordering::Relaxed);
    if raw == 0 {
        return;
    }
    // SAFETY: posting `WM_CLOSE` to a live window handle; the menu window
    // turns it into its own hide.
    let _ = unsafe {
        PostMessageW(
            Some(HWND(raw as *mut std::ffi::c_void)),
            WM_CLOSE,
            WPARAM(0),
            LPARAM(0),
        )
    };
}

/// Closes the menu once the pointer has stayed outside both popups.
fn track_pointer(point: POINT) {
    let inside = over_popups(point);
    if inside == INSIDE.swap(inside, Ordering::Relaxed) {
        return;
    }
    let generation = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    if inside {
        return;
    }
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(OUTSIDE_GRACE).await;
        if GENERATION.load(Ordering::Relaxed) == generation {
            close_menu();
        }
    });
}

unsafe extern "system" fn hook_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code >= 0 && MENU_HWND.load(Ordering::Relaxed) != 0 {
        let message = wparam.0 as u32;
        // SAFETY: `lparam` points at the `MSLLHOOKSTRUCT` the system passes
        // for `WH_MOUSE_LL`.
        let point = unsafe { (*(lparam.0 as *const MSLLHOOKSTRUCT)).pt };
        if is_button_down(message) {
            if !over_popups(point) {
                close_menu();
            }
        } else if message == WM_MOUSEMOVE {
            track_pointer(point);
        }
    }
    // SAFETY: forwarding the event to the rest of the hook chain.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}
