//! Portable C ABI facade for the Yivacy engine, dictionary compiler, and user store.

mod buffer;
mod dictionary;
#[cfg(feature = "engine")]
mod engine;
mod error;
mod learning;
#[cfg(feature = "engine")]
mod prediction;
#[cfg(feature = "engine")]
mod session;
#[cfg(feature = "engine")]
mod snapshot;

pub use buffer::{YivacyBuffer, YivacyBufferView, yivacy_buffer_destroy, yivacy_buffer_view};
#[cfg(any(feature = "engine", feature = "dict-compiler"))]
pub use dictionary::yivacy_dictionary_validate;
#[cfg(feature = "engine")]
pub use dictionary::yivacy_octagram_validate;
#[cfg(feature = "dict-compiler")]
pub use dictionary::{
    YivacyDictCompileResult, YivacyDictCompileView, YivacyDictSourceSlice,
    yivacy_dict_compile_result_destroy, yivacy_dict_compile_result_view,
    yivacy_dictionary_compile_sources, yivacy_dictionary_sources_digest,
};
#[cfg(feature = "engine")]
pub use engine::{
    YivacyBufferReleaseFn, YivacyBytesView, YivacyClockFn, YivacyEngine, YivacyEngineOpenOptions,
    YivacyLocalDateTime, yivacy_engine_destroy, yivacy_engine_dictionary_size, yivacy_engine_open,
    yivacy_engine_open_options_init, yivacy_opencc_convert,
};
pub use error::yivacy_last_error_message;
pub use learning::{
    YivacyLearningStore, yivacy_learning_store_destroy, yivacy_learning_store_exec,
    yivacy_learning_store_flush, yivacy_learning_store_open,
};
#[cfg(feature = "engine")]
pub use prediction::{
    YivacyPrediction, YivacyPredictionListView, YivacyPredictionView, yivacy_engine_predict_next,
    yivacy_prediction_destroy, yivacy_prediction_view, yivacy_session_predict_next,
};
#[cfg(feature = "engine")]
pub use session::{
    YivacyCandidateQuery, YivacyCandidateQueryResult, YivacyKeyEvent, YivacySession,
    YivacySessionOp, YivacyStr, YivacyTokenPathView, YivacyTokenView, YivacyUpdate,
    yivacy_query_destroy, yivacy_query_result_destroy, yivacy_query_run, yivacy_session_apply,
    yivacy_session_apply_query, yivacy_session_cancel_query, yivacy_session_candidate_action,
    yivacy_session_candidate_token_path, yivacy_session_candidate_token_path_json,
    yivacy_session_destroy, yivacy_session_interrupt_preview, yivacy_session_new,
    yivacy_session_prepare_query, yivacy_session_route_key, yivacy_session_set_capabilities,
    yivacy_session_set_left_context, yivacy_session_snapshot, yivacy_session_update,
};
#[cfg(feature = "engine")]
pub use snapshot::{
    YivacyCandidateView, YivacyCommitView, YivacySnapshot, YivacySnapshotView,
    yivacy_snapshot_destroy, yivacy_snapshot_view,
};

use std::ffi::{CStr, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};
use yivacy_types::{ErrorCode, YivacyError};

const INVALID_HANDLE: YivacyError = YivacyError::new(ErrorCode::InvalidHandle);
const INVALID_INPUT: YivacyError = YivacyError::new(ErrorCode::InvalidInput);

/// Unified release version (overridden at build time via `YIVACY_BUILD_VERSION`).
const VERSION: &str = match option_env!("YIVACY_BUILD_VERSION") {
    Some(version) if !version.is_empty() => version,
    _ => env!("CARGO_PKG_VERSION"),
};

/// Success return code shared across C ABI entry points.
pub const YIVACY_OK: u32 = 0;

pub const YIVACY_OPEN_STAGE_NONE: u32 = 0;
pub const YIVACY_OPEN_STAGE_DICTIONARY: u32 = 1;
pub const YIVACY_OPEN_STAGE_OCTAGRAM: u32 = 2;
pub const YIVACY_OPEN_STAGE_RERANKER: u32 = 3;
pub const YIVACY_OPEN_STAGE_PARAMETERS: u32 = 4;

pub const YIVACY_SNAPSHOT_STATUS_IDLE: u32 = 0;
pub const YIVACY_SNAPSHOT_STATUS_COMPOSING: u32 = 1;
pub const YIVACY_SNAPSHOT_STATUS_CANDIDATE_VISIBLE: u32 = 2;

/// Snapshot projection flags accepted by `YivacySessionOp::flags` and `yivacy_session_snapshot`.
pub const YIVACY_SNAPSHOT_FLAG_OMIT_CANDIDATES: u32 = 1 << 0;

