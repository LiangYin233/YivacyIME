//! C-compatible snapshot projection with owned heap-backed UTF-8 buffers.

use crate::{
    YIVACY_CANDIDATE_ATTR_ABBREVIATION, YIVACY_CANDIDATE_ATTR_CORRECTION,
    YIVACY_CANDIDATE_ATTR_GRAM, YIVACY_CANDIDATE_ATTR_ONNX, YIVACY_CANDIDATE_ATTR_PINNED,
    YIVACY_CANDIDATE_ATTR_USER, YIVACY_CANDIDATE_SOURCE_DICTIONARY,
    YIVACY_CANDIDATE_SOURCE_FALLBACK, YIVACY_CANDIDATE_SOURCE_GENERATED,
    YIVACY_SNAPSHOT_STATUS_CANDIDATE_VISIBLE, YIVACY_SNAPSHOT_STATUS_COMPOSING,
    YIVACY_SNAPSHOT_STATUS_IDLE, YIVACY_TEARDOWN_CANCEL_COMPOSITION,
    YIVACY_TEARDOWN_COMMIT_PREEDIT,
};
use std::ffi::c_char;
use std::ptr::null;
use yivacy_engine::{CandidateAttribute, CandidateSource, Session, SnapshotStatus, TeardownPolicy};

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
    pub raw_code: *const c_char,
    pub locked_text_utf8_bytes: usize,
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
    _strings: Box<[u8]>,
    _candidates: Box<[YivacyCandidateView]>,
}

fn push_sanitized_cstr(arena: &mut Vec<u8>, value: &str) -> usize {
    let offset = arena.len();
    if value.as_bytes().contains(&0) {
        for &byte in value.as_bytes() {
            if byte != 0 {
                arena.push(byte);
            }
        }
    } else {
        arena.extend_from_slice(value.as_bytes());
    }
    arena.push(0);
    offset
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
    pub(crate) fn from_session(
        session: &Session,
        candidates_changed: bool,
        include_candidates: bool,
    ) -> Self {
        let snapshot = session.snapshot();
        let raw_code = session.raw_code();
        let locked_text_utf8_bytes = session.locked_text_utf8_bytes();
        let candidates_current = session.candidates_current();
        let teardown_policy = session.teardown_policy();
        let committed = snapshot.committed.as_ref();
        let projected_candidates = if include_candidates {
            snapshot.candidates.as_slice()
        } else {
            &[]
        };
        let mut total_bytes = snapshot.preedit.len() + 1 + raw_code.len() + 1;
        if let Some(c) = committed {
            total_bytes += c.text.len() + 1;
        }
        for candidate in projected_candidates {
            total_bytes += candidate.text.len() + 1 + candidate.code.len() + 1;
            if let Some(annotation) = candidate.annotation.as_deref() {
                total_bytes += annotation.len() + 1;
            }
        }
        let mut arena = Vec::with_capacity(total_bytes);
        let preedit_offset = push_sanitized_cstr(&mut arena, &snapshot.preedit);
        let raw_code_offset = push_sanitized_cstr(&mut arena, &raw_code);
        let cursor_utf8_bytes = utf16_to_utf8_offset(&snapshot.preedit, snapshot.cursor_utf16);
        let committed_offset = committed.map(|c| push_sanitized_cstr(&mut arena, &c.text));

        let mut candidate_offsets = Vec::with_capacity(projected_candidates.len());
        for candidate in projected_candidates {
            let text_offset = push_sanitized_cstr(&mut arena, &candidate.text);
            let code_offset = push_sanitized_cstr(&mut arena, &candidate.code);
            let annotation_offset = candidate
                .annotation
                .as_deref()
                .map(|value| push_sanitized_cstr(&mut arena, value));
            candidate_offsets.push((text_offset, code_offset, annotation_offset));
        }

        let strings = arena.into_boxed_slice();
        let base = strings.as_ptr();
        // SAFETY: Every recorded offset lies strictly inside `strings` (ending with a NUL byte),
        // and `Box<[u8]>` keeps the heap allocation at a stable address until drop.
        let ptr_at = |offset: usize| unsafe { base.add(offset).cast::<c_char>() };

        let committed_view = match (committed, committed_offset) {
            (Some(c), Some(offset)) => YivacyCommitView {
                has_commit: true,
                text: ptr_at(offset),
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

        let candidates: Box<[YivacyCandidateView]> = projected_candidates
            .iter()
            .zip(candidate_offsets)
            .map(
                |(candidate, (text_offset, code_offset, annotation_offset))| YivacyCandidateView {
                    id: candidate.id,
                    text: ptr_at(text_offset),
                    code: ptr_at(code_offset),
                    annotation: annotation_offset.map_or(null(), ptr_at),
                    consumed_code_len: candidate.consumed_code_len,
                    source: source_to_u32(candidate.source),
                    score_q16: candidate.score_q16,
                    attributes_mask: attributes_mask(&candidate.attributes),
                },
            )
            .collect();
        let candidates_ptr = if candidates.is_empty() {
            null()
        } else {
            candidates.as_ptr()
        };

        let view = YivacySnapshotView {
            preedit: ptr_at(preedit_offset),
            raw_code: ptr_at(raw_code_offset),
            locked_text_utf8_bytes,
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
            _strings: strings,
            _candidates: candidates,
        }
    }
}

crate::ffi_view!(
    /// Returns the read-only C view backed by `handle`, or null if `handle` is null.
    ///
    /// # Safety
    ///
    /// `handle` must be null or a valid pointer returned by a `yivacy_session_*` function.
    /// The returned pointer remains valid until `yivacy_snapshot_destroy(handle)` is called.
    yivacy_snapshot_view(YivacySnapshot) -> YivacySnapshotView
);

crate::ffi_destroy!(
    /// Destroys a [`YivacySnapshot`] handle.
    ///
    /// # Safety
    ///
    /// `handle` must be null or a unique pointer returned by a `yivacy_session_*` function.
    yivacy_snapshot_destroy(YivacySnapshot)
);
