//! Thread-pinned session editing, selection, candidate actions, and cancellable queries.

use crate::buffer::{YivacyBuffer, make_utf8_buffer};
use crate::engine::YivacyEngine;
use crate::snapshot::YivacySnapshot;
use crate::{
    INVALID_HANDLE, INVALID_INPUT, YIVACY_CANDIDATE_ACTION_ADJUST_COUNT,
    YIVACY_CANDIDATE_ACTION_BLOCK, YIVACY_CANDIDATE_ACTION_DELETE_USER_ENTRY,
    YIVACY_CANDIDATE_ACTION_PIN, YIVACY_LEFT_CONTEXT_HOST, YIVACY_LEFT_CONTEXT_PROVIDED,
    YIVACY_SESSION_OP_BREAK_CONTEXT, YIVACY_SESSION_OP_CANCEL, YIVACY_SESSION_OP_COMMIT,
    YIVACY_SESSION_OP_COMMIT_CANDIDATE, YIVACY_SESSION_OP_COMMIT_TEXT,
    YIVACY_SESSION_OP_EDIT_BACKSPACE, YIVACY_SESSION_OP_EDIT_CHAR, YIVACY_SESSION_OP_EDIT_DELETE,
    YIVACY_SESSION_OP_EDIT_INSERT_TEXT, YIVACY_SESSION_OP_EDIT_MOVE_CURSOR,
    YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO, YIVACY_SESSION_OP_REFRESH_CANDIDATES,
    YIVACY_SESSION_OP_RESET, YIVACY_SESSION_OP_SELECT_CANDIDATE_DEFERRED,
    YIVACY_SNAPSHOT_FLAG_OMIT_CANDIDATES, clear_out, ffi_boxed_out, ffi_guard, required_utf8_str,
};
use std::ffi::c_char;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use yivacy_engine::{
    Action, CandidateAction, CandidateQuery, CandidateQueryResult, ErrorCode, KeyStroke,
    LeftContext, Session, YivacyError,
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

/// Tagged foreground operation passed to [`yivacy_session_apply`].
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct YivacySessionOp {
    pub kind: u32,
    pub flags: u32,
    pub arg: i64,
    pub text: *const c_char,
}

fn parse_snapshot_flags(flags: u32) -> Result<bool, YivacyError> {
    if flags & !YIVACY_SNAPSHOT_FLAG_OMIT_CANDIDATES != 0 {
        return Err(INVALID_INPUT);
    }
    Ok(flags & YIVACY_SNAPSHOT_FLAG_OMIT_CANDIDATES == 0)
}

fn parse_candidate_action(action: u32, delta: i64) -> Result<CandidateAction, YivacyError> {
    match action {
        YIVACY_CANDIDATE_ACTION_BLOCK => Ok(CandidateAction::Block),
        YIVACY_CANDIDATE_ACTION_PIN => Ok(CandidateAction::Pin),
        YIVACY_CANDIDATE_ACTION_DELETE_USER_ENTRY => Ok(CandidateAction::DeleteUserEntry),
        YIVACY_CANDIDATE_ACTION_ADJUST_COUNT => Ok(CandidateAction::AdjustCount { delta }),
        _ => Err(INVALID_INPUT),
    }
}

/// # Safety
///
/// `op.text` must be a valid NUL-terminated UTF-8 string when `op.kind` is
/// `YIVACY_SESSION_OP_EDIT_INSERT_TEXT` or `YIVACY_SESSION_OP_COMMIT_TEXT`.
unsafe fn apply_session_op(
    session: &mut Session,
    op: &YivacySessionOp,
) -> Result<bool, YivacyError> {
    match op.kind {
        YIVACY_SESSION_OP_EDIT_CHAR => {
            let scalar = u32::try_from(op.arg).map_err(|_| INVALID_INPUT)?;
            let ch = char::from_u32(scalar).ok_or(INVALID_INPUT)?;
            Ok(session
                .edit(Action::Key(KeyStroke::text(ch)))?
                .candidates_changed)
        }
        YIVACY_SESSION_OP_EDIT_INSERT_TEXT => {
            // SAFETY: Caller guarantees `op.text` is NUL-terminated UTF-8 for insert ops.
            let text = unsafe { required_utf8_str(op.text) }?;
            Ok(session
                .edit(Action::InsertText(text.to_owned()))?
                .candidates_changed)
        }
        YIVACY_SESSION_OP_EDIT_BACKSPACE => Ok(session.edit(Action::Backspace)?.candidates_changed),
        YIVACY_SESSION_OP_EDIT_DELETE => Ok(session.edit(Action::Delete)?.candidates_changed),
        YIVACY_SESSION_OP_EDIT_MOVE_CURSOR => {
            let delta = i32::try_from(op.arg).map_err(|_| INVALID_INPUT)?;
            Ok(session
                .edit(Action::MoveCursor { delta })?
                .candidates_changed)
        }
        YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO => {
            if op.arg < 0 {
                return Err(INVALID_INPUT);
            }
            let offset = usize::try_from(op.arg).unwrap_or(usize::MAX);
            Ok(session.set_cursor_utf8_bytes(offset)?.candidates_changed)
        }
        YIVACY_SESSION_OP_BREAK_CONTEXT => {
            session.break_context()?;
            Ok(false)
        }
        YIVACY_SESSION_OP_CANCEL | YIVACY_SESSION_OP_RESET => {
            let had_candidates = !session.snapshot().candidates.is_empty();
            let action = if op.kind == YIVACY_SESSION_OP_CANCEL {
                Action::Cancel
            } else {
                Action::Reset
            };
            session.handle(action)?;
            Ok(had_candidates)
        }
        YIVACY_SESSION_OP_REFRESH_CANDIDATES => {
            session.refresh_candidates()?;
            Ok(true)
        }
        YIVACY_SESSION_OP_COMMIT => {
            session.handle(Action::Commit)?;
            Ok(true)
        }
        YIVACY_SESSION_OP_COMMIT_TEXT => {
            // SAFETY: Caller guarantees `op.text` is NUL-terminated UTF-8 for commit_text ops.
            let text = unsafe { required_utf8_str(op.text) }?;
            session.handle(Action::CommitText(text.to_owned()))?;
            Ok(true)
        }
        YIVACY_SESSION_OP_COMMIT_CANDIDATE => {
            let candidate_id = u32::try_from(op.arg).map_err(|_| INVALID_INPUT)?;
            session.commit_candidate(candidate_id)?;
            Ok(true)
        }
        YIVACY_SESSION_OP_SELECT_CANDIDATE_DEFERRED => {
            let candidate_id = u32::try_from(op.arg).map_err(|_| INVALID_INPUT)?;
            // Partial selection clears the previous list without committing text.
            let generation = session.snapshot().generation;
            Ok(session.select_candidate_deferred(candidate_id)?.generation != generation)
        }
        _ => Err(INVALID_INPUT),
    }
}

/// Opens a new session pinned to the calling thread.
///
/// # Safety
///
/// `engine` must be a valid pointer from [`crate::yivacy_engine_open`], and
/// `out_session` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_session_new(
    engine: *const YivacyEngine,
    out_session: *mut *mut YivacySession,
) -> u32 {
    // SAFETY: `out_session` is checked by `ffi_boxed_out`; `engine` is validated below.
    unsafe {
        ffi_boxed_out(out_session, || {
            let engine = engine.as_ref().ok_or(INVALID_HANDLE)?;
            Ok(YivacySession {
                inner: engine.inner.new_session(),
            })
        })
    }
}

