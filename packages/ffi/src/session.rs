//! Thread-pinned session editing, selection, and cancellable candidate queries.

use crate::engine::YivacyEngine;
use crate::snapshot::YivacySnapshot;
use crate::{destroy_boxed, ffi_guard, required_utf8_str};
use std::ffi::c_char;
use std::ptr::null_mut;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_engine::{
    Action, CandidateQuery, CandidateQueryResult, EditResult, ErrorCode, HandleResult, KeyStroke,
    Session, YivacyError,
};

/// Opaque handle owning a single-thread-pinned [`Session`].
pub struct YivacySession {
    inner: Session,
}

/// Opaque handle owning an isolated off-thread [`CandidateQuery`].
pub struct YivacyCandidateQuery {
    inner: CandidateQuery,
}

/// Opaque handle owning a completed [`CandidateQueryResult`].
pub struct YivacyCandidateQueryResult {
    inner: CandidateQueryResult,
}

/// # Safety
///
/// `out_snapshot` must be null or a valid writable pointer.
unsafe fn write_snapshot(out_snapshot: *mut *mut YivacySnapshot, snapshot: YivacySnapshot) {
    if out_snapshot.is_null() {
        return;
    }
    let raw = Box::into_raw(Box::new(snapshot));
    // SAFETY: Caller guarantees `out_snapshot` is writable when non-null.
    unsafe {
        *out_snapshot = raw;
    }
}

/// # Safety
///
/// `out_snapshot` must be null or a valid writable pointer.
unsafe fn clear_snapshot_out(out_snapshot: *mut *mut YivacySnapshot) {
    if !out_snapshot.is_null() {
        // SAFETY: Caller guarantees `out_snapshot` is writable when non-null.
        unsafe {
            *out_snapshot = null_mut();
        }
    }
}

/// # Safety
///
/// `session` must be valid, and `out_snapshot` must be null or writable.
unsafe fn session_mut<'a>(
    session: *mut YivacySession,
    out_snapshot: *mut *mut YivacySnapshot,
) -> Result<&'a mut YivacySession, YivacyError> {
    // SAFETY: Caller guarantees `out_snapshot` is null or writable.
    unsafe {
        clear_snapshot_out(out_snapshot);
    }
    if session.is_null() {
        return Err(YivacyError::new(ErrorCode::InvalidHandle));
    }
    // SAFETY: `session` is non-null and uniquely borrowed for this call.
    Ok(unsafe { &mut *session })
}

fn build_handle_snapshot(
    session: &Session,
    result: HandleResult,
    candidates_changed: bool,
) -> YivacySnapshot {
    YivacySnapshot::from_engine(
        &result.snapshot,
        result.committed.as_ref(),
        session.candidates_current(),
        candidates_changed,
        session.teardown_policy(),
    )
}

fn build_edit_snapshot(session: &Session, result: EditResult) -> YivacySnapshot {
    YivacySnapshot::from_engine(
        &result.snapshot,
        result.snapshot.committed.as_ref(),
        session.candidates_current(),
        result.candidates_changed,
        session.teardown_policy(),
    )
}

/// # Safety
///
/// `session` must be valid on its creator thread; `out_snapshot` must be null or writable.
unsafe fn run_edit(
    session: *mut YivacySession,
    out_snapshot: *mut *mut YivacySnapshot,
    action: Action,
) -> u32 {
    ffi_guard(|| {
        // SAFETY: Forwarded from caller preconditions.
        let session = unsafe { session_mut(session, out_snapshot) }?;
        let result = session.inner.edit_with_change(action)?;
        let projected = build_edit_snapshot(&session.inner, result);
        // SAFETY: `out_snapshot` is null or writable.
        unsafe {
            write_snapshot(out_snapshot, projected);
        }
        Ok(())
    })
}

