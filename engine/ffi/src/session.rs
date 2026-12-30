//! Thread-pinned session editing, selection, candidate actions, and cancellable queries.

use crate::buffer::{YivacyBuffer, make_utf8_buffer};
use crate::engine::YivacyEngine;
use crate::snapshot::{CandidateCache, YivacySnapshot};
use crate::{
    INVALID_HANDLE, INVALID_INPUT, YIVACY_CANDIDATE_ACTION_ADJUST_COUNT,
    YIVACY_CANDIDATE_ACTION_BLOCK, YIVACY_CANDIDATE_ACTION_DELETE_USER_ENTRY,
    YIVACY_CANDIDATE_ACTION_PIN, YIVACY_LEFT_CONTEXT_HOST, YIVACY_LEFT_CONTEXT_PROVIDED,
    YIVACY_SESSION_CAP_ALL, YIVACY_SESSION_CAP_CONTEXT, YIVACY_SESSION_CAP_LEARNING,
    YIVACY_SESSION_CAP_PREDICTION, YIVACY_SESSION_OP_BREAK_CONTEXT, YIVACY_SESSION_OP_CANCEL,
    YIVACY_SESSION_OP_COMMIT, YIVACY_SESSION_OP_COMMIT_CANDIDATE, YIVACY_SESSION_OP_COMMIT_TEXT,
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
    LeftContext, Session, SessionCapabilities, YivacyError,
};

/// Opaque handle owning a single-thread-pinned [`Session`].
pub struct YivacySession {
    pub(crate) inner: Session,
    cache: CandidateCache,
    tokens: Vec<YivacyTokenView>,
    readings: Vec<YivacyStr>,
    preview: String,
}

impl Drop for YivacySession {
    fn drop(&mut self) {
        self.inner.cancel_candidate_query();
    }
}

/// Opaque handle owning an isolated off-thread [`CandidateQuery`].
pub struct YivacyCandidateQuery {
    inner: CandidateQuery,
}

/// Opaque handle owning a completed [`CandidateQueryResult`].
pub struct YivacyCandidateQueryResult {
    inner: CandidateQueryResult,
}

/// Borrowed UTF-8 bytes, without a terminator.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct YivacyStr {
    pub data: *const c_char,
    pub len: usize,
}

impl From<&str> for YivacyStr {
    fn from(text: &str) -> Self {
        Self {
            data: text.as_ptr().cast(),
            len: text.len(),
        }
    }
}

#[repr(C)]
pub struct YivacyTokenView {
    pub code: YivacyStr,
    pub text: YivacyStr,
    pub reading: *const YivacyStr,
    pub reading_count: usize,
}

#[repr(C)]
#[derive(Default)]
pub struct YivacyTokenPathView {
    pub tokens: *const YivacyTokenView,
    pub count: usize,
}

#[repr(C)]
#[derive(Default)]
pub struct YivacyKeyEvent {
    pub key: u32,
    pub generation: u64,
    pub page_start: u32,
    pub page_len: u16,
    pub selected_index: u16,
}

#[repr(C)]
#[derive(Default)]
pub struct YivacyUpdate {
    pub snapshot: *mut YivacySnapshot,
    pub query: *mut YivacyCandidateQuery,
    pub consumed: bool,
    pub allow_punctuation: bool,
}

impl YivacySession {
    fn project(&self, changed: bool, include: bool) -> YivacySnapshot {
        YivacySnapshot::from_session(&self.inner, &self.cache, changed, include)
    }

    fn prepare_query(&mut self) -> Result<YivacyCandidateQuery, YivacyError> {
        let inner = self
            .inner
            .prepare_candidate_query(Arc::new(AtomicBool::new(false)))?;
        Ok(YivacyCandidateQuery { inner })
    }

