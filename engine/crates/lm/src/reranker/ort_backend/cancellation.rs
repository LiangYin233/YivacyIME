//! Active ONNX Runtime cancellable run guards.

use std::sync::{Arc, Mutex};

pub(super) struct ActiveCancellableRun {
    pub(super) token_addr: usize,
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