crate::ffi_destroy!(
    /// Destroys a [`YivacySession`] handle.
    ///
    /// # Safety
    ///
    /// `handle` must be null or a unique pointer returned by [`yivacy_session_new`].
    yivacy_session_destroy(YivacySession)
);

/// Replaces the session's left-context window from an external surrounding-text
/// prefix before the caret.
///
/// `source` selects `YIVACY_LEFT_CONTEXT_PROVIDED` (rolling portable context,
/// idempotent on self-echo) or `YIVACY_LEFT_CONTEXT_HOST` (authoritative host
/// prefix).
///
/// # Safety
///
/// `session` must be a valid handle pinned to the current thread, and
/// `utf8_text` must be a valid NUL-terminated UTF-8 string.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_session_set_left_context(
    session: *mut YivacySession,
    utf8_text: *const c_char,
    source: u32,
) -> u32 {
    ffi_guard(|| {
        // SAFETY: Non-null session is uniquely borrowed for this call.
        let session = unsafe { session.as_mut() }.ok_or(INVALID_HANDLE)?;
        // SAFETY: `utf8_text` is checked by `required_utf8_str`.
        let text = unsafe { required_utf8_str(utf8_text) }?;
        let left_context = match source {
            YIVACY_LEFT_CONTEXT_PROVIDED => LeftContext::Provided(text),
            YIVACY_LEFT_CONTEXT_HOST => LeftContext::Host(text),
            _ => return Err(INVALID_INPUT),
        };
        session.inner.set_left_context(left_context)
    })
}

