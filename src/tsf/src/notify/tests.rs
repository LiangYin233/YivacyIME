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