pub const YIVACY_CANDIDATE_SOURCE_DICTIONARY: u32 = 0;
pub const YIVACY_CANDIDATE_SOURCE_FALLBACK: u32 = 1;
pub const YIVACY_CANDIDATE_SOURCE_GENERATED: u32 = 2;

pub const YIVACY_CANDIDATE_ATTR_ABBREVIATION: u32 = 1 << 0;
pub const YIVACY_CANDIDATE_ATTR_GRAM: u32 = 1 << 1;
pub const YIVACY_CANDIDATE_ATTR_ONNX: u32 = 1 << 2;
pub const YIVACY_CANDIDATE_ATTR_USER: u32 = 1 << 3;
pub const YIVACY_CANDIDATE_ATTR_CORRECTION: u32 = 1 << 4;
pub const YIVACY_CANDIDATE_ATTR_PINNED: u32 = 1 << 5;

pub const YIVACY_OPENCC_UNCHANGED: u32 = 0;
pub const YIVACY_OPENCC_S2T: u32 = 1;
pub const YIVACY_OPENCC_S2TW: u32 = 2;
pub const YIVACY_OPENCC_S2TWP: u32 = 3;
pub const YIVACY_OPENCC_S2HK: u32 = 4;

pub const YIVACY_TEARDOWN_COMMIT_PREEDIT: u32 = 0;
pub const YIVACY_TEARDOWN_CANCEL_COMPOSITION: u32 = 1;

/// Left-context source accepted by `yivacy_session_set_left_context`.
pub const YIVACY_LEFT_CONTEXT_PROVIDED: u32 = 0;
pub const YIVACY_LEFT_CONTEXT_HOST: u32 = 1;
pub const YIVACY_SESSION_CAP_CONTEXT: u32 = 1 << 0;
pub const YIVACY_SESSION_CAP_LEARNING: u32 = 1 << 1;
pub const YIVACY_SESSION_CAP_PREDICTION: u32 = 1 << 2;
pub const YIVACY_SESSION_CAP_ALL: u32 =
    YIVACY_SESSION_CAP_CONTEXT | YIVACY_SESSION_CAP_LEARNING | YIVACY_SESSION_CAP_PREDICTION;

/// Foreground operation kind accepted by `yivacy_session_apply`.
pub const YIVACY_SESSION_OP_EDIT_CHAR: u32 = 0;
pub const YIVACY_SESSION_OP_EDIT_INSERT_TEXT: u32 = 1;
pub const YIVACY_SESSION_OP_EDIT_BACKSPACE: u32 = 2;
pub const YIVACY_SESSION_OP_EDIT_DELETE: u32 = 3;
pub const YIVACY_SESSION_OP_EDIT_MOVE_CURSOR: u32 = 4;
pub const YIVACY_SESSION_OP_CANCEL: u32 = 5;
pub const YIVACY_SESSION_OP_RESET: u32 = 6;
pub const YIVACY_SESSION_OP_REFRESH_CANDIDATES: u32 = 7;
pub const YIVACY_SESSION_OP_COMMIT: u32 = 8;
pub const YIVACY_SESSION_OP_COMMIT_TEXT: u32 = 9;
pub const YIVACY_SESSION_OP_COMMIT_CANDIDATE: u32 = 10;
pub const YIVACY_SESSION_OP_SELECT_CANDIDATE_DEFERRED: u32 = 11;
pub const YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO: u32 = 12;
pub const YIVACY_SESSION_OP_BREAK_CONTEXT: u32 = 13;
pub const YIVACY_SESSION_OP_COMMIT_CURRENT: u32 = 14;
pub const YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO_CHAR: u32 = 15;

pub const YIVACY_INTERRUPT_RAW: u32 = 1;
pub const YIVACY_INTERRUPT_FIRST: u32 = 2;
pub const YIVACY_QUERY_SYNC: u32 = 0;
pub const YIVACY_QUERY_ASYNC: u32 = 1;
pub const YIVACY_KEY_BACKSPACE: u32 = 1114112;
pub const YIVACY_KEY_DELETE: u32 = 1114113;
pub const YIVACY_KEY_LEFT: u32 = 1114114;
pub const YIVACY_KEY_RIGHT: u32 = 1114115;
pub const YIVACY_KEY_HOME: u32 = 1114116;
pub const YIVACY_KEY_END: u32 = 1114117;
pub const YIVACY_KEY_ESCAPE: u32 = 1114118;
pub const YIVACY_KEY_ENTER: u32 = 1114119;