/// Serializes the decoded `LearningToken` path for `candidate_id` as UTF-8 JSON
/// into `out_json`, or sets `*out_json = NULL` when no token path exists for
/// that candidate.
///
/// # Safety
///
/// `session` must be valid on its creator thread, and `out_json` must be
/// non-null and writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_session_candidate_token_path_json(
    session: *const YivacySession,
    candidate_id: u32,
    out_json: *mut *mut YivacyBuffer,
) -> u32 {
    ffi_guard(|| {
        if out_json.is_null() {
            return Err(INVALID_INPUT);
        }
        // SAFETY: `out_json` is non-null and writable per contract.
        unsafe { out_json.write(std::ptr::null_mut()) };
        // SAFETY: Non-null session is readable for this call.
        let session = unsafe { session.as_ref() }.ok_or(INVALID_HANDLE)?;
        let Some(tokens) = session.inner.candidate_token_path(candidate_id) else {
            return Ok(());
        };
        let bytes =
            serde_json::to_vec(tokens).map_err(|_| YivacyError::new(ErrorCode::Internal))?;
        // SAFETY: `out_json` remains valid and writable per contract.
        unsafe { out_json.write(Box::into_raw(Box::new(make_utf8_buffer(bytes)))) };
        Ok(())
    })
}

/// Projects the current session state into a new [`YivacySnapshot`].
///
/// Pass `flags = YIVACY_SNAPSHOT_FLAG_OMIT_CANDIDATES` to skip copying the
/// candidate list when only preedit/cursor/status metadata is needed.
///
/// # Safety
///
/// `session` must be valid, and `out_snapshot` must be a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_session_snapshot(
    session: *const YivacySession,
    flags: u32,
    out_snapshot: *mut *mut YivacySnapshot,
) -> u32 {
    // SAFETY: `out_snapshot` is checked by `ffi_boxed_out`; `session` is validated below.
    unsafe {
        ffi_boxed_out(out_snapshot, || {
            let session = session.as_ref().ok_or(INVALID_HANDLE)?;
            let include_candidates = parse_snapshot_flags(flags)?;
            Ok(YivacySnapshot::from_session(
                &session.inner,
                false,
                include_candidates,
            ))
        })
    }
}

/// Applies one foreground [`YivacySessionOp`] to `session` and optionally writes
/// the resulting [`YivacySnapshot`] into `out_snapshot`.
///
/// # Safety
///
/// A non-null `session` must be valid on its creator thread. A non-null `op`
/// must point to a valid [`YivacySessionOp`]. `out_snapshot` must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_session_apply(
    session: *mut YivacySession,
    op: *const YivacySessionOp,
    out_snapshot: *mut *mut YivacySnapshot,
) -> u32 {
    ffi_guard(|| {
        // SAFETY: Caller guarantees `out_snapshot` is null or writable.
        unsafe { clear_out(out_snapshot) };
        // SAFETY: Non-null session is uniquely borrowed for this call.
        let session = unsafe { session.as_mut() }.ok_or(INVALID_HANDLE)?;
        // SAFETY: Non-null op is readable for this call.
        let op = unsafe { op.as_ref() }.ok_or(INVALID_INPUT)?;
        let include_candidates = parse_snapshot_flags(op.flags)?;
        // SAFETY: Forwarded from caller preconditions on `op.text`.
        let changed = unsafe { apply_session_op(&mut session.inner, op) }?;
        if !out_snapshot.is_null() {
            let projected =
                YivacySnapshot::from_session(&session.inner, changed, include_candidates);
            // SAFETY: `out_snapshot` is non-null and writable per caller contract.
            unsafe { out_snapshot.write(Box::into_raw(Box::new(projected))) };
        }
        Ok(())
    })
}

/// Applies one candidate action (`YIVACY_CANDIDATE_ACTION_*`) to `candidate_id`.
///
/// `delta` is used only when `action == YIVACY_CANDIDATE_ACTION_ADJUST_COUNT`.
/// `out_result_json` may be NULL; when non-NULL it receives a UTF-8 JSON
/// [`YivacyBuffer`] with `code`, `text`, and `deleted_entries`.
///
/// # Safety
///
/// `session` must be valid on its creator thread, and `out_result_json` must
/// be null or a valid writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_session_candidate_action(
    session: *mut YivacySession,
    candidate_id: u32,
    action: u32,
    delta: i64,
    out_result_json: *mut *mut YivacyBuffer,
) -> u32 {
    ffi_guard(|| {
        // SAFETY: `out_result_json` is null or writable per contract.
        unsafe { clear_out(out_result_json) };
        // SAFETY: Non-null session is uniquely borrowed for this call.
        let session = unsafe { session.as_mut() }.ok_or(INVALID_HANDLE)?;
        let action = parse_candidate_action(action, delta)?;
        let outcome = session.inner.apply_candidate_action(candidate_id, action)?;
        if !out_result_json.is_null() {
            let bytes =
                serde_json::to_vec(&outcome).map_err(|_| YivacyError::new(ErrorCode::Internal))?;
            // SAFETY: `out_result_json` is non-null and writable per contract.
            unsafe { out_result_json.write(Box::into_raw(Box::new(make_utf8_buffer(bytes)))) };
        }
        Ok(())
    })
}

