//! Thread-scoped cancellation tokens and active ONNX Runtime run guards.

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

thread_local! {
    static ACTIVE_CANCEL_TOKEN: std::cell::RefCell<Option<Arc<AtomicBool>>> =
        const { std::cell::RefCell::new(None) };
}

struct ThreadTokenGuard {
    previous: Option<Arc<AtomicBool>>,
}

impl Drop for ThreadTokenGuard {
    fn drop(&mut self) {
        ACTIVE_CANCEL_TOKEN.with(|slot| {
            *slot.borrow_mut() = self.previous.take();
        });
    }
}

pub(in crate::reranker) fn with_cancellation_token<R>(
    token: &Arc<AtomicBool>,
    f: impl FnOnce() -> R,
) -> R {
    let previous = ACTIVE_CANCEL_TOKEN.with(|slot| slot.borrow_mut().replace(Arc::clone(token)));
    let _guard = ThreadTokenGuard { previous };
    f()
}

pub(super) fn current_thread_cancel_token() -> Option<Arc<AtomicBool>> {
    ACTIVE_CANCEL_TOKEN.with(|slot| slot.borrow().clone())
}

pub(super) struct ActiveCancellableRun {
    pub(super) token: Option<Arc<AtomicBool>>,
    pub(super) run_options: Arc<ort::session::RunOptions>,
    pub(super) terminated: bool,
}

#[derive(Default)]
pub(super) struct CancellableRunState {
    pub(super) active: Option<ActiveCancellableRun>,
    pub(super) reusable_run_options: Option<Arc<ort::session::RunOptions>>,
}

pub(super) struct ActiveRunGuard<'a> {
    pub(super) state: &'a Mutex<CancellableRunState>,
    pub(super) run_options: Option<Arc<ort::session::RunOptions>>,
}

impl Drop for ActiveRunGuard<'_> {
    fn drop(&mut self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let terminated = state.active.take().is_some_and(|active| active.terminated);
        if let Some(opts) = self.run_options.take() {
            // Reset termination state while holding the lock so the next run
            // cannot observe a stale terminated flag.
            if !terminated || opts.unterminate().is_ok() {
                state.reusable_run_options = Some(opts);
            }
        }
    }
}
