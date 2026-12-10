//! C-compatible snapshot projection with owned heap-backed UTF-8 buffers.

use crate::{
    destroy_boxed, YIVACY_CANDIDATE_ATTR_ABBREVIATION, YIVACY_CANDIDATE_ATTR_CORRECTION,
    YIVACY_CANDIDATE_ATTR_GRAM, YIVACY_CANDIDATE_ATTR_ONNX, YIVACY_CANDIDATE_ATTR_PINNED,
    YIVACY_CANDIDATE_ATTR_USER, YIVACY_CANDIDATE_SOURCE_DICTIONARY,
    YIVACY_CANDIDATE_SOURCE_FALLBACK, YIVACY_CANDIDATE_SOURCE_GENERATED,
    YIVACY_SNAPSHOT_STATUS_CANDIDATE_VISIBLE, YIVACY_SNAPSHOT_STATUS_COMPOSING,
    YIVACY_SNAPSHOT_STATUS_IDLE, YIVACY_TEARDOWN_CANCEL_COMPOSITION,
    YIVACY_TEARDOWN_COMMIT_PREEDIT,
};
use std::ffi::{c_char, CString};
use std::ptr::null;
use yivacy_engine::{
    CandidateAttribute, CandidateSource, CommitResult, Snapshot, SnapshotStatus, TeardownPolicy,
};

/// C-compatible projection of one candidate row.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct YivacyCandidateView {
    pub id: u32,
    pub text: *const c_char,
    pub code: *const c_char,
    pub annotation: *const c_char,
    pub consumed_code_len: u16,
    pub source: u32,
    pub score_q16: i32,
    pub attributes_mask: u32,
}

/// C-compatible projection of an optional commit emitted by a session action.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct YivacyCommitView {
    pub has_commit: bool,
    pub text: *const c_char,
    pub source: u32,
    pub candidate_id: u32,
}

/// C-compatible projection of one immutable session snapshot.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct YivacySnapshotView {
    pub preedit: *const c_char,
    pub cursor_utf8_bytes: usize,
    pub cursor_utf16: u32,
    pub status: u32,
    pub generation: u64,
    pub candidates_current: bool,
    pub candidates_changed: bool,
    pub teardown_policy: u32,
    pub candidates: *const YivacyCandidateView,
    pub candidate_count: usize,
    pub committed: YivacyCommitView,
}

/// Opaque snapshot handle keeping all string and array buffers alive until destroyed.
pub struct YivacySnapshot {
    view: YivacySnapshotView,
    _preedit: CString,
    _committed_text: Option<CString>,
    _candidate_strings: Box<[(CString, CString, Option<CString>)]>,
    _candidates: Box<[YivacyCandidateView]>,
}

pub(crate) fn to_cstring_lossy(value: &str) -> CString {
    match CString::new(value) {
        Ok(cstr) => cstr,
        Err(_) => {
            let sanitized: String = value.chars().filter(|&ch| ch != '\0').collect();
            CString::new(sanitized).unwrap_or_default()
        }
    }
}

/// Converts a UTF-16 code-unit offset inside `text` to a UTF-8 byte offset.
pub(crate) fn utf16_to_utf8_offset(text: &str, cursor_utf16: u32) -> usize {
    let target = cursor_utf16 as usize;
    let mut utf16_pos = 0usize;
    for (byte_idx, ch) in text.char_indices() {
        if utf16_pos >= target {
            return byte_idx;
        }
        utf16_pos += ch.len_utf16();
    }
    text.len()
}

fn source_to_u32(source: CandidateSource) -> u32 {
    match source {
        CandidateSource::Dictionary => YIVACY_CANDIDATE_SOURCE_DICTIONARY,
        CandidateSource::Fallback => YIVACY_CANDIDATE_SOURCE_FALLBACK,
        CandidateSource::Generated => YIVACY_CANDIDATE_SOURCE_GENERATED,
    }
}

fn status_to_u32(status: SnapshotStatus) -> u32 {
    match status {
        SnapshotStatus::Idle => YIVACY_SNAPSHOT_STATUS_IDLE,
        SnapshotStatus::Composing => YIVACY_SNAPSHOT_STATUS_COMPOSING,
        SnapshotStatus::CandidateVisible => YIVACY_SNAPSHOT_STATUS_CANDIDATE_VISIBLE,
    }
}

fn teardown_to_u32(policy: TeardownPolicy) -> u32 {
    match policy {
        TeardownPolicy::CommitPreedit => YIVACY_TEARDOWN_COMMIT_PREEDIT,
        TeardownPolicy::CancelComposition => YIVACY_TEARDOWN_CANCEL_COMPOSITION,
    }
}