/// # Safety
///
/// `session` must be valid on its creator thread; `out_snapshot` must be null or writable.
unsafe fn run_session_op(
    session: *mut YivacySession,
    out_snapshot: *mut *mut YivacySnapshot,
    op: impl FnOnce(&mut Session) -> Result<(HandleResult, bool), YivacyError>,
) -> u32 {
    ffi_guard(|| {
        // SAFETY: Forwarded from caller preconditions.
        let session = unsafe { session_mut(session, out_snapshot) }?;
        let (result, changed) = op(&mut session.inner)?;
        let projected = build_handle_snapshot(&session.inner, result, changed);
        // SAFETY: `out_snapshot` is null or writable.
        unsafe {
            write_snapshot(out_snapshot, projected);
        }
        Ok(())
    })
}

/// Opens a new session pinned to the calling thread.
///
/// # Safety
///
/// `engine` must be a valid pointer from [`crate::yivacy_engine_open`], and
/// `out_session` must be a valid writable pointer.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_new(
    engine: *const YivacyEngine,
    out_session: *mut *mut YivacySession,
) -> u32 {
    ffi_guard(|| {
        if out_session.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        // SAFETY: `out_session` is non-null and writable per contract.
        unsafe {
            *out_session = null_mut();
        }
        if engine.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        // SAFETY: `engine` is valid and borrowed for this call.
        let engine = unsafe { &*engine };
        let session = Box::new(YivacySession {
            inner: engine.inner.new_session(),
        });
        // SAFETY: `out_session` is valid and writable.
        unsafe {
            *out_session = Box::into_raw(session);
        }
        Ok(())
    })
}

/// Destroys a [`YivacySession`] handle.
///
/// # Safety
///
/// `session` must be null or a unique pointer returned by [`yivacy_session_new`].
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_destroy(session: *mut YivacySession) {
    // SAFETY: Caller passes null or a unique handle returned by `yivacy_session_new`.
    unsafe {
        destroy_boxed(session);
    }
}

/// Replaces the session's left-context window from an external surrounding-text
/// prefix before the caret (e.g. Android `SurroundingText`).
///
/// # Safety
///
/// `session` must be a valid handle pinned to the current thread, and
/// `utf8_text` must be a valid NUL-terminated UTF-8 string.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_set_left_context(
    session: *mut YivacySession,
    utf8_text: *const c_char,
) -> u32 {
    ffi_guard(|| {
        if session.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        // SAFETY: `session` is non-null and uniquely borrowed for this call.
        let session = unsafe { &mut *session };
        // SAFETY: `utf8_text` is checked by `required_utf8_str`.
        let text = unsafe { required_utf8_str(utf8_text) }?;
        session.inner.set_left_context(text)
    })
}

/// Projects the current session state into a new [`YivacySnapshot`].
///
/// # Safety
///
/// `session` must be valid, and `out_snapshot` must be a valid writable pointer.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_snapshot(
    session: *const YivacySession,
    out_snapshot: *mut *mut YivacySnapshot,
) -> u32 {
    ffi_guard(|| {
        if out_snapshot.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        // SAFETY: `out_snapshot` is non-null and writable.
        unsafe {
            clear_snapshot_out(out_snapshot);
        }
        if session.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        // SAFETY: `session` is valid for this read.
        let session = unsafe { &*session };
        let projected = YivacySnapshot::from_engine(
            session.inner.snapshot(),
            session.inner.snapshot().committed.as_ref(),
            session.inner.candidates_current(),
            false,
            session.inner.teardown_policy(),
        );
        // SAFETY: `out_snapshot` is valid and writable.
        unsafe {
            write_snapshot(out_snapshot, projected);
        }
        Ok(())
    })
}