/// Candidate action accepted by `yivacy_session_candidate_action`.
pub const YIVACY_CANDIDATE_ACTION_BLOCK: u32 = 0;
pub const YIVACY_CANDIDATE_ACTION_PIN: u32 = 1;
pub const YIVACY_CANDIDATE_ACTION_DELETE_USER_ENTRY: u32 = 4;
pub const YIVACY_CANDIDATE_ACTION_ADJUST_COUNT: u32 = 5;

const ENGINE_VERSION_LEN: usize = VERSION.len() + 1;
const ENGINE_VERSION_BYTES: [u8; ENGINE_VERSION_LEN] = {
    let bytes = VERSION.as_bytes();
    let mut out = [0u8; ENGINE_VERSION_LEN];
    let mut index = 0;
    while index < bytes.len() {
        out[index] = bytes[index];
        index += 1;
    }
    out
};

/// Returns a static NUL-terminated UTF-8 string with the linked engine version.
#[unsafe(no_mangle)]
pub extern "C" fn yivacy_ffi_engine_version() -> *const c_char {
    ENGINE_VERSION_BYTES.as_ptr().cast()
}

pub(crate) fn ffi_guard(op: impl FnOnce() -> Result<(), YivacyError>) -> u32 {
    match catch_unwind(AssertUnwindSafe(op)) {
        Ok(Ok(())) => {
            error::set_last_error(None);
            YIVACY_OK
        }
        Ok(Err(err)) => {
            error::set_last_error(Some(err));
            err.code().as_u32()
        }
        Err(_) => {
            error::set_last_error(Some(YivacyError::new(ErrorCode::Internal)));
            ErrorCode::Internal.as_u32()
        }
    }
}

/// # Safety
///
/// `out` must be null or a valid writable pointer.
pub(crate) unsafe fn clear_out<T>(out: *mut *mut T) {
    if !out.is_null() {
        // SAFETY: Caller guarantees `out` is writable when non-null.
        unsafe { out.write(std::ptr::null_mut()) };
    }
}

/// # Safety
///
/// `out` must be a valid writable pointer when non-null.
pub(crate) unsafe fn ffi_boxed_out<T>(
    out: *mut *mut T,
    build: impl FnOnce() -> Result<T, YivacyError>,
) -> u32 {
    ffi_guard(|| {
        if out.is_null() {
            return Err(INVALID_INPUT);
        }
        // SAFETY: The caller supplies writable storage, including on failure.
        unsafe { out.write(std::ptr::null_mut()) };
        let value = build()?;
        // SAFETY: The same output slot remains writable until return.
        unsafe { out.write(Box::into_raw(Box::new(value))) };
        Ok(())
    })
}

macro_rules! ffi_view {
    ($(#[$meta:meta])* $name:ident($handle:ty) -> $view:ty) => {
        $(#[$meta])*
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(handle: *const $handle) -> *const $view {
            if handle.is_null() {
                return std::ptr::null();
            }
            // SAFETY: Caller guarantees `handle` is non-null and valid for the duration of the call.
            unsafe { &raw const (*handle).view }
        }
    };
}

macro_rules! ffi_destroy {
    ($(#[$meta:meta])* $name:ident($handle:ty)) => {
        $(#[$meta])*
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(handle: *mut $handle) {
            // SAFETY: Caller passes null or a unique heap handle created via `Box::into_raw`.
            unsafe { crate::destroy_boxed(handle) };
        }
    };
}

pub(crate) use {ffi_destroy, ffi_view};

/// # Safety
///
/// `ptr` must be null or a unique pointer previously created with `Box::into_raw`.
pub(crate) unsafe fn destroy_boxed<T>(ptr: *mut T) {
    if ptr.is_null() {
        return;
    }
    let _ = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: Caller guarantees `ptr` is uniquely owned and heap-allocated via `Box`.
        unsafe { drop(Box::from_raw(ptr)) };
    }));
}

/// # Safety
///
/// `ptr` must be null or point to a valid NUL-terminated string.
pub(crate) unsafe fn optional_utf8_str<'a>(
    ptr: *const c_char,
) -> Result<Option<&'a str>, YivacyError> {
    if ptr.is_null() {
        return Ok(None);
    }
    // SAFETY: Caller guarantees `ptr` points to a valid NUL-terminated C string.
    let cstr = unsafe { CStr::from_ptr(ptr) };
    cstr.to_str().map(Some).map_err(|_| INVALID_INPUT)
}

/// # Safety
///
/// `ptr` must point to a valid NUL-terminated string when non-null.
pub(crate) unsafe fn required_utf8_str<'a>(ptr: *const c_char) -> Result<&'a str, YivacyError> {
    // SAFETY: Forwarded from caller precondition.
    unsafe { optional_utf8_str(ptr) }?.ok_or(INVALID_INPUT)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(ffi);
}