fn attributes_mask(attributes: &[CandidateAttribute]) -> u32 {
    let mut mask = 0u32;
    for attribute in attributes {
        let bit = match attribute {
            CandidateAttribute::Abbreviation => YIVACY_CANDIDATE_ATTR_ABBREVIATION,
            CandidateAttribute::Gram => YIVACY_CANDIDATE_ATTR_GRAM,
            CandidateAttribute::Onnx => YIVACY_CANDIDATE_ATTR_ONNX,
            CandidateAttribute::User => YIVACY_CANDIDATE_ATTR_USER,
            CandidateAttribute::Correction => YIVACY_CANDIDATE_ATTR_CORRECTION,
            CandidateAttribute::Pinned => YIVACY_CANDIDATE_ATTR_PINNED,
        };
        mask |= bit;
    }
    mask
}

impl YivacySnapshot {
    pub(crate) fn from_engine(
        snapshot: &Snapshot,
        committed: Option<&CommitResult>,
        candidates_current: bool,
        candidates_changed: bool,
        teardown_policy: TeardownPolicy,
    ) -> Self {
        let preedit_cstr = to_cstring_lossy(&snapshot.preedit);
        let preedit_ptr = preedit_cstr.as_ptr();
        let cursor_utf8_bytes = utf16_to_utf8_offset(&snapshot.preedit, snapshot.cursor_utf16);

        let committed_cstr = committed.map(|c| to_cstring_lossy(&c.text));
        let committed_view = match (committed, committed_cstr.as_ref()) {
            (Some(c), Some(cstr)) => YivacyCommitView {
                has_commit: true,
                text: cstr.as_ptr(),
                source: source_to_u32(c.source),
                candidate_id: c.candidate_id,
            },
            _ => YivacyCommitView {
                has_commit: false,
                text: null(),
                source: YIVACY_CANDIDATE_SOURCE_DICTIONARY,
                candidate_id: 0,
            },
        };

        let mut candidate_strings = Vec::with_capacity(snapshot.candidates.len());
        let mut candidate_views = Vec::with_capacity(snapshot.candidates.len());
        for candidate in &snapshot.candidates {
            let text_cstr = to_cstring_lossy(&candidate.text);
            let code_cstr = to_cstring_lossy(&candidate.code);
            let annotation_cstr = candidate.annotation.as_deref().map(to_cstring_lossy);

            let text_ptr = text_cstr.as_ptr();
            let code_ptr = code_cstr.as_ptr();
            let annotation_ptr = annotation_cstr.as_ref().map_or(null(), |c| c.as_ptr());

            candidate_views.push(YivacyCandidateView {
                id: candidate.id,
                text: text_ptr,
                code: code_ptr,
                annotation: annotation_ptr,
                consumed_code_len: candidate.consumed_code_len,
                source: source_to_u32(candidate.source),
                score_q16: candidate.score_q16,
                attributes_mask: attributes_mask(&candidate.attributes),
            });
            candidate_strings.push((text_cstr, code_cstr, annotation_cstr));
        }

        // SAFETY: `Box<[T]>` and `CString` keep heap allocations at stable addresses
        // until `YivacySnapshot` is dropped, and none of the backing buffers are mutated
        // after construction.
        let candidate_strings = candidate_strings.into_boxed_slice();
        let candidates = candidate_views.into_boxed_slice();
        let candidates_ptr = if candidates.is_empty() {
            null()
        } else {
            candidates.as_ptr()
        };

        let view = YivacySnapshotView {
            preedit: preedit_ptr,
            cursor_utf8_bytes,
            cursor_utf16: snapshot.cursor_utf16,
            status: status_to_u32(snapshot.status),
            generation: snapshot.generation,
            candidates_current,
            candidates_changed,
            teardown_policy: teardown_to_u32(teardown_policy),
            candidates: candidates_ptr,
            candidate_count: candidates.len(),
            committed: committed_view,
        };

        Self {
            view,
            _preedit: preedit_cstr,
            _committed_text: committed_cstr,
            _candidate_strings: candidate_strings,
            _candidates: candidates,
        }
    }
}

/// Returns the read-only C view backed by `snapshot`, or null if `snapshot` is null.
///
/// # Safety
///
/// `snapshot` must be null or a valid pointer returned by a `yivacy_session_*` function.
/// The returned pointer remains valid until `yivacy_snapshot_destroy(snapshot)` is called.
#[no_mangle]
pub unsafe extern "C" fn yivacy_snapshot_view(
    snapshot: *const YivacySnapshot,
) -> *const YivacySnapshotView {
    if snapshot.is_null() {
        return null();
    }
    // SAFETY: `snapshot` is non-null and valid for the duration of the call.
    let snapshot = unsafe { &*snapshot };
    &snapshot.view as *const YivacySnapshotView
}

/// Destroys a [`YivacySnapshot`] handle.
///
/// # Safety
///
/// `snapshot` must be null or a unique pointer returned by a `yivacy_session_*` function.
#[no_mangle]
pub unsafe extern "C" fn yivacy_snapshot_destroy(snapshot: *mut YivacySnapshot) {
    // SAFETY: Caller passes null or a unique handle returned by a session function.
    unsafe {
        destroy_boxed(snapshot);
    }
}
