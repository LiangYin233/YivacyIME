//! TSF-thread wake-up for work that arrives on another thread.
//!
//! Candidate actions are queued by the HTTP worker thread, but applying one runs
//! a document edit session, which is only legal on the thread that owns the TSF
//! context. This module creates one message-only window on that thread: the
//! worker posts the window a message, and the host's own message pump dispatches
//! it back to the owning thread, where the callback runs.

use std::sync::atomic::{AtomicBool, Ordering};
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, PostMessageW,
    RegisterClassW, SetWindowLongPtrW, GWLP_USERDATA, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE,
    WM_APP, WM_NCDESTROY, WNDCLASSW,
};

/// Message the candidate transport posts to wake the owning thread.
const WAKE_MESSAGE: u32 = WM_APP + 1;
/// Window class of the wake window, stable across text service instances.
const CLASS_NAME: &str = "YivacyTsfWakeV1";

/// Keeps the class registration to one call per process.
static CLASS_REGISTERED: AtomicBool = AtomicBool::new(false);

/// State one wake window owns and invokes on its owning thread.
struct WindowState {
    /// True while the callback may still run.
    enabled: AtomicBool,
    callback: Box<dyn Fn()>,
}

/// One message-only window that runs a callback on the thread that created it.
pub struct ThreadNotifier {
    window: HWND,
    state: *mut WindowState,
    thread_id: u32,
}

/// A handle the HTTP worker uses to wake the owning thread.
#[derive(Clone, Copy)]
pub struct ThreadWaker {
    window: HWND,
}

// SAFETY: an `HWND` is a process-wide handle and `PostMessageW` is documented as
// callable from any thread, so this handle may travel to the HTTP worker.
unsafe impl Send for ThreadWaker {}
unsafe impl Sync for ThreadWaker {}

impl ThreadWaker {
    /// Posts one wake message; false when the window is gone.
    pub fn wake(&self) -> bool {
        // SAFETY: the handle belongs to this process and the message needs no
        // marshaled arguments.
        unsafe { PostMessageW(Some(self.window), WAKE_MESSAGE, WPARAM(0), LPARAM(0)) }.is_ok()
    }
}

impl ThreadNotifier {
    /// Creates the wake window on the calling thread.
    pub fn create(callback: impl Fn() + 'static) -> Option<Self> {
        if !register_window_class() {
            return None;
        }
        let state = Box::into_raw(Box::new(WindowState {
            enabled: AtomicBool::new(true),
            callback: Box::new(callback),
        }));
        let class_name = wide(CLASS_NAME);
        // SAFETY: the class is registered in this process and every argument is
        // a plain value or a pointer to a buffer that outlives the call.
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
            // SAFETY: the state was created above and no window owns it.
            unsafe { drop(Box::from_raw(state)) };
            return None;
        };
        // SAFETY: the window was created on this thread and `state` is the box
        // this call hands to the window procedure.
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, state as isize) };
        // SAFETY: the same window and slot that were just written.
        if unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } != state as isize {
            // SAFETY: no message has run yet, so the box is still ours.
            unsafe {
                let _ = DestroyWindow(window);
                drop(Box::from_raw(state));
            }
            return None;
        }
        Some(Self {
            window,
            state,
            // SAFETY: this thread owns the window it just created.
            thread_id: unsafe { GetCurrentThreadId() },
        })
    }

    /// Returns the handle the HTTP worker posts to.
    pub fn waker(&self) -> ThreadWaker {
        ThreadWaker {
            window: self.window,
        }
    }

    /// Destroys the window and releases its state on the owning thread.
    fn close(&mut self) -> bool {
        if self.window == HWND::default() || unsafe { GetCurrentThreadId() } != self.thread_id {
            return false;
        }
        let state = std::mem::replace(&mut self.state, std::ptr::null_mut());
        // SAFETY: every call below runs on the thread that created the window,
        // and the box is freed only after the window can no longer call it.
        unsafe {
            SetWindowLongPtrW(self.window, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.window);
            if !state.is_null() {
                drop(Box::from_raw(state));
            }
        }
        self.window = HWND::default();
        true
    }
}

impl Drop for ThreadNotifier {
    fn drop(&mut self) {
        if self.close() {
            return;
        }
        // Unreachable in practice: this type is `!Send` and the text service is
        // apartment-bound, so teardown runs on the creating thread. The branch
        // exists so that a teardown from another thread disables the callback
        // and leaks both the window and its state, rather than freeing state a
        // window can still call.
        // SAFETY: the pointer is either null or the state this owner created.
        if let Some(state) = unsafe { self.state.as_ref() } {
            state.enabled.store(false, Ordering::Release);
        }
    }
}

/// Registers the wake window class once per process.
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
    // SAFETY: the class describes a window procedure that lives in this module
    // and a name buffer that outlives the call.
    let registered = unsafe { RegisterClassW(&class) };
    if registered == 0 {
        // A second text service on this thread already registered the class.
        let error = unsafe { GetLastError() };
        if error != ERROR_CLASS_ALREADY_EXISTS {
            return false;
        }
    }
    CLASS_REGISTERED.store(true, Ordering::Release);
    true
}

/// Runs the wake callback for one wake window.
unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == WAKE_MESSAGE {
        // SAFETY: the slot holds either null or the state created for this
        // window, and this procedure runs on the owning thread.
        let state = unsafe { GetWindowLongPtrW(window, GWLP_USERDATA) } as *const WindowState;
        if let Some(state) = unsafe { state.as_ref() } {
            if state.enabled.load(Ordering::Acquire) {
                (state.callback)();
            }
        }
        return LRESULT(0);
    }
    if message == WM_NCDESTROY {
        // SAFETY: the state is freed only after the window stops calling back,
        // so clearing the slot keeps any later message harmless.
        unsafe { SetWindowLongPtrW(window, GWLP_USERDATA, 0) };
    }
    // SAFETY: the default procedure accepts every message for this window.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

/// NUL-terminated UTF-16 copy of one class name.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

#[cfg(test)]
mod tests {
    use super::ThreadNotifier;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use windows::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
    };

    /// Dispatches the messages this thread already has, then yields briefly.
    fn pump_once() {
        let mut message = MSG::default();
        let mut dispatched = false;
        // SAFETY: the message is written by this call before it is dispatched.
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            // SAFETY: the message came from this thread's queue.
            unsafe {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
            }
            dispatched = true;
        }
        if !dispatched {
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    #[test]
    fn a_posted_wake_runs_the_callback_on_the_owning_thread() {
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&runs);
        let notifier = ThreadNotifier::create(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        })
        .expect("a wake window is created on this thread");

        assert!(notifier.waker().wake());
        let deadline = Instant::now() + Duration::from_secs(5);
        while runs.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            pump_once();
        }
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_dropped_notifier_stops_its_callback() {
        let runs = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&runs);
        let notifier = ThreadNotifier::create(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        })
        .expect("a wake window is created on this thread");
        let waker = notifier.waker();
        drop(notifier);

        assert!(!waker.wake(), "a destroyed window cannot be woken");
        pump_once();
        assert_eq!(runs.load(Ordering::SeqCst), 0);
    }
}