    fn update(
        &mut self,
        mut changed: bool,
        include: bool,
        asynchronous: bool,
    ) -> Result<YivacyUpdate, YivacyError> {
        let mut query = None;
        if self.inner.composing_with_stale_candidates() {
            if asynchronous {
                if !self.inner.candidate_query_pending() {
                    query = Some(Box::new(self.prepare_query()?));
                }
            } else {
                self.inner.refresh_candidates()?;
                changed = true;
            }
        }
        let snapshot = YivacySnapshot::for_update(&self.inner, &self.cache, changed, include);
        Ok(YivacyUpdate {
            snapshot: Box::into_raw(Box::new(snapshot)),
            query: query.map_or(std::ptr::null_mut(), Box::into_raw),
            consumed: true,
            allow_punctuation: false,
        })
    }
}

// SAFETY: The caller supplies an exclusive live session and a disjoint writable output.
unsafe fn session_out<T: Default>(
    session: *mut YivacySession,
    out: *mut T,
    build: impl FnOnce(&mut YivacySession) -> Result<T, YivacyError>,
) -> u32 {
    ffi_guard(|| {
        if out.is_null() {
            return Err(INVALID_INPUT);
        }
        // SAFETY: Non-null output is writable, including on failure.
        unsafe { out.write(T::default()) };
        // SAFETY: The caller owns the session for the duration of this call.
        let session = unsafe { session.as_mut() }.ok_or(INVALID_HANDLE)?;
        session.inner.ensure_owner_thread()?;
        let value = build(session)?;
        // SAFETY: Output is still writable.
        unsafe { out.write(value) };
        Ok(())
    })
}

/// Borrows a token path until the next mutable session call or destruction.
///
/// # Safety
/// Supply an exclusive session and a disjoint writable output.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_session_candidate_token_path(
    session: *mut YivacySession,
    candidate_id: u32,
    out: *mut YivacyTokenPathView,
) -> u32 {
    // SAFETY: Forwarding the session and output contract.
    unsafe {
        session_out(session, out, |session| {
            let Some(path) = session
                .inner
                .candidate_token_path(candidate_id)
                .filter(|path| !path.is_empty())
            else {
                return Ok(YivacyTokenPathView::default());
            };
            let readings = &mut session.readings;
            readings.clear();
            readings.extend(
                path.iter()
                    .flat_map(|token| token.reading.iter())
                    .map(|s| YivacyStr::from(s.as_str())),
            );
            // Finish growing the array before publishing any pointers into it.
            let mut rest = readings.as_slice();
            session.tokens.clear();
            session.tokens.extend(path.iter().map(|token| {
                let (reading, tail) = rest.split_at(token.reading.len());
                rest = tail;
                YivacyTokenView {
                    code: token.code.as_str().into(),
                    text: token.text.as_str().into(),
                    reading: if reading.is_empty() {
                        std::ptr::null()
                    } else {
                        reading.as_ptr()
                    },
                    reading_count: reading.len(),
                }
            }));
            Ok(YivacyTokenPathView {
                tokens: session.tokens.as_ptr(),
                count: path.len(),
            })
        })
    }
}

/// Borrows interruption text until the next mutable session call or destruction.
///
/// # Safety
/// Supply an exclusive session and a disjoint writable output.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_session_interrupt_preview(
    session: *mut YivacySession,
    policy: u32,
    out: *mut YivacyStr,
) -> u32 {
    // SAFETY: Forwarding the session and output contract.
    unsafe {
        session_out(session, out, |session| {
            let first = match policy {
                crate::YIVACY_INTERRUPT_RAW => false,
                crate::YIVACY_INTERRUPT_FIRST => true,
                _ => return Err(INVALID_INPUT),
            };
            session.preview = session.inner.interrupt_preview(first)?;
            Ok(session.preview.as_str().into())
        })
    }
}

fn asynchronous(mode: u32) -> Result<bool, YivacyError> {
    match mode {
        crate::YIVACY_QUERY_SYNC => Ok(false),
        crate::YIVACY_QUERY_ASYNC => Ok(true),
        _ => Err(INVALID_INPUT),
    }
}

