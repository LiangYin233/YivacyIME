//! Cross-keystroke prefix beam snapshots and the caches they share.
//!
//! A snapshot is the part of one decode that the next keystroke can reuse: the
//! finalized per-position beams, the arena prefix they point into, and the
//! identity of every input that produced them. Anything that changes an
//! identity invalidates the snapshot from that position on.

use super::learned::BeamEdge;
use super::path::{PartialPath, PathArena};
use super::{BeamDecodeEnv, BeamSearchSettings, StartDiversification};
use crate::analysis::{SegmentEdge, SegmentationAnalysis};
use crate::scoring::PreparedEntryCache;
use std::sync::{Arc, Mutex};
use yivacy_lm::{OctagramContextCache, OctagramModel};
use yivacy_types::{LearnedWord, LearningToken};

pub(super) fn learned_bucket_word_ptrs(
    learned_bucket: Option<&Arc<[&LearnedWord]>>,
) -> Option<Vec<usize>> {
    learned_bucket.map(|bucket| {
        bucket
            .iter()
            .map(|&word| std::ptr::from_ref(word) as usize)
            .collect()
    })
}

#[derive(Clone)]
pub(super) struct BeamPrefixSnapshot {
    pub(super) dictionary_owner_id: u64,
    pub(super) octagram_owner_id: Option<u64>,
    pub(super) user_context_owner_id: Option<u64>,
    pub(super) initial_context: Vec<LearningToken>,
    pub(super) octagram_context: String,
    pub(super) user_context_word: Option<String>,
    pub(super) search: BeamSearchSettings,
    pub(super) full_spelling_coverage: bool,
    pub(super) max_correction_edits: u8,
    pub(super) start_beam_width: usize,
    pub(super) start_positions: Vec<bool>,
    pub(super) prev_code_len: usize,
    pub(super) can_reach_end: Vec<bool>,
    pub(super) edges_by_start: Vec<Vec<SegmentEdge>>,
    pub(super) learned_words_by_start: Vec<Vec<Option<Vec<usize>>>>,
    pub(super) finalized_beams: Vec<Vec<PartialPath>>,
    pub(super) arena_len_before_pos: Vec<usize>,
    pub(super) word_pool_len_before_pos: Vec<usize>,
    pub(super) arena: PathArena,
}

/// Reusable dual-slot prefix beam state and cross-keystroke Octagram/bucket caches.
#[derive(Clone)]
pub struct BeamPrefixCache {
    pub(super) octagram_owner_id: Option<u64>,
    pub(super) octagram_contexts: Arc<Mutex<OctagramContextCache>>,
    pub(super) prepared_entries: Arc<Mutex<PreparedEntryCache>>,
    pub(super) slots: [Option<Arc<BeamPrefixSnapshot>>; 2],
}

pub(super) fn octagram_identity(octagram: Option<&OctagramModel>) -> Option<u64> {
    octagram.map(OctagramModel::owner_id)
}

pub(super) fn user_context_identity(
    user_context: Option<&dyn yivacy_types::ContextScoreSnapshot>,
) -> Option<u64> {
    user_context.map(yivacy_types::ContextScoreSnapshot::owner_id)
}

pub(super) fn compute_reusable_horizon(
    previous: Option<&BeamPrefixSnapshot>,
    env: BeamDecodeEnv<'_, '_, '_>,
    analysis: &SegmentationAnalysis,
    search: BeamSearchSettings,
    start: &StartDiversification,
    edges_by_start: &[Vec<BeamEdge<'_>>],
    can_reach_end: &[bool],
) -> usize {
    let Some(prev) = previous else {
        return 0;
    };
    if prev.dictionary_owner_id != env.dictionary.owner_id()
        || prev.octagram_owner_id != octagram_identity(env.scoring.octagram)
        || prev.user_context_owner_id != user_context_identity(env.scoring.user_context)
        || prev.initial_context != env.scoring.initial_context
        || prev.octagram_context != env.scoring.octagram_context
        || prev.user_context_word.as_deref() != env.scoring.user_context_word
        || prev.search != search
        || prev.full_spelling_coverage != analysis.full_spelling_coverage
        || prev.max_correction_edits != analysis.max_sentence_correction_edits
        || prev.start_beam_width != start.beam_width
    {
        return 0;
    }
    let code_len = edges_by_start.len();
    let limit = code_len.min(prev.prev_code_len);
    let mut horizon = 0;
    for (pos, curr_edges) in edges_by_start.iter().enumerate().take(limit) {
        if prev.start_positions[pos] != start.positions[pos]
            || prev.can_reach_end[pos] != can_reach_end[pos]
        {
            break;
        }
        let prev_edges = &prev.edges_by_start[pos];
        let prev_learned = &prev.learned_words_by_start[pos];
        if prev_edges.len() != curr_edges.len()
            || prev_edges
                .iter()
                .zip(curr_edges.iter())
                .zip(prev_learned.iter())
                .any(|((left, right), prev_words)| {
                    left != &right.edge
                        || match (prev_words, &right.learned_bucket) {
                            (Some(saved), Some(bucket)) => saved
                                .iter()
                                .copied()
                                .ne(bucket.iter().map(|&word| std::ptr::from_ref(word) as usize)),
                            (None, None) => false,
                            _ => true,
                        }
                })
        {
            break;
        }
        if prev_edges.iter().any(|edge| edge.end >= prev.prev_code_len)
            || curr_edges.iter().any(|edge| edge.edge.end >= code_len)
        {
            break;
        }
        horizon = pos + 1;
    }
    horizon
}
