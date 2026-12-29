//! Thread-local privacy-safe error message projected across the C ABI.

use std::cell::{Cell, RefCell};
use std::ffi::{CString, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};
use yivacy_engine::YivacyError;

thread_local! {
    static LAST_ERROR: Cell<Option<YivacyError>> = const { Cell::new(None) };
    static LAST_ERROR_CSTR: RefCell<CString> = RefCell::new(CString::default());
}

pub(crate) fn set_last_error(error: Option<YivacyError>) {
    LAST_ERROR.with(|slot| slot.set(error));
}

/// Returns the privacy-safe display string of the most recent FFI error on the
/// calling thread, or `""` when the last call succeeded.
///
/// The returned pointer remains valid until the next FFI call on the same thread.
#[unsafe(no_mangle)]
pub extern "C" fn yivacy_last_error_message() -> *const c_char {
    catch_unwind(AssertUnwindSafe(|| {
        let Some(error) = LAST_ERROR.with(Cell::get) else {
            return c"".as_ptr();
        };
        let text = error.to_string();
        let cstr = CString::new(text).unwrap_or_default();
        LAST_ERROR_CSTR.with(|slot| {
            let mut guard = slot.borrow_mut();
            *guard = cstr;
            guard.as_ptr()
        })
    }))
    .unwrap_or_else(|_| c"".as_ptr())
}
