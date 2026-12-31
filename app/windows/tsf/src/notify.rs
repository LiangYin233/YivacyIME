//! TSF-thread wake-up for work that arrives on another thread.
//!
//! Actions queued on the engine pipe reader thread cannot edit a TSF context
//! directly; posting to this message-only window runs the callback on the
//! apartment thread that owns the TSF context.

use yivacy_winpipe::message_window::{MessageWindow, WindowPoster};

const CLASS_NAME: &str = "YivacyTsfWakeV1";

/// One message-only window that runs a callback on the thread that created it.
pub struct ThreadNotifier {
    window: MessageWindow,
}

/// A handle a worker thread uses to wake the owning TSF thread.
#[derive(Clone, Copy)]
pub struct ThreadWaker {
    poster: WindowPoster,
}

impl ThreadWaker {
    /// Posts one wake message; false when the window is gone.
    pub fn wake(&self) -> bool {
        self.poster.post(0)
    }
}

impl ThreadNotifier {
    /// Creates the wake window on the calling thread.
    pub fn create(callback: impl Fn() + 'static) -> Option<Self> {
        let window = MessageWindow::create(CLASS_NAME, move |_| callback())?;
        Some(Self { window })
    }

    /// Returns the handle worker threads post to.
    pub fn waker(&self) -> ThreadWaker {
        ThreadWaker {
            poster: self.window.poster(),
        }
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(notify);
}
