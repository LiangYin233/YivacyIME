//! Standalone menu for candidate actions.
//!
//! The candidate window is exactly as large as its measured page, so the menu
//! lives in its own non-focusable window placed beside it. It never takes
//! focus: an outside click is observed with a low-level mouse hook instead of
//! a focus change, and the click still reaches the host application.
//!
//! The menu page registers its event listener asynchronously, so an opening
//! that arrives earlier waits in `MenuDispatch` and is delivered when the page
//! reports that listener through `candidate_menu_ready`.

use crate::candidate_geometry::{
    apply_popup_geometry, area_height, area_width, beside_position, candidate_surface_rect,
    menu_size_within_candidate, work_area_for_rect,
};
use crate::error::UiError;
use crate::settings::SettingsStateStore;
use crate::ui_preferences::CandidateLayout;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use tauri::{AppHandle, Emitter, Manager, PhysicalSize, WebviewWindow};
use yivacy_ipc::ScreenRect;

const MENU_WINDOW_LABEL: &str = "candidate-menu";
const CANDIDATE_WINDOW_LABEL: &str = "candidate";
const MENU_EVENT: &str = "candidate-menu-open";

/// Visible space kept between the candidate surface and the menu box, in CSS pixels.
const MENU_GAP_PX: f64 = 6.0;

/// Transparent padding of the menu page frame around the visible box, in CSS pixels.
const MENU_FRAME_PADDING_PX: f64 = 8.0;

/// The candidate the open menu acts on.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct CandidateMenuTarget {
    pub(crate) candidate_id: u32,
    pub(crate) text: String,
    pub(crate) snapshot_revision: u64,
    pub(crate) actionable: bool,
    /// True when the candidate is a user dictionary word.
    pub(crate) user_entry: bool,
    /// True while the candidate is pinned to the front of every list.
    pub(crate) pinned: bool,
    /// Center of the candidate card, in the candidate window's CSS pixels.
    pub(crate) anchor_x: f64,
    pub(crate) anchor_y: f64,
    /// Longest side the menu may use, in the menu page's CSS pixels.
    ///
    /// Filled by the native side; zero keeps the measured size.
    #[serde(default)]
    pub(crate) max_width: f64,
    #[serde(default)]
    pub(crate) max_height: f64,
    /// Identifies this opening, so a late size report cannot show a stale menu.
    #[serde(default)]
    pub(crate) menu_id: u64,
}

static NEXT_MENU_ID: AtomicU64 = AtomicU64::new(0);

/// Retains an opening until a listening page measures it.
struct MenuDispatch {
    /// True once the page registered its listener.
    ready: bool,
    /// Newest opening the page has not measured and shown yet.
    pending: Option<CandidateMenuTarget>,
}

impl MenuDispatch {
    const fn new() -> Self {
        Self {
            ready: false,
            pending: None,
        }
    }

    /// Stores the newest opening; returns it when the page can receive it now.
    fn open(&mut self, target: CandidateMenuTarget) -> Option<CandidateMenuTarget> {
        let deliver = self.ready.then(|| target.clone());
        self.pending = Some(target);
        deliver
    }

    /// Marks the page listening and returns the opening it still needs.
    fn listener_ready(&mut self) -> Option<CandidateMenuTarget> {
        self.ready = true;
        self.pending.clone()
    }

    /// Takes the opening whose measured size arrived; stale reports change nothing.
    fn claim_display(&mut self, menu_id: u64) -> Option<CandidateMenuTarget> {
        if self.pending.as_ref().map(|target| target.menu_id) != Some(menu_id) {
            return None;
        }
        self.pending.take()
    }

    /// Drops the opening, so a late readiness or size cannot show an old menu.
    fn hide(&mut self) {
        self.pending = None;
    }
}

static DISPATCH: Mutex<MenuDispatch> = Mutex::new(MenuDispatch::new());

fn dispatch() -> MutexGuard<'static, MenuDispatch> {
    DISPATCH
        .lock()
        .expect("candidate menu dispatch lock poisoned")
}

fn menu_window(app: &AppHandle) -> Result<WebviewWindow, UiError> {
    app.get_webview_window(MENU_WINDOW_LABEL)
        .ok_or_else(|| UiError::new("candidate_menu_window_missing"))
}

fn candidate_window(app: &AppHandle) -> Result<WebviewWindow, UiError> {
    app.get_webview_window(CANDIDATE_WINDOW_LABEL)
        .ok_or_else(|| UiError::new("candidate_menu_window_missing"))
}

