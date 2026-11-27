//! TSF-thread wake-up for work that arrives on another thread.
//!
//! Actions queued on the engine pipe reader thread cannot edit a TSF context
//! directly; posting to this message-only window runs the callback on the
//! apartment thread that owns the TSF context.

use crate::wide;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, PostMessageW,
    RegisterClassW, SetWindowLongPtrW, GWLP_USERDATA, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_APP, WM_NCDESTROY, WNDCLASSW,
};

const WAKE_MESSAGE: u32 = WM_APP + 1;
const CLASS_NAME: &str = "YivacyTsfWakeV1";

static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);

struct WindowState(Box<dyn Fn()>);

/// One message-only window that runs a callback on the thread that created it.
pub struct ThreadNotifier {
    window: HWND,
    state: *mut WindowState,
    #[cfg(debug_assertions)]
    thread_id: u32,
}

/// A handle a worker thread uses to wake the owning TSF thread.
#[derive(Clone, Copy)]
pub struct ThreadWaker {
    window: HWND,
}

// SAFETY: an `HWND` is a process-wide handle and `PostMessageW` is thread-safe.
unsafe impl Send for ThreadWaker {}
unsafe impl Sync for ThreadWaker {}

impl ThreadWaker {
    /// Posts one wake message; false when the window is gone.
    pub fn wake(&self) -> bool {
        // SAFETY: the handle belongs to this process and the message needs no marshaled arguments.
        unsafe { PostMessageW(Some(self.window), WAKE_MESSAGE, WPARAM(0), LPARAM(0)) }.is_ok()
    }
}

impl ThreadNotifier {
    /// Creates the wake window on the calling thread.
    pub fn create(callback: impl Fn() + 'static) -> Option<Self> {
        if !register_window_class() {
            return None;
        }
        let state = Box::into_raw(Box::new(WindowState(Box::new(callback))));
        let class_name = wide(CLASS_NAME);
        // SAFETY: `CLASS_NAME` is registered and the NUL-terminated buffer outlives this call.
        let window = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(class_name.as_ptr()),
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
        };
        let Ok(window) = window else {
            // SAFETY: `state` was just allocated and no window owns it.
            unsafe { drop(Box::from_raw(state)) };
            return None;
        };
        // SAFETY: the window was created on this thread and `state` is handed to its wndproc.
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, state as isize) };
        if unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } != state as isize {
            unsafe {
                let _ = DestroyWindow(window);
                drop(Box::from_raw(state));
            }
            return None;
        }
        Some(Self {
            window,
            state,
            #[cfg(debug_assertions)]
            // SAFETY: query current OS thread ID for STA teardown verification.
            thread_id: unsafe { windows::Win32::System::Threading::GetCurrentThreadId() },
        })
    }

    /// Returns the handle worker threads post to.
    pub fn waker(&self) -> ThreadWaker {
        ThreadWaker {
            window: self.window,
        }
    }
}

impl Drop for ThreadNotifier {
    fn drop(&mut self) {
        #[cfg(debug_assertions)]
        debug_assert_eq!(
            unsafe { windows::Win32::System::Threading::GetCurrentThreadId() },
            self.thread_id,
            "ThreadNotifier must be dropped on its creating STA thread"
        );
        // SAFETY: `ThreadNotifier` is `!Send` and apartment-bound, so teardown runs
        // on the creating thread and `state` is freed after `DestroyWindow`.
        unsafe {
            SetWindowLongPtrW(self.window, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.window);
            drop(Box::from_raw(self.state));
        }
    }
}

fn register_window_class() -> bool {
    if CLASS_REGISTERED.load(Ordering::Acquire) {
        return true;
    }
    let class_name = wide(CLASS_NAME);
    let class = WNDCLASSW {
        lpfnWndProc: Some(window_proc),
        lpszClassName: PCWSTR(class_name.as_ptr()),
        ..Default::default()
    };
    let registered = unsafe { RegisterClassW(&class) };
    if registered == 0 && unsafe { GetLastError() } != ERROR_CLASS_ALREADY_EXISTS {
        return false;
    }
    CLASS_REGISTERED.store(true, Ordering::Release);
    true
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        if message == WAKE_MESSAGE {
            let state = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const WindowState;
            if let Some(state) = unsafe { state.as_ref() } {
                (state.0)();
            }
            return LRESULT(0);
        }
        if message == WM_NCDESTROY {
            unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, 0) };
        }
        unsafe { DefWindowProcW(window, message, wparam, lparam) }
    }));
    match result {
        Ok(value) => value,
        Err(_) => {
            crate::debug::runtime_log("panic in ThreadNotifier::window_proc");
            unsafe { DefWindowProcW(window, message, wparam, lparam) }
        }
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(notify);
}