/// Captures the current revision into a cancellable off-thread candidate query.
///
/// # Safety
///
/// `session` must be valid on its creator thread; `out_query` must be a valid
/// writable pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_session_prepare_query(
    session: *mut YivacySession,
    out_query: *mut *mut YivacyCandidateQuery,
) -> u32 {
    // SAFETY: `out_query` is checked by `ffi_boxed_out`; `session` is validated below.
    unsafe {
        ffi_boxed_out(out_query, || {
            let session = session.as_mut().ok_or(INVALID_HANDLE)?;
            let cancellation = Arc::new(AtomicBool::new(false));
            let query = session.inner.prepare_candidate_query(cancellation)?;
            Ok(YivacyCandidateQuery { inner: query })
        })
    }
}

/// Signals cancellation on any active candidate query prepared by `session`.
///
/// # Safety
///
/// `session` must be null or a valid pointer returned by [`yivacy_session_new`].
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_session_cancel_query(session: *mut YivacySession) -> u32 {
    ffi_guard(|| {
        // SAFETY: Non-null session is uniquely borrowed for this call.
        let session = unsafe { session.as_mut() }.ok_or(INVALID_HANDLE)?;
        session.inner.cancel_candidate_query();
        Ok(())
    })
}

/// Consumes and executes `query` on the calling thread; sets `*out_result = NULL` if cancelled.
///
/// # Safety
///
/// A non-null `query` must be uniquely owned and is consumed even on error.
/// A non-null `out_result` must be writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_query_run(
    query: *mut YivacyCandidateQuery,
    out_result: *mut *mut YivacyCandidateQueryResult,
) -> u32 {
    ffi_guard(|| {
        // SAFETY: This call consumes a non-null query, including on errors.
        let query = (!query.is_null()).then(|| unsafe { Box::from_raw(query) });
        if out_result.is_null() {
            return Err(INVALID_INPUT);
        }
        // SAFETY: The non-null output slot is writable.
        unsafe { out_result.write(std::ptr::null_mut()) };
        let query = query.ok_or(INVALID_HANDLE)?;
        if let Some(result) = query.inner.run()? {
            let result = YivacyCandidateQueryResult { inner: result };
            // SAFETY: `out_result` is valid and writable.
            unsafe { out_result.write(Box::into_raw(Box::new(result))) };
        }
        Ok(())
    })
}

crate::ffi_destroy!(
    /// Destroys an unexecuted [`YivacyCandidateQuery`] handle.
    ///
    /// # Safety
    ///
    /// `handle` must be null or a unique pointer returned by [`yivacy_session_prepare_query`]
    /// that has not been passed to [`yivacy_query_run`].
    yivacy_query_destroy(YivacyCandidateQuery)
);

/// Consumes `result` and publishes it to `session` if still current and uncancelled.
///
/// # Safety
///
/// A non-null `result` must be uniquely owned and is consumed even on error.
/// A non-null `session` must be valid on its creator thread. Both outputs
/// must be null or writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_session_apply_query(
    session: *mut YivacySession,
    result: *mut YivacyCandidateQueryResult,
    out_applied: *mut bool,
    out_snapshot: *mut *mut YivacySnapshot,
) -> u32 {
    ffi_guard(|| {
        if !out_applied.is_null() {
            // SAFETY: `out_applied` is non-null and writable per contract.
            unsafe { out_applied.write(false) };
        }
        // SAFETY: Caller guarantees `out_snapshot` is null or writable.
        unsafe { clear_out(out_snapshot) };

        // SAFETY: This call consumes a non-null result, including on errors.
        let result = (!result.is_null()).then(|| unsafe { Box::from_raw(result) });
        // SAFETY: A non-null session is uniquely borrowed.
        let session = unsafe { session.as_mut() }.ok_or(INVALID_HANDLE)?;
        let result = result.ok_or(INVALID_INPUT)?;
        if session.inner.apply_candidate_query(result.inner)?.is_none() {
            return Ok(());
        }
        if !out_applied.is_null() {
            // SAFETY: `out_applied` is valid and writable.
            unsafe { out_applied.write(true) };
        }
        if !out_snapshot.is_null() {
            let projected = YivacySnapshot::from_session(&session.inner, true, true);
            // SAFETY: `out_snapshot` is non-null and writable per caller contract.
            unsafe { out_snapshot.write(Box::into_raw(Box::new(projected))) };
        }
        Ok(())
    })
}

crate::ffi_destroy!(
    /// Destroys an unconsumed [`YivacyCandidateQueryResult`] handle.
    ///
    /// # Safety
    ///
    /// `handle` must be null or a unique pointer returned by [`yivacy_query_run`]
    /// that has not been passed to [`yivacy_session_apply_query`].
    yivacy_query_result_destroy(YivacyCandidateQueryResult)
);