fn window_rect(window: &WebviewWindow) -> Result<ScreenRect, UiError> {
    let position = window
        .outer_position()
        .map_err(|_| UiError::new("candidate_menu_geometry_failed"))?;
    let size = window
        .outer_size()
        .map_err(|_| UiError::new("candidate_menu_geometry_failed"))?;
    Ok(ScreenRect {
        left: position.x,
        top: position.y,
        right: position
            .x
            .saturating_add(i32::try_from(size.width).unwrap_or(i32::MAX)),
        bottom: position
            .y
            .saturating_add(i32::try_from(size.height).unwrap_or(i32::MAX)),
    })
}

fn window_scale(window: &WebviewWindow) -> f64 {
    let scale = window.scale_factor().unwrap_or(1.0);
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

/// Queues an opening until the menu page can receive and measure it.
#[tauri::command]
pub(crate) fn candidate_menu_open(
    app: AppHandle,
    mut target: CandidateMenuTarget,
) -> Result<(), UiError> {
    menu_window(&app)?;
    let candidate = candidate_window(&app)?;
    let scale = window_scale(&candidate);
    let rect = window_rect(&candidate)?;
    // The menu page bounds its layout with the candidate window's size, so the
    // measured menu already fits before the window is clamped to the same size.
    target.max_width = f64::from(area_width(rect)) / scale;
    target.max_height = f64::from(area_height(rect)) / scale;
    target.menu_id = NEXT_MENU_ID.fetch_add(1, Ordering::Relaxed) + 1;
    let delivered = dispatch().open(target);
    if let Some(delivered) = delivered {
        emit_target(&app, &delivered)?;
    }
    Ok(())
}

/// Delivers the waiting opening once the page registered its listener.
#[tauri::command]
pub(crate) fn candidate_menu_ready(app: AppHandle) -> Result<(), UiError> {
    let Some(target) = dispatch().listener_ready() else {
        return Ok(());
    };
    emit_target(&app, &target)
}

fn emit_target(app: &AppHandle, target: &CandidateMenuTarget) -> Result<(), UiError> {
    app.emit_to(MENU_WINDOW_LABEL, MENU_EVENT, target)
        .map_err(|_| UiError::new("candidate_menu_emit_failed"))
}

/// Places the menu beside the candidate window and shows it.
#[tauri::command]
pub(crate) fn candidate_menu_size(
    app: AppHandle,
    menu_id: u64,
    width: u32,
    height: u32,
) -> Result<(), UiError> {
    let Some(target) = dispatch().claim_display(menu_id) else {
        return Ok(());
    };
    let window = menu_window(&app)?;
    let candidate = candidate_window(&app)?;
    let scale = window_scale(&candidate);
    let scale_extent = |value: f64| ((value * scale).round() as u32).max(1);
    let rect = window_rect(&candidate)?;
    let vertical =
        app.state::<SettingsStateStore>().candidate_layout() == CandidateLayout::Vertical;
    let size = menu_size_within_candidate(
        PhysicalSize::new(
            scale_extent(f64::from(width)),
            scale_extent(f64::from(height)),
        ),
        rect,
        vertical,
    );
    let anchor = (
        rect.left
            .saturating_add((target.anchor_x * scale).round() as i32),
        rect.top
            .saturating_add((target.anchor_y * scale).round() as i32),
    );
    let work_area = work_area_for_rect(&window, rect)?;
    // The menu window carries transparent padding, so the surface-relative gap
    // shrinks by that padding to keep the visible boxes `MENU_GAP_PX` apart.
    let gap = ((MENU_GAP_PX - MENU_FRAME_PADDING_PX) * scale).round() as i32;
    apply_popup_geometry(
        &window,
        beside_position(
            candidate_surface_rect(rect, scale),
            anchor,
            size,
            work_area,
            vertical,
            gap,
        ),
        size,
    )?;
    show_menu(&app, &window)?;
    #[cfg(windows)]
    outside_click::watch(&window, &candidate);
    Ok(())
}

/// Hides the menu and stops watching for the click that dismisses it.
pub(crate) fn hide(app: &AppHandle) {
    dispatch().hide();
    let was_open = menu_window(app)
        .ok()
        .is_some_and(|window| window.is_visible().unwrap_or(false));
    if let Ok(window) = menu_window(app) {
        if was_open {
            let _ = window.hide();
        }
    }
    #[cfg(windows)]
    outside_click::unwatch();
    #[cfg(windows)]
    if was_open {
        focus::restore_host_window(app);
    }
}

/// Remembers the window the user is typing in, so focus can return to it.
#[cfg(windows)]
pub(crate) fn record_host_window() {
    focus::record_host_window();
}

#[cfg(windows)]
fn show_menu(app: &AppHandle, window: &WebviewWindow) -> Result<(), UiError> {
    focus::show_without_stealing_focus(app, window)
}

#[cfg(not(windows))]
fn show_menu(_app: &AppHandle, window: &WebviewWindow) -> Result<(), UiError> {
    window
        .show()
        .map_err(|_| UiError::new("candidate_menu_show_failed"))
}

#[cfg(windows)]
mod focus {
    use super::{CANDIDATE_WINDOW_LABEL, MENU_WINDOW_LABEL};
    use crate::error::UiError;
    use std::sync::atomic::{AtomicIsize, Ordering};
    use tauri::{AppHandle, Manager, WebviewWindow};
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Threading::GetCurrentProcessId;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId, SetForegroundWindow, ShowWindow,
        SW_SHOWNOACTIVATE,
    };

    /// Last foreground window owned by another process, recorded while the user types.
    static HOST_WINDOW: AtomicIsize = AtomicIsize::new(0);

    fn foreground() -> HWND {
        // SAFETY: reading the system foreground window has no preconditions.
        unsafe { GetForegroundWindow() }
    }

    fn is_own(window: HWND) -> bool {
        if window.0.is_null() {
            return false;
        }
        let mut process = 0u32;
        // SAFETY: `window` is a window handle returned by the system.
        unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
        // SAFETY: reading the current process id has no preconditions.
        process == unsafe { GetCurrentProcessId() }
    }

    /// True for the two popups that a menu opening can activate, so the
    /// settings window keeps the focus it was given on purpose.
    fn is_candidate_surface(app: &AppHandle, window: HWND) -> bool {
        [MENU_WINDOW_LABEL, CANDIDATE_WINDOW_LABEL]
            .into_iter()
            .filter_map(|label| app.get_webview_window(label))
            .filter_map(|surface| surface.hwnd().ok())
            .any(|surface| surface == window)
    }

    pub(super) fn record_host_window() {
        let current = foreground();
        if !is_own(current) {
            HOST_WINDOW.store(current.0 as isize, Ordering::Relaxed);
        }
    }

    /// Shows the menu and gives focus back to the host when a popup took it.
    pub(super) fn show_without_stealing_focus(
        app: &AppHandle,
        window: &WebviewWindow,
    ) -> Result<(), UiError> {
        let menu = window
            .hwnd()
            .map_err(|_| UiError::new("candidate_menu_show_failed"))?;
        window
            .show()
            .map_err(|_| UiError::new("candidate_menu_show_failed"))?;
        // SAFETY: `menu` is this process's menu window and the call only changes its visibility.
        unsafe {
            let _ = ShowWindow(menu, SW_SHOWNOACTIVATE);
        }
        restore_host_window(app);
        Ok(())
    }

    /// Returns focus to the host only when a candidate surface holds it.
    pub(super) fn restore_host_window(app: &AppHandle) {
        let current = foreground();
        if !is_candidate_surface(app, current) {
            return;
        }
        let raw = HOST_WINDOW.load(Ordering::Relaxed);
        if raw == 0 {
            return;
        }
        // SAFETY: `raw` is a window handle recorded from the system foreground window.
        unsafe {
            let _ = SetForegroundWindow(HWND(raw as *mut std::ffi::c_void));
        }
    }
}

#[cfg(windows)]
mod outside_click {
    use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
    use std::time::Duration;
    use tauri::WebviewWindow;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        CallNextHookEx, GetWindowRect, PostMessageW, SetWindowsHookExW, UnhookWindowsHookEx, HHOOK,
        MSLLHOOKSTRUCT, WH_MOUSE_LL, WM_CLOSE, WM_LBUTTONDOWN, WM_MBUTTONDOWN, WM_MOUSEMOVE,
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
        let measured =
            unsafe { GetWindowRect(HWND(raw as *mut std::ffi::c_void), &mut rect).is_ok() };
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
        std::thread::spawn(move || {
            std::thread::sleep(OUTSIDE_GRACE);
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
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(candidate_menu);
}