/// Applies an operation and resolves any necessary query inline or returns it.
///
/// # Safety
/// Same inputs as yivacy_session_apply, with disjoint writable output.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_session_update(
    session: *mut YivacySession,
    op: *const YivacySessionOp,
    mode: u32,
    out: *mut YivacyUpdate,
) -> u32 {
    // SAFETY: Inputs and output are valid and disjoint per caller contract.
    unsafe {
        session_out(session, out, |session| {
            let op = op.as_ref().ok_or(INVALID_INPUT)?;
            let asynchronous = asynchronous(mode)?;
            let include = parse_snapshot_flags(op.flags)?;
            let changed = match op.kind {
                YIVACY_SESSION_OP_REFRESH_CANDIDATES if asynchronous => {
                    session.inner.defer_candidate_refresh()?;
                    true
                }
                _ => apply_session_op(&mut session.inner, op)?,
            };
            // Context-only operations must never replay a previous commit.
            if matches!(
                op.kind,
                YIVACY_SESSION_OP_BREAK_CONTEXT | YIVACY_SESSION_OP_REFRESH_CANDIDATES
            ) && session.inner.snapshot().preedit.is_empty()
            {
                return Ok(YivacyUpdate {
                    consumed: true,
                    ..Default::default()
                });
            }
            session.update(changed, include, asynchronous)
        })
    }
}

