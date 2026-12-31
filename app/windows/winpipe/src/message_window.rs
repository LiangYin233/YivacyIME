//! Shared Win32 `HWND_MESSAGE` window helper for cross-thread wakeups.
//!
//! Used by both the TSF bridge (`YivacyTsfWakeV1`, including 32-bit WOW64 builds)
//! and the UI settings process (`YivacyUiWakeV1`).

use crate::windows_pipe::wide;
use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, GetLastError, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, FindWindowExW,
    GWLP_USERDATA, GetWindowThreadProcessId, HWND_MESSAGE, PostMessageW, RegisterClassW,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE, WM_NCDESTROY, WNDCLASSW,
};
use windows::core::PCWSTR;

/// Default custom message ID carried by [`MessageWindow`].
pub const WM_WAKE_SIGNAL: u32 = WM_APP + 1;

#[cfg(target_pointer_width = "64")]
unsafe fn get_user_data_ptr(window: HWND) -> isize {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW;
    // SAFETY: caller guarantees `window` is a valid HWND created by this module.
    unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) }
}

#[cfg(target_pointer_width = "32")]
unsafe fn get_user_data_ptr(window: HWND) -> isize {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowLongW;
    // SAFETY: caller guarantees `window` is a valid HWND created by this module.
    unsafe { GetWindowLongW(window, GWLP_USERDATA) as isize }
}

#[cfg(target_pointer_width = "64")]
unsafe fn set_user_data_ptr(window: HWND, value: isize) -> isize {
    use windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW;
    // SAFETY: caller guarantees `window` is a valid HWND on its owning thread.
    unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, value) }
}

#[cfg(target_pointer_width = "32")]
unsafe fn set_user_data_ptr(window: HWND, value: isize) -> isize {
    use windows::Win32::UI::WindowsAndMessaging::SetWindowLongW;
    // SAFETY: caller guarantees `window` is a valid HWND on its owning thread.
    unsafe { SetWindowLongW(window, GWLP_USERDATA, value as i32) as isize }
}

struct WindowState {
    callback: Box<dyn Fn(usize)>,
}

/// Thread-safe handle used to post integer wake signals to a [`MessageWindow`].
#[derive(Clone, Copy)]
pub struct WindowPoster {
    window: HWND,
    pid: u32,
}

// SAFETY: an `HWND` is a process-wide handle and `PostMessageW` is thread-safe.
unsafe impl Send for WindowPoster {}
// SAFETY: `WindowPoster` holds only plain copyable scalars and calls thread-safe Win32 APIs.
unsafe impl Sync for WindowPoster {}

impl WindowPoster {
    /// Posts one integer wake signal; returns `false` if the target window is gone.
    pub fn post(&self, signal: usize) -> bool {
        // SAFETY: the message contains only an integer scalar with no borrowed pointers.
        unsafe { PostMessageW(Some(self.window), WM_WAKE_SIGNAL, WPARAM(signal), LPARAM(0)) }
            .is_ok()
    }

    /// Grants the target window's owning process permission to take foreground focus.
    pub fn allow_set_foreground(&self) {
        // SAFETY: `self.pid` identifies the target process returned by `GetWindowThreadProcessId`.
        let _ = unsafe { AllowSetForegroundWindow(self.pid) };
    }

    /// Returns the PID owning the target window.
    pub const fn process_id(&self) -> u32 {
        self.pid
    }
}

/// Finds a registered message-only window by class name and returns its poster handle.
pub fn find_message_window(class_name: &str) -> Option<WindowPoster> {
    let class = wide(class_name);
    // SAFETY: `class` is NUL-terminated for the duration of the lookup.
    let window = unsafe {
        FindWindowExW(
            Some(HWND_MESSAGE),
            None,
            PCWSTR(class.as_ptr()),
            PCWSTR::null(),
        )
    }
    .ok()?;
    let mut pid = 0u32;
    // SAFETY: `pid` refers to writable local storage.
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    Some(WindowPoster { window, pid })
}

/// Message-only window running `callback(signal)` on the creating thread's message loop.
///
/// On drop, posts `WM_CLOSE` if called from another thread or destroys immediately
/// on the creating thread. Reclaims `WindowState` once in `WM_NCDESTROY`.
pub struct MessageWindow {
    window_raw: isize,
    thread_id: u32,
}

