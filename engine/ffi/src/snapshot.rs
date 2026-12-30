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
use std::cell::RefCell;
use std::ffi::c_char;
use std::ptr::null;
use std::sync::Arc;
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
    _candidates: Option<Arc<CandidateBlock>>,
}

// The zero-filled block includes a terminator for every string.
fn write_cstr(remaining: &mut &mut [u8], value: &str) -> *const c_char {
    let slot = remaining
        .split_off_mut(..value.len() + 1)
        .expect("snapshot size includes every string and terminator");
    if value.as_bytes().contains(&0) {
        for (dst, byte) in slot.iter_mut().zip(value.bytes().filter(|&b| b != 0)) {
            *dst = byte;
        }
    } else {
        slot[..value.len()].copy_from_slice(value.as_bytes());
    }
    slot.as_ptr().cast()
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

// Only the owner thread accesses the cache. A snapshot can outlive the session.
#[derive(Default)]
pub(crate) struct CandidateCache(RefCell<Option<Arc<CandidateBlock>>>);

struct CandidateBlock {
    generation: u64,
    rows: Box<[YivacyCandidateView]>,
    _strings: Box<[u8]>,
}

// SAFETY: All non-null pointers in rows refer to this block's immutable,
// fixed-address string allocation. No mutable access escapes construction.
unsafe impl Send for CandidateBlock {}
// SAFETY: Concurrent snapshots only read rows and their backing strings.
unsafe impl Sync for CandidateBlock {}

impl CandidateCache {
    fn project(&self, snapshot: &yivacy_engine::Snapshot) -> Arc<CandidateBlock> {
        let mut cached = self.0.borrow_mut();
        if let Some(block) = cached
            .as_ref()
            .filter(|b| b.generation == snapshot.generation)
        {
            return Arc::clone(block);
        }
        let projected_candidates = &snapshot.candidates;
        let mut total_bytes = 0;
        for candidate in projected_candidates {
            total_bytes += candidate.text.len() + 1 + candidate.code.len() + 1;
            if let Some(annotation) = candidate.annotation.as_deref() {
                total_bytes += annotation.len() + 1;
            }
        }
        let mut strings = vec![0; total_bytes].into_boxed_slice();
        let mut remaining = strings.as_mut();
        let mut store = |value: &str| write_cstr(&mut remaining, value);
        let candidates: Box<[YivacyCandidateView]> = projected_candidates
            .iter()
            .map(|candidate| YivacyCandidateView {
                id: candidate.id,
                text: store(&candidate.text),
                code: store(&candidate.code),
                annotation: candidate.annotation.as_deref().map_or(null(), &mut store),
                consumed_code_len: candidate.consumed_code_len,
                source: source_to_u32(candidate.source),
                score_q16: candidate.score_q16,
                attributes_mask: attributes_mask(&candidate.attributes),
            })
            .collect();
        let block = Arc::new(CandidateBlock {
            generation: snapshot.generation,
            rows: candidates,
            _strings: strings,
        });
        *cached = Some(Arc::clone(&block));
        block
    }
}

impl YivacySnapshot {
    /// A portable update only displays current rows. An old batch can still
    /// back a legacy snapshot while its replacement runs on another thread.
    pub(crate) fn for_update(
        session: &Session,
        cache: &CandidateCache,
        changed: bool,
        include: bool,
    ) -> Self {
        let current = session.candidates_current();
        let mut snapshot = Self::from_session(session, cache, changed, include && current);
        if !current && snapshot.view.status != YIVACY_SNAPSHOT_STATUS_IDLE {
            snapshot.view.status = YIVACY_SNAPSHOT_STATUS_COMPOSING;
            snapshot.view.candidates_changed |= !session.snapshot().candidates.is_empty();
        }
        snapshot
    }

    pub(crate) fn from_session(
        session: &Session,
        cache: &CandidateCache,
        candidates_changed: bool,
        include_candidates: bool,
    ) -> Self {
        let snapshot = session.snapshot();
        let locked_text_utf8_bytes = session.locked_text_utf8_bytes();
        // Without a locked prefix, preedit already contains the full input code.
        let raw_code = (locked_text_utf8_bytes != 0).then(|| session.raw_code());
        let candidates_current = session.candidates_current();
        let teardown_policy = session.teardown_policy();
        let committed = snapshot.committed.as_ref();
        let candidates = if snapshot.candidates.is_empty() {
            cache.0.borrow_mut().take();
            None
        } else {
            include_candidates.then(|| cache.project(snapshot))
        };
        let mut total_bytes = snapshot.preedit.len() + 1;
        if let Some(code) = &raw_code {
            total_bytes += code.len() + 1;
        }
        if let Some(c) = committed {
            total_bytes += c.text.len() + 1;
        }
        let mut strings = vec![0; total_bytes].into_boxed_slice();
        let mut remaining = strings.as_mut();
        let mut store = |value: &str| write_cstr(&mut remaining, value);
        let preedit = store(&snapshot.preedit);
        let raw_code = raw_code.as_deref().map_or(preedit, &mut store);
        let committed_view = match committed {
            Some(c) => YivacyCommitView {
                has_commit: true,
                text: store(&c.text),
                source: source_to_u32(c.source),
                candidate_id: c.candidate_id,
            },
            None => YivacyCommitView {
                has_commit: false,
                text: null(),
                source: YIVACY_CANDIDATE_SOURCE_DICTIONARY,
                candidate_id: 0,
            },
        };

        let view = YivacySnapshotView {
            preedit,
            raw_code,
            locked_text_utf8_bytes,
            cursor_utf8_bytes: utf16_to_utf8_offset(&snapshot.preedit, snapshot.cursor_utf16),
            cursor_utf16: snapshot.cursor_utf16,
            status: status_to_u32(snapshot.status),
            generation: snapshot.generation,
            candidates_current,
            candidates_changed,
            teardown_policy: teardown_to_u32(teardown_policy),
            candidates: candidates
                .as_ref()
                .map_or(null(), |block| block.rows.as_ptr()),
            candidate_count: candidates.as_ref().map_or(0, |block| block.rows.len()),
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

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(snapshot);
}