/// Routes a logical key-down with an optional page selection.
///
/// # Safety
/// Supply an exclusive session, readable event and disjoint writable output.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_session_route_key(
    session: *mut YivacySession,
    event: *const YivacyKeyEvent,
    mode: u32,
    out: *mut YivacyUpdate,
) -> u32 {
    use yivacy_engine::{KeyCandidateViewport, KeyDisposition, LogicalKey};
    // SAFETY: Inputs and output are valid and disjoint per caller contract.
    unsafe {
        session_out(session, out, |session| {
            let asynchronous = asynchronous(mode)?;
            let event = event.as_ref().ok_or(INVALID_INPUT)?;
            let key = match event.key {
                crate::YIVACY_KEY_BACKSPACE => LogicalKey::Backspace,
                crate::YIVACY_KEY_DELETE => LogicalKey::Delete,
                crate::YIVACY_KEY_LEFT => LogicalKey::Left,
                crate::YIVACY_KEY_RIGHT => LogicalKey::Right,
                crate::YIVACY_KEY_HOME => LogicalKey::Home,
                crate::YIVACY_KEY_END => LogicalKey::End,
                crate::YIVACY_KEY_ESCAPE => LogicalKey::Escape,
                crate::YIVACY_KEY_ENTER => LogicalKey::Enter,
                scalar => LogicalKey::Character(char::from_u32(scalar).ok_or(INVALID_INPUT)?),
            };
            let viewport = (event.page_len != 0).then_some(KeyCandidateViewport {
                generation: event.generation,
                page_start: event.page_start,
                page_len: event.page_len,
                selected_index: Some(u32::from(event.selected_index)),
            });
            let decision = session.inner.route_logical_key(key, viewport)?;
            let mut update = if decision.snapshot.is_some() {
                session.update(decision.candidates_changed, true, asynchronous)?
            } else {
                YivacyUpdate::default()
            };
            update.consumed = decision.disposition == KeyDisposition::Consume;
            update.allow_punctuation = !update.consumed && session.inner.allows_punctuation(key);
            Ok(update)
        })
    }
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
    let action = match op.kind {
        YIVACY_SESSION_OP_EDIT_CHAR => {
            let scalar = u32::try_from(op.arg).map_err(|_| INVALID_INPUT)?;
            Action::Key(KeyStroke::text(
                char::from_u32(scalar).ok_or(INVALID_INPUT)?,
            ))
        }
        YIVACY_SESSION_OP_EDIT_INSERT_TEXT | YIVACY_SESSION_OP_COMMIT_TEXT => {
            // SAFETY: Both text operations require a valid string.
            let text = unsafe { required_utf8_str(op.text) }?.to_owned();
            if op.kind == YIVACY_SESSION_OP_COMMIT_TEXT {
                session.handle(Action::CommitText(text))?;
                return Ok(true);
            }
            Action::InsertText(text)
        }
        YIVACY_SESSION_OP_EDIT_BACKSPACE => Action::Backspace,
        YIVACY_SESSION_OP_EDIT_DELETE => Action::Delete,
        YIVACY_SESSION_OP_EDIT_MOVE_CURSOR => Action::MoveCursor {
            delta: i32::try_from(op.arg).map_err(|_| INVALID_INPUT)?,
        },
        YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO
        | crate::YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO_CHAR => {
            if op.arg < 0 {
                return Err(INVALID_INPUT);
            }
            let offset = usize::try_from(op.arg).unwrap_or(usize::MAX);
            let edit = if op.kind == YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO {
                session.set_cursor_utf8_bytes(offset)?
            } else {
                session.set_cursor_chars(offset)?
            };
            return Ok(edit.candidates_changed);
        }
        YIVACY_SESSION_OP_BREAK_CONTEXT => {
            session.break_context()?;
            return Ok(false);
        }
        YIVACY_SESSION_OP_CANCEL | YIVACY_SESSION_OP_RESET => {
            let had_candidates = !session.snapshot().candidates.is_empty();
            let action = if op.kind == YIVACY_SESSION_OP_CANCEL {
                Action::Cancel
            } else {
                Action::Reset
            };
            session.handle(action)?;
            return Ok(had_candidates);
        }
        YIVACY_SESSION_OP_REFRESH_CANDIDATES => {
            session.refresh_candidates()?;
            return Ok(true);
        }
        crate::YIVACY_SESSION_OP_COMMIT_CURRENT => {
            let generation = session.snapshot().generation;
            return Ok(session.commit_current()?.generation != generation);
        }
        YIVACY_SESSION_OP_COMMIT => {
            session.handle(Action::Commit)?;
            return Ok(true);
        }
        YIVACY_SESSION_OP_COMMIT_CANDIDATE => {
            let candidate_id = u32::try_from(op.arg).map_err(|_| INVALID_INPUT)?;
            session.commit_candidate(candidate_id)?;
            return Ok(true);
        }
        YIVACY_SESSION_OP_SELECT_CANDIDATE_DEFERRED => {
            let candidate_id = u32::try_from(op.arg).map_err(|_| INVALID_INPUT)?;
            // Partial selection clears the previous list without committing text.
            let generation = session.snapshot().generation;
            return Ok(session.select_candidate_deferred(candidate_id)?.generation != generation);
        }
        _ => return Err(INVALID_INPUT),
    };
    Ok(session.edit(action)?.candidates_changed)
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
                cache: CandidateCache::default(),
                tokens: Vec::new(),
                readings: Vec::new(),
                preview: String::new(),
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

/// Set the enabled session capabilities as a bitmask. Context or learning
/// changes discard obsolete candidate results without losing active preedit.
/// Unknown bits are rejected. Sessions initially use YIVACY_SESSION_CAP_ALL.
///
/// # Safety
/// `session` must be a valid handle pinned to the current thread.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn yivacy_session_set_capabilities(
    session: *mut YivacySession,
    flags: u32,
) -> u32 {
    ffi_guard(|| {
        if flags & !YIVACY_SESSION_CAP_ALL != 0 {
            return Err(INVALID_INPUT);
        }
        // SAFETY: Non-null session is uniquely borrowed for this call.
        let session = unsafe { session.as_mut() }.ok_or(INVALID_HANDLE)?;
        if session.inner.set_capabilities(SessionCapabilities {
            context: flags & YIVACY_SESSION_CAP_CONTEXT != 0,
            learning: flags & YIVACY_SESSION_CAP_LEARNING != 0,
            prediction: flags & YIVACY_SESSION_CAP_PREDICTION != 0,
        })? {
            session.cache = CandidateCache::default();
            session.tokens.clear();
            session.readings.clear();
            session.preview.clear();
        }
        Ok(())
    })
}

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
        session.inner.ensure_owner_thread()?;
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
            session.inner.ensure_owner_thread()?;
            let include_candidates = parse_snapshot_flags(flags)?;
            Ok(session.project(false, include_candidates))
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
            let projected = session.project(changed, include_candidates);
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
            session.prepare_query()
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
        session.inner.ensure_owner_thread()?;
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
            let projected = session.project(true, true);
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