/// Inserts one Unicode scalar into the foreground composition buffer without refreshing candidates.
///
/// # Safety
///
/// `session` must be valid on its creator thread; `out_snapshot` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_edit_char(
    session: *mut YivacySession,
    unicode_scalar: u32,
    out_snapshot: *mut *mut YivacySnapshot,
) -> u32 {
    let Some(ch) = char::from_u32(unicode_scalar) else {
        // SAFETY: Caller guarantees `out_snapshot` is null or writable.
        unsafe {
            clear_snapshot_out(out_snapshot);
        }
        return ErrorCode::InvalidInput.as_u32();
    };
    // SAFETY: Forwarded from caller preconditions.
    unsafe { run_edit(session, out_snapshot, Action::Key(KeyStroke::text(ch))) }
}

/// Inserts UTF-8 text into the foreground composition buffer without refreshing candidates.
///
/// # Safety
///
/// `session` must be valid on its creator thread; `utf8_text` must be NUL-terminated UTF-8;
/// `out_snapshot` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_edit_insert_text(
    session: *mut YivacySession,
    utf8_text: *const c_char,
    out_snapshot: *mut *mut YivacySnapshot,
) -> u32 {
    ffi_guard(|| {
        // SAFETY: Forwarded from caller preconditions.
        let session = unsafe { session_mut(session, out_snapshot) }?;
        // SAFETY: `utf8_text` is validated as NUL-terminated UTF-8.
        let text = unsafe { required_utf8_str(utf8_text) }?;
        let result = session
            .inner
            .edit_with_change(Action::InsertText(text.to_owned()))?;
        let projected = build_edit_snapshot(&session.inner, result);
        // SAFETY: `out_snapshot` is null or writable.
        unsafe {
            write_snapshot(out_snapshot, projected);
        }
        Ok(())
    })
}

/// Deletes one Unicode scalar before the cursor without refreshing candidates.
///
/// # Safety
///
/// `session` must be valid on its creator thread; `out_snapshot` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_edit_backspace(
    session: *mut YivacySession,
    out_snapshot: *mut *mut YivacySnapshot,
) -> u32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe { run_edit(session, out_snapshot, Action::Backspace) }
}

/// Deletes one Unicode scalar at the cursor without refreshing candidates.
///
/// # Safety
///
/// `session` must be valid on its creator thread; `out_snapshot` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_edit_delete(
    session: *mut YivacySession,
    out_snapshot: *mut *mut YivacySnapshot,
) -> u32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe { run_edit(session, out_snapshot, Action::Delete) }
}

/// Moves the code cursor by `delta` Unicode scalars without refreshing candidates.
///
/// # Safety
///
/// `session` must be valid on its creator thread; `out_snapshot` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_edit_move_cursor(
    session: *mut YivacySession,
    delta: i32,
    out_snapshot: *mut *mut YivacySnapshot,
) -> u32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe { run_edit(session, out_snapshot, Action::MoveCursor { delta }) }
}

/// Cancels the active composition while keeping session context intact.
///
/// # Safety
///
/// `session` must be valid on its creator thread; `out_snapshot` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_cancel(
    session: *mut YivacySession,
    out_snapshot: *mut *mut YivacySnapshot,
) -> u32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe {
        run_session_op(session, out_snapshot, |s| {
            let was_current = s.candidates_current();
            let result = s.handle(Action::Cancel)?;
            let changed = was_current || !result.snapshot.candidates.is_empty();
            Ok((result, changed))
        })
    }
}

/// Resets the composition and clears committed rolling contexts.
///
/// # Safety
///
/// `session` must be valid on its creator thread; `out_snapshot` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_reset(
    session: *mut YivacySession,
    out_snapshot: *mut *mut YivacySnapshot,
) -> u32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe {
        run_session_op(session, out_snapshot, |s| {
            let was_current = s.candidates_current();
            let result = s.handle(Action::Reset)?;
            let changed = was_current || !result.snapshot.candidates.is_empty();
            Ok((result, changed))
        })
    }
}

/// Synchronously refreshes candidates for the current composition buffer.
///
/// # Safety
///
/// `session` must be valid on its creator thread; `out_snapshot` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_refresh_candidates(
    session: *mut YivacySession,
    out_snapshot: *mut *mut YivacySnapshot,
) -> u32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe {
        run_session_op(session, out_snapshot, |s| {
            Ok((s.refresh_candidates()?, true))
        })
    }
}