impl MessageWindow {
    /// Registers `class_name` (if not already registered) and creates a message-only window.
    pub fn create(class_name: &str, callback: impl Fn(usize) + 'static) -> Option<Self> {
        let class_wide = wide(class_name);
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            lpszClassName: PCWSTR(class_wide.as_ptr()),
            ..Default::default()
        };
        // SAFETY: `class_wide` is NUL-terminated for `RegisterClassW`.
        let registered = unsafe { RegisterClassW(&class) };
        if registered == 0 && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
            return None;
        }
        let state = Box::into_raw(Box::new(WindowState {
            callback: Box::new(callback),
        }));
        // SAFETY: creating a message-only window on the current thread with no external pointers.
        let Ok(window) = (unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_wide.as_ptr()),
                PCWSTR::null(),
                WINDOW_STYLE(0),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                None,
                None,
            )
        }) else {
            // SAFETY: `state` was just allocated and ownership did not transfer to the window.
            unsafe { drop(Box::from_raw(state)) };
            return None;
        };
        // SAFETY: `window` was created on this thread and owns `state` until `WM_NCDESTROY`.
        unsafe { set_user_data_ptr(window, state as isize) };
        if unsafe { get_user_data_ptr(window) } != state as isize {
            // SAFETY: rollback after failed user-data write; `WM_NCDESTROY` observes 0.
            unsafe {
                let _ = DestroyWindow(window);
                drop(Box::from_raw(state));
            }
            return None;
        }
        // SAFETY: query current OS thread ID for safe teardown dispatch.
        let thread_id = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        Some(Self {
            window_raw: window.0 as isize,
            thread_id,
        })
    }

    /// Returns a thread-safe poster targeting this window.
    pub fn poster(&self) -> WindowPoster {
        // SAFETY: `GetCurrentProcessId` has no preconditions.
        let pid = unsafe { windows::Win32::System::Threading::GetCurrentProcessId() };
        WindowPoster {
            window: HWND(self.window_raw as *mut std::ffi::c_void),
            pid,
        }
    }

    /// Returns the raw `HWND` value as `isize`.
    pub const fn hwnd_raw(&self) -> isize {
        self.window_raw
    }
}

impl Drop for MessageWindow {
    fn drop(&mut self) {
        if self.window_raw == 0 {
            return;
        }
        let hwnd = HWND(self.window_raw as *mut std::ffi::c_void);
        // SAFETY: querying current OS thread ID to decide synchronous vs posted teardown.
        let current_thread = unsafe { windows::Win32::System::Threading::GetCurrentThreadId() };
        if current_thread == self.thread_id {
            // SAFETY: dropping on the owning thread destroys the window synchronously;
            // `WM_NCDESTROY` frees `WindowState` exactly once.
            let _ = unsafe { DestroyWindow(hwnd) };
        } else {
            // SAFETY: `PostMessageW(WM_CLOSE)` is thread-safe and lets the owning thread destroy it.
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if message == WM_WAKE_SIGNAL {
            // SAFETY: reading the `WindowState` pointer installed before `WM_NCDESTROY`.
            let state = unsafe { get_user_data_ptr(window) } as *const WindowState;
            if let Some(state) = unsafe { state.as_ref() } {
                (state.callback)(wparam.0);
            }
            return LRESULT(0);
        }
        if message == WM_NCDESTROY {
            // SAFETY: clear user-data slot first and reclaim `Box<WindowState>` once on teardown.
            let state = unsafe {
                let ptr = get_user_data_ptr(window) as *mut WindowState;
                set_user_data_ptr(window, 0);
                ptr
            };
            if !state.is_null() {
                // SAFETY: `state` was allocated with `Box::into_raw` in `MessageWindow::create`.
                unsafe { drop(Box::from_raw(state)) };
            }
        }
        // SAFETY: forwarding unhandled messages to `DefWindowProcW`.
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }));
    match result {
        Ok(value) => value,
        Err(_) => {
            // SAFETY: fallback default window proc after catching a Rust unwind.
            unsafe { DefWindowProcW(window, message, wparam, lparam) }
        }
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(message_window);
}
