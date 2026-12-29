//! Thread-pinned session editing, selection, candidate actions, and cancellable queries.

use crate::buffer::{YivacyBuffer, make_utf8_buffer};
use crate::engine::YivacyEngine;
use crate::snapshot::YivacySnapshot;
use crate::{
    YIVACY_CANDIDATE_ACTION_ADJUST_COUNT, YIVACY_CANDIDATE_ACTION_BLOCK,
    YIVACY_CANDIDATE_ACTION_DELETE_USER_ENTRY, YIVACY_CANDIDATE_ACTION_PIN,
    YIVACY_LEFT_CONTEXT_HOST, YIVACY_LEFT_CONTEXT_PROVIDED, YIVACY_SESSION_OP_BREAK_CONTEXT,
    YIVACY_SESSION_OP_CANCEL, YIVACY_SESSION_OP_COMMIT, YIVACY_SESSION_OP_COMMIT_CANDIDATE,
    YIVACY_SESSION_OP_COMMIT_TEXT, YIVACY_SESSION_OP_EDIT_BACKSPACE, YIVACY_SESSION_OP_EDIT_CHAR,
    YIVACY_SESSION_OP_EDIT_DELETE, YIVACY_SESSION_OP_EDIT_INSERT_TEXT,
    YIVACY_SESSION_OP_EDIT_MOVE_CURSOR, YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO,
    YIVACY_SESSION_OP_REFRESH_CANDIDATES, YIVACY_SESSION_OP_RESET,
    YIVACY_SESSION_OP_SELECT_CANDIDATE_DEFERRED, YIVACY_SNAPSHOT_FLAG_OMIT_CANDIDATES, clear_out,
    ffi_guard, required_utf8_str, write_optional_boxed_out,
};
use std::ffi::c_char;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use yivacy_engine::{
    Action, CandidateAction, CandidateQuery, CandidateQueryResult, ErrorCode, KeyStroke,
    LeftContext, Session, Snapshot, YivacyError,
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

#[derive(serde::Serialize)]
struct CandidateActionOutcomeJson {
    code: String,
    text: String,
    deleted_entries: u64,
}

fn parse_snapshot_flags(flags: u32) -> Result<bool, YivacyError> {
    if flags & !YIVACY_SNAPSHOT_FLAG_OMIT_CANDIDATES != 0 {
        return Err(YivacyError::new(ErrorCode::InvalidInput));
    }
    Ok(flags & YIVACY_SNAPSHOT_FLAG_OMIT_CANDIDATES == 0)
}

fn parse_candidate_action(action: u32, delta: i64) -> Result<CandidateAction, YivacyError> {
    match action {
        YIVACY_CANDIDATE_ACTION_BLOCK => Ok(CandidateAction::Block),
        YIVACY_CANDIDATE_ACTION_PIN => Ok(CandidateAction::Pin),
        YIVACY_CANDIDATE_ACTION_DELETE_USER_ENTRY => Ok(CandidateAction::DeleteUserEntry),
        YIVACY_CANDIDATE_ACTION_ADJUST_COUNT => Ok(CandidateAction::AdjustCount { delta }),
        _ => Err(YivacyError::new(ErrorCode::InvalidInput)),
    }
}

fn build_handle_snapshot(
    session: &Session,
    snapshot: &Snapshot,
    candidates_changed: bool,
    include_candidates: bool,
) -> YivacySnapshot {
    let raw_code = session.raw_code();
    YivacySnapshot::from_engine(
        snapshot,
        &raw_code,
        session.locked_text_utf8_bytes(),
        session.candidates_current(),
        candidates_changed,
        session.teardown_policy(),
        include_candidates,
    )
}

/// # Safety
///
/// `op.text` must be a valid NUL-terminated UTF-8 string when `op.kind` is
/// `YIVACY_SESSION_OP_EDIT_INSERT_TEXT` or `YIVACY_SESSION_OP_COMMIT_TEXT`.
unsafe fn apply_session_op(
    session: &mut Session,
    op: &YivacySessionOp,
) -> Result<(Option<Arc<Snapshot>>, bool), YivacyError> {
    let invalid = || YivacyError::new(ErrorCode::InvalidInput);
    match op.kind {
        YIVACY_SESSION_OP_EDIT_CHAR => {
            let scalar = u32::try_from(op.arg).map_err(|_| invalid())?;
            let ch = char::from_u32(scalar).ok_or_else(invalid)?;
            let result = session.edit(Action::Key(KeyStroke::text(ch)))?;
            Ok((Some(result.snapshot), result.candidates_changed))
        }
        YIVACY_SESSION_OP_EDIT_INSERT_TEXT => {
            // SAFETY: Caller guarantees `op.text` is NUL-terminated UTF-8 for insert ops.
            let text = unsafe { required_utf8_str(op.text) }?;
            let result = session.edit(Action::InsertText(text.to_owned()))?;
            Ok((Some(result.snapshot), result.candidates_changed))
        }
        YIVACY_SESSION_OP_EDIT_BACKSPACE => {
            let result = session.edit(Action::Backspace)?;
            Ok((Some(result.snapshot), result.candidates_changed))
        }
        YIVACY_SESSION_OP_EDIT_DELETE => {
            let result = session.edit(Action::Delete)?;
            Ok((Some(result.snapshot), result.candidates_changed))
        }
        YIVACY_SESSION_OP_EDIT_MOVE_CURSOR => {
            let delta = i32::try_from(op.arg).map_err(|_| invalid())?;
            let result = session.edit(Action::MoveCursor { delta })?;
            Ok((Some(result.snapshot), result.candidates_changed))
        }
        YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO => {
            if op.arg < 0 {
                return Err(invalid());
            }
            let offset = usize::try_from(op.arg).unwrap_or(usize::MAX);
            let result = session.set_cursor_utf8_bytes(offset)?;
            Ok((Some(result.snapshot), result.candidates_changed))
        }
        YIVACY_SESSION_OP_BREAK_CONTEXT => {
            session.break_context()?;
            Ok((None, false))
        }
        YIVACY_SESSION_OP_CANCEL => {
            let had_candidates = !session.snapshot().candidates.is_empty();
            Ok((Some(session.handle(Action::Cancel)?), had_candidates))
        }
        YIVACY_SESSION_OP_RESET => {
            let had_candidates = !session.snapshot().candidates.is_empty();
            Ok((Some(session.handle(Action::Reset)?), had_candidates))
        }
        YIVACY_SESSION_OP_REFRESH_CANDIDATES => Ok((Some(session.refresh_candidates()?), true)),
        YIVACY_SESSION_OP_COMMIT => Ok((Some(session.handle(Action::Commit)?), true)),
        YIVACY_SESSION_OP_COMMIT_TEXT => {
            // SAFETY: Caller guarantees `op.text` is NUL-terminated UTF-8 for commit_text ops.
            let text = unsafe { required_utf8_str(op.text) }?;
            Ok((
                Some(session.handle(Action::CommitText(text.to_owned()))?),
                true,
            ))
        }
        YIVACY_SESSION_OP_COMMIT_CANDIDATE => {
            let candidate_id = u32::try_from(op.arg).map_err(|_| invalid())?;
            Ok((Some(session.commit_candidate(candidate_id)?), true))
        }
        YIVACY_SESSION_OP_SELECT_CANDIDATE_DEFERRED => {
            let candidate_id = u32::try_from(op.arg).map_err(|_| invalid())?;
            let snapshot = session.select_candidate_deferred(candidate_id)?;
            let changed = snapshot.committed.is_some();
            Ok((Some(snapshot), changed))
        }
        _ => Err(invalid()),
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
    ffi_guard(|| {
        // SAFETY: `out_session` is checked by `write_boxed_out`; `engine` is validated below.
        unsafe {
            crate::write_boxed_out(out_session, || {
                if engine.is_null() {
                    return Err(YivacyError::new(ErrorCode::InvalidHandle));
                }
                let engine = &*engine;
                Ok(YivacySession {
                    inner: engine.inner.new_session(),
                })
            })
        }
    })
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
        if session.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        // SAFETY: `session` is non-null and uniquely borrowed for this call.
        let session = unsafe { &mut *session };
        // SAFETY: `utf8_text` is checked by `required_utf8_str`.
        let text = unsafe { required_utf8_str(utf8_text) }?;
        let left_context = match source {
            YIVACY_LEFT_CONTEXT_PROVIDED => LeftContext::Provided(text),
            YIVACY_LEFT_CONTEXT_HOST => LeftContext::Host(text),
            _ => return Err(YivacyError::new(ErrorCode::InvalidInput)),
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
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        // SAFETY: `out_json` is non-null and writable per contract.
        unsafe {
            clear_out(out_json);
        }
        if session.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        // SAFETY: `session` is non-null and valid per contract.
        let session = unsafe { &*session };
        let Some(tokens) = session.inner.candidate_token_path(candidate_id) else {
            return Ok(());
        };
        let bytes =
            serde_json::to_vec(tokens).map_err(|_| YivacyError::new(ErrorCode::Internal))?;
        // SAFETY: `out_json` remains valid and writable per contract.
        unsafe {
            write_optional_boxed_out(out_json, make_utf8_buffer(bytes));
        }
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
    ffi_guard(|| {
        // SAFETY: `out_snapshot` is checked by `write_boxed_out`; `session` is validated below.
        unsafe {
            crate::write_boxed_out(out_snapshot, || {
                if session.is_null() {
                    return Err(YivacyError::new(ErrorCode::InvalidHandle));
                }
                let include_candidates = parse_snapshot_flags(flags)?;
                let session = &*session;
                Ok(build_handle_snapshot(
                    &session.inner,
                    session.inner.snapshot(),
                    false,
                    include_candidates,
                ))
            })
        }
    })
}

/// Applies one foreground [`YivacySessionOp`] to `session` and optionally writes
/// the resulting [`YivacySnapshot`] into `out_snapshot`.
///
/// # Safety
///
/// `session` must be valid on its creator thread, `op` must be non-null and
/// point to a valid [`YivacySessionOp`], and `out_snapshot` must be null or
/// writable.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_session_apply(
    session: *mut YivacySession,
    op: *const YivacySessionOp,
    out_snapshot: *mut *mut YivacySnapshot,
) -> u32 {
    ffi_guard(|| {
        // SAFETY: Caller guarantees `out_snapshot` is null or writable.
        unsafe {
            clear_out(out_snapshot);
        }
        if session.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        if op.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        // SAFETY: `session` and `op` are non-null and valid per caller contract.
        let session = unsafe { &mut *session };
        // SAFETY: `op` is non-null and readable for this call.
        let op = unsafe { &*op };
        let include_candidates = parse_snapshot_flags(op.flags)?;
        // SAFETY: Forwarded from caller preconditions on `op.text`.
        let (snapshot, changed) = unsafe { apply_session_op(&mut session.inner, op) }?;
        if !out_snapshot.is_null() {
            let snap_ref = snapshot
                .as_deref()
                .unwrap_or_else(|| session.inner.snapshot());
            let projected =
                build_handle_snapshot(&session.inner, snap_ref, changed, include_candidates);
            // SAFETY: `out_snapshot` is non-null and writable per caller contract.
            unsafe {
                write_optional_boxed_out(out_snapshot, projected);
            }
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
        unsafe {
            clear_out(out_result_json);
        }
        if session.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        let action = parse_candidate_action(action, delta)?;
        // SAFETY: `session` is non-null and uniquely borrowed for this call.
        let session = unsafe { &mut *session };
        let outcome = session.inner.apply_candidate_action(candidate_id, action)?;
        if !out_result_json.is_null() {
            let bytes = serde_json::to_vec(&CandidateActionOutcomeJson {
                code: outcome.code,
                text: outcome.text,
                deleted_entries: outcome.deleted_entries,
            })
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?;
            // SAFETY: `out_result_json` is non-null and writable per contract.
            unsafe {
                write_optional_boxed_out(out_result_json, make_utf8_buffer(bytes));
            }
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
    ffi_guard(|| {
        // SAFETY: `out_query` is checked by `write_boxed_out`; `session` is validated below.
        unsafe {
            crate::write_boxed_out(out_query, || {
                if session.is_null() {
                    return Err(YivacyError::new(ErrorCode::InvalidHandle));
                }
                let session = &mut *session;
                let cancellation = Arc::new(AtomicBool::new(false));
                let query = session.inner.prepare_candidate_query(cancellation)?;
                Ok(YivacyCandidateQuery { inner: query })
            })
        }
    })
}

/// Signals cancellation on any active candidate query prepared by `session`.
///
/// # Safety
///
/// `session` must be null or a valid pointer returned by [`yivacy_session_new`].
#[unsafe(no_mangle)]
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
#[unsafe(no_mangle)]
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
            clear_out(out_result);
        }
        if query.is_null() {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        // SAFETY: `query` is uniquely owned and transferred into Rust for execution.
        let boxed = unsafe { Box::from_raw(query) };
        if let Some(result) = boxed.inner.run()? {
            // SAFETY: `out_result` is valid and writable.
            unsafe {
                write_optional_boxed_out(out_result, YivacyCandidateQueryResult { inner: result });
            }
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
/// `result` is always consumed (freed) by this call unless null. `session` must
/// be valid on its creator thread; `out_applied` and `out_snapshot` must be null
/// or writable.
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
            unsafe {
                *out_applied = false;
            }
        }
        // SAFETY: Caller guarantees `out_snapshot` is null or writable.
        unsafe {
            clear_out(out_snapshot);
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
        if let Some(snapshot) = session.inner.apply_candidate_query(boxed_result.inner)? {
            if !out_applied.is_null() {
                // SAFETY: `out_applied` is valid and writable.
                unsafe {
                    *out_applied = true;
                }
            }
            if !out_snapshot.is_null() {
                let projected = build_handle_snapshot(&session.inner, &snapshot, true, true);
                // SAFETY: `out_snapshot` is non-null and writable per caller contract.
                unsafe {
                    write_optional_boxed_out(out_snapshot, projected);
                }
            }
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