/// Commits the first visible candidate in the current snapshot.
///
/// # Safety
///
/// `session` must be valid on its creator thread; `out_snapshot` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_commit(
    session: *mut YivacySession,
    out_snapshot: *mut *mut YivacySnapshot,
) -> u32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe {
        run_session_op(session, out_snapshot, |s| {
            Ok((s.handle(Action::Commit)?, true))
        })
    }
}

/// Commits literal UTF-8 text and clears the current composition.
///
/// # Safety
///
/// `session` must be valid on its creator thread; `utf8_text` must be NUL-terminated UTF-8;
/// `out_snapshot` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_commit_text(
    session: *mut YivacySession,
    utf8_text: *const c_char,
    out_snapshot: *mut *mut YivacySnapshot,
) -> u32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe {
        run_session_op(session, out_snapshot, |s| {
            // SAFETY: `utf8_text` is validated as NUL-terminated UTF-8.
            let text = required_utf8_str(utf8_text)?;
            Ok((s.handle(Action::CommitText(text.to_owned()))?, true))
        })
    }
}

/// Commits or locks `candidate_id` and synchronously refreshes any remaining suffix.
///
/// # Safety
///
/// `session` must be valid on its creator thread; `out_snapshot` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_commit_candidate(
    session: *mut YivacySession,
    candidate_id: u32,
    out_snapshot: *mut *mut YivacySnapshot,
) -> u32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe {
        run_session_op(session, out_snapshot, |s| {
            Ok((s.commit_candidate(candidate_id)?, true))
        })
    }
}

/// Commits or locks `candidate_id` and leaves any remaining suffix for an async query.
///
/// # Safety
///
/// `session` must be valid on its creator thread; `out_snapshot` must be null or writable.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_select_candidate_deferred(
    session: *mut YivacySession,
    candidate_id: u32,
    out_snapshot: *mut *mut YivacySnapshot,
) -> u32 {
    // SAFETY: Forwarded from caller preconditions.
    unsafe {
        run_session_op(session, out_snapshot, |s| {
            let result = s.select_candidate_deferred(candidate_id)?;
            let changed = result.committed.is_some();
            Ok((result, changed))
        })
    }
}

/// Captures the current revision into a cancellable off-thread candidate query.
///
/// # Safety
///
/// `session` must be valid on its creator thread; `out_query` must be a valid writable pointer.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_prepare_query(
    session: *mut YivacySession,
    out_query: *mut *mut YivacyCandidateQuery,
) -> u32 {
    ffi_guard(|| {
        if out_query.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        // SAFETY: `out_query` is non-null and writable.
        unsafe {
            *out_query = null_mut();
        }
        if session.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        // SAFETY: `session` is valid and uniquely borrowed for this call.
        let session = unsafe { &mut *session };
        let cancellation = Arc::new(AtomicBool::new(false));
        let query = session.inner.prepare_candidate_query(cancellation)?;
        let boxed = Box::new(YivacyCandidateQuery { inner: query });
        // SAFETY: `out_query` is valid and writable.
        unsafe {
            *out_query = Box::into_raw(boxed);
        }
        Ok(())
    })
}

/// Signals cancellation on any active candidate query prepared by `session`.
///
/// # Safety
///
/// `session` must be null or a valid pointer returned by [`yivacy_session_new`].
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_cancel_query(session: *mut YivacySession) -> u32 {
    ffi_guard(|| {
        if session.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        // SAFETY: `session` is valid and uniquely borrowed for this call.
        let session = unsafe { &mut *session };
        session.inner.cancel_candidate_query();
        Ok(())
    })
}

/// Consumes and executes `query` on the calling thread; sets `*out_result = NULL` if cancelled.
///
/// # Safety
///
/// `query` is always consumed (freed) by this call unless null. `out_result` must
/// be a valid writable pointer.
#[no_mangle]
pub unsafe extern "C" fn yivacy_query_run(
    query: *mut YivacyCandidateQuery,
    out_result: *mut *mut YivacyCandidateQueryResult,
) -> u32 {
    ffi_guard(|| {
        if out_result.is_null() {
            if !query.is_null() {
                // SAFETY: `query` is uniquely owned and consumed on every path.
                unsafe {
                    drop(Box::from_raw(query));
                }
            }
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        // SAFETY: `out_result` is non-null and writable.
        unsafe {
            *out_result = null_mut();
        }
        if query.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        // SAFETY: `query` is uniquely owned and transferred into Rust for execution.
        let boxed = unsafe { Box::from_raw(query) };
        if let Some(result) = boxed.inner.run()? {
            let result_box = Box::new(YivacyCandidateQueryResult { inner: result });
            // SAFETY: `out_result` is valid and writable.
            unsafe {
                *out_result = Box::into_raw(result_box);
            }
        }
        Ok(())
    })
}

/// Destroys an unexecuted [`YivacyCandidateQuery`] handle.
///
/// # Safety
///
/// `query` must be null or a unique pointer returned by [`yivacy_session_prepare_query`]
/// that has not been passed to [`yivacy_query_run`].
#[no_mangle]
pub unsafe extern "C" fn yivacy_query_destroy(query: *mut YivacyCandidateQuery) {
    // SAFETY: Caller passes null or a unique handle returned by `yivacy_session_prepare_query`.
    unsafe {
        destroy_boxed(query);
    }
}

/// Consumes `result` and publishes it to `session` if still current and uncancelled.
///
/// # Safety
///
/// `result` is always consumed (freed) by this call unless null. `session` must
/// be valid on its creator thread; `out_applied` and `out_snapshot` must be null
/// or writable.
#[no_mangle]
pub unsafe extern "C" fn yivacy_session_apply_query(
    session: *mut YivacySession,
    result: *mut YivacyCandidateQueryResult,
    out_applied: *mut bool,
    out_snapshot: *mut *mut YivacySnapshot,
) -> u32 {
    ffi_guard(|| {
        if !out_applied.is_null() {
            // SAFETY: `out_applied` is non-null and writable per contract.
            unsafe {
                *out_applied = false;
            }
        }
        // SAFETY: Caller guarantees `out_snapshot` is null or writable.
        unsafe {
            clear_snapshot_out(out_snapshot);
        }

        let boxed_result = if result.is_null() {
            None
        } else {
            // SAFETY: `result` is uniquely owned and always consumed by this call.
            Some(unsafe { Box::from_raw(result) })
        };

        if session.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        let Some(boxed_result) = boxed_result else {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        };

        // SAFETY: `session` is valid and uniquely borrowed for this call.
        let session = unsafe { &mut *session };
        if let Some(handle_result) = session.inner.apply_candidate_query(boxed_result.inner)? {
            if !out_applied.is_null() {
                // SAFETY: `out_applied` is valid and writable.
                unsafe {
                    *out_applied = true;
                }
            }
            let projected = build_handle_snapshot(&session.inner, handle_result, true);
            // SAFETY: `out_snapshot` is null or writable.
            unsafe {
                write_snapshot(out_snapshot, projected);
            }
        }
        Ok(())
    })
}

/// Destroys an unconsumed [`YivacyCandidateQueryResult`] handle.
///
/// # Safety
///
/// `result` must be null or a unique pointer returned by [`yivacy_query_run`]
/// that has not been passed to [`yivacy_session_apply_query`].
#[no_mangle]
pub unsafe extern "C" fn yivacy_query_result_destroy(result: *mut YivacyCandidateQueryResult) {
    // SAFETY: Caller passes null or a unique handle returned by `yivacy_query_run`.
    unsafe {
        destroy_boxed(result);
    }
}
