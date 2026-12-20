//! Cross-keystroke prefix beam snapshots and the caches they share.
//!
//! A snapshot is the part of one decode that the next keystroke can reuse: the
//! finalized per-position beams, the arena prefix they point into, the shared
//! per-start edge buckets, and the identity of every input that produced them.
//! Anything that changes an identity invalidates incompatible snapshots.

use super::learned::BeamEdge;
use super::path::{BeamPathReserve, PartialPath, PathArena};
use super::{beam_path_reserve, BeamDecodeEnv, BeamSearchSettings, StartDiversification};
use crate::analysis::{SegmentEdge, SegmentationAnalysis};
use crate::entry::RankedEntry;
use crate::scoring::{BeamModelSettings, PreparedEntryCache};
use rustc_hash::FxHashSet;
use std::sync::{Arc, Mutex};
use yivacy_lm::{OctagramContextCache, OctagramModel};
use yivacy_rules::{cache_defaults, decoder_defaults};
use yivacy_types::{LearnedWord, LearningToken};

/// Immutable scoring/budget settings signature that governs beam decoding results.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct BeamModelSignature {
    user_context_weight_percent: u8,
    boundary_penalty_units: u8,
    max_edge_entries: usize,
    max_octagram_single_syllable_entries: usize,
    max_octagram_multi_syllable_entries: usize,
    octagram_start_edge_entries: usize,
}

impl BeamModelSignature {
    pub(super) fn from_settings(settings: &BeamModelSettings) -> Self {
        Self {
            user_context_weight_percent: settings.user_context_weight_percent,
            boundary_penalty_units: settings.boundary_penalty_units,
            max_edge_entries: settings.max_edge_entries,
            max_octagram_single_syllable_entries: settings.max_octagram_single_syllable_entries,
            max_octagram_multi_syllable_entries: settings.max_octagram_multi_syllable_entries,
            octagram_start_edge_entries: settings.octagram_start_edge_entries,
        }
    }
}

/// Borrowed identity of the session and scoring inputs that govern snapshot reuse.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) struct SessionEnvKey<'a> {
    pub(super) dictionary_owner_id: u64,
    pub(super) octagram_owner_id: Option<u64>,
    pub(super) user_context_owner_id: Option<u64>,
    pub(super) settings_signature: BeamModelSignature,
    pub(super) initial_context: &'a [LearningToken],
    pub(super) octagram_context: &'a str,
    pub(super) user_context_word: Option<&'a str>,
}

impl<'a> SessionEnvKey<'a> {
    pub(super) fn from_env(env: BeamDecodeEnv<'a, '_, '_>) -> Self {
        Self {
            dictionary_owner_id: env.dictionary.owner_id(),
            octagram_owner_id: octagram_identity(env.scoring.octagram),
            user_context_owner_id: user_context_identity(env.scoring.user_context),
            settings_signature: BeamModelSignature::from_settings(env.settings),
            initial_context: env.scoring.initial_context,
            octagram_context: env.scoring.octagram_context,
            user_context_word: env.scoring.user_context_word,
        }
    }
}

/// Immutable per-start edge bucket shared across prefix snapshots.
pub(super) struct SnapshotEdgeBucket {
    pub(super) edges: Box<[SegmentEdge]>,
    /// Parallel to `edges` when any edge carries learned words; empty otherwise.
    ///
    /// Stores raw `LearnedWord` pointer addresses as `usize` rather than borrowing
    /// from the `ContextScoreSnapshot`. Comparisons are only meaningful when
    /// `BeamPrefixSnapshot::user_context_owner_id` matches the active snapshot,
    /// which rules out ABA reuse after a snapshot swap.
    pub(super) learned_ptrs: Box<[Option<Box<[usize]>>]>,
    pub(super) max_end: usize,
    bytes: usize,
}

impl SnapshotEdgeBucket {
    pub(super) fn from_beam_edges(edges: &[BeamEdge<'_>]) -> Self {
        let mut max_end = 0usize;
        let mut has_learned = false;
        let mut owned_bytes = 0usize;
        let mut snapshot_edges = Vec::with_capacity(edges.len());
        for beam_edge in edges {
            max_end = max_end.max(beam_edge.edge.end);
            has_learned |= beam_edge.learned_bucket.is_some();
            if let Some((code, reading)) = beam_edge.edge.owned_parts() {
                owned_bytes += code.len()
                    + std::mem::size_of_val(reading)
                    + reading.iter().map(String::len).sum::<usize>();
            }
            snapshot_edges.push(beam_edge.edge.clone());
        }
        let mut learned_bytes = 0usize;
        let learned_ptrs: Box<[Option<Box<[usize]>>]> = if has_learned {
            edges
                .iter()
                .map(|beam_edge| {
                    let ptrs = learned_bucket_word_ptrs(beam_edge.learned_bucket.as_ref());
                    if let Some(p) = &ptrs {
                        learned_bytes += p.len() * std::mem::size_of::<usize>();
                    }
                    ptrs
                })
                .collect()
        } else {
            Box::default()
        };
        let bytes = snapshot_edges.len() * std::mem::size_of::<SegmentEdge>()
            + learned_ptrs.len() * std::mem::size_of::<Option<Box<[usize]>>>()
            + owned_bytes
            + learned_bytes
            + std::mem::size_of::<Self>();
        Self {
            edges: snapshot_edges.into_boxed_slice(),
            learned_ptrs,
            max_end,
            bytes,
        }
    }

    fn matches_beam_edges(&self, curr_edges: &[BeamEdge<'_>]) -> bool {
        if self.edges.len() != curr_edges.len() {
            return false;
        }
        if self.learned_ptrs.is_empty() {
            return self
                .edges
                .iter()
                .zip(curr_edges.iter())
                .all(|(left, right)| right.learned_bucket.is_none() && left == &right.edge);
        }
        self.edges
            .iter()
            .zip(curr_edges.iter())
            .zip(self.learned_ptrs.iter())
            .all(|((left, right), prev_words)| {
                left == &right.edge
                    && match (prev_words, &right.learned_bucket) {
                        (Some(saved), Some(bucket)) => saved
                            .iter()
                            .copied()
                            .eq(bucket.iter().map(|&word| std::ptr::from_ref(word) as usize)),
                        (None, None) => true,
                        _ => false,
                    }
            })
    }

    #[inline(always)]
    fn estimated_bytes(&self) -> usize {
        self.bytes
    }
}

pub(super) fn learned_bucket_word_ptrs(
    learned_bucket: Option<&Arc<[&LearnedWord]>>,
) -> Option<Box<[usize]>> {
    learned_bucket.map(|bucket| {
        bucket
            .iter()
            .map(|&word| std::ptr::from_ref(word) as usize)
            .collect()
    })
}

pub(super) struct BeamPrefixSnapshot {
    pub(super) code: Arc<str>,
    pub(super) analysis_id: u64,
    pub(super) dictionary_owner_id: u64,
    pub(super) octagram_owner_id: Option<u64>,
    pub(super) user_context_owner_id: Option<u64>,
    pub(super) settings_signature: BeamModelSignature,
    pub(super) initial_context: Box<[LearningToken]>,
    pub(super) octagram_context: Box<str>,
    pub(super) user_context_word: Option<Box<str>>,
    pub(super) search: BeamSearchSettings,
    pub(super) full_spelling_coverage: bool,
    pub(super) max_correction_edits: u8,
    pub(super) start_beam_width: usize,
    pub(super) start_positions: Arc<[bool]>,
    pub(super) can_reach_end: Arc<[bool]>,
    pub(super) edges_by_start: Vec<Arc<SnapshotEdgeBucket>>,
    pub(super) finalized_beams: Vec<Arc<[PartialPath]>>,
    pub(super) arena_len_before_pos: Vec<usize>,
    pub(super) word_pool_len_before_pos: Vec<usize>,
    pub(super) arena: PathArena,
    pub(super) decoded_candidates: Arc<[RankedEntry]>,
}

impl BeamPrefixSnapshot {
    fn code_len(&self) -> usize {
        self.edges_by_start.len()
    }

    fn long_sentence_diversity(&self) -> bool {
        self.code_len() >= decoder_defaults::LONG_SENTENCE_BEAM_MIN_CODE_LEN
    }

    fn reserve_for_width(&self, beam_width: usize) -> BeamPathReserve {
        beam_path_reserve(
            self.full_spelling_coverage,
            self.max_correction_edits,
            beam_width,
            self.code_len() <= decoder_defaults::FULL_SPELLING_CORRECTION_MAX_LEN,
        )
    }

    fn session_env_key(&self) -> SessionEnvKey<'_> {
        SessionEnvKey {
            dictionary_owner_id: self.dictionary_owner_id,
            octagram_owner_id: self.octagram_owner_id,
            user_context_owner_id: self.user_context_owner_id,
            settings_signature: self.settings_signature,
            initial_context: &self.initial_context,
            octagram_context: &self.octagram_context,
            user_context_word: self.user_context_word.as_deref(),
        }
    }

    fn add_unique_bytes(&self, seen: &mut FxHashSet<usize>, total: &mut usize) {
        *total += std::mem::size_of::<Self>()
            + self.code.len()
            + self.octagram_context.len()
            + self.user_context_word.as_deref().map_or(0, str::len)
            + self.initial_context.len() * std::mem::size_of::<LearningToken>()
            + self.edges_by_start.capacity() * std::mem::size_of::<Arc<SnapshotEdgeBucket>>()
            + self.finalized_beams.capacity() * std::mem::size_of::<Arc<[PartialPath]>>()
            + self.arena_len_before_pos.capacity() * std::mem::size_of::<usize>()
            + self.word_pool_len_before_pos.capacity() * std::mem::size_of::<usize>();
        if seen.insert(Arc::as_ptr(&self.start_positions) as *const () as usize) {
            *total += self.start_positions.len();
        }
        if seen.insert(Arc::as_ptr(&self.can_reach_end) as *const () as usize) {
            *total += self.can_reach_end.len();
        }
        for bucket in &self.edges_by_start {
            if seen.insert(Arc::as_ptr(bucket) as usize) {
                *total += bucket.estimated_bytes();
            }
        }
        for beam in &self.finalized_beams {
            if seen.insert(Arc::as_ptr(beam) as *const () as usize) {
                *total += beam.len() * std::mem::size_of::<PartialPath>();
            }
        }
        self.arena.add_unique_bytes(seen, total);
        if seen.insert(Arc::as_ptr(&self.decoded_candidates) as *const () as usize) {
            *total += self.decoded_candidates.len() * std::mem::size_of::<RankedEntry>();
        }
    }
}

/// Reusable bounded history of prefix beam snapshots and cross-keystroke caches.
#[derive(Clone)]
pub struct BeamPrefixCache {
    pub(super) octagram_owner_id: Option<u64>,
    pub(super) octagram_contexts: Arc<Mutex<OctagramContextCache>>,
    pub(super) prepared_entries: Arc<Mutex<PreparedEntryCache>>,
    pub(super) snapshots: Vec<Arc<BeamPrefixSnapshot>>,
    pub(super) estimated_bytes: usize,
}

impl BeamPrefixCache {
    pub(super) fn new(
        octagram_owner_id: Option<u64>,
        octagram_contexts: Arc<Mutex<OctagramContextCache>>,
        prepared_entries: Arc<Mutex<PreparedEntryCache>>,
        snapshots: Vec<Arc<BeamPrefixSnapshot>>,
    ) -> Self {
        let mut cache = Self {
            octagram_owner_id,
            octagram_contexts,
            prepared_entries,
            snapshots,
            estimated_bytes: 0,
        };
        cache.enforce_limits();
        cache
    }

    pub(super) fn with_promoted(previous: &Self, promoted: &Arc<BeamPrefixSnapshot>) -> Self {
        let snapshots = push_mru(
            Some(&previous.snapshots),
            Arc::clone(promoted),
            |existing, head| !Arc::ptr_eq(existing, head),
        );
        Self {
            octagram_owner_id: previous.octagram_owner_id,
            octagram_contexts: Arc::clone(&previous.octagram_contexts),
            prepared_entries: Arc::clone(&previous.prepared_entries),
            snapshots,
            estimated_bytes: previous.estimated_bytes,
        }
    }

    pub(super) fn next_snapshots(
        previous: Option<&Self>,
        snapshot: Arc<BeamPrefixSnapshot>,
    ) -> Vec<Arc<BeamPrefixSnapshot>> {
        push_mru(
            previous.map(|prev| prev.snapshots.as_slice()),
            snapshot,
            |existing, head| {
                existing.session_env_key() == head.session_env_key()
                    && !(existing.code == head.code
                        && existing.full_spelling_coverage == head.full_spelling_coverage)
            },
        )
    }

    fn enforce_limits(&mut self) {
        self.snapshots
            .truncate(cache_defaults::MAX_PREFIX_SNAPSHOTS);
        let mut total = deduplicated_snapshot_bytes(&self.snapshots);
        while self.snapshots.len() > 1 && total > cache_defaults::MAX_PREFIX_SNAPSHOT_BYTES {
            self.snapshots.pop();
            total = deduplicated_snapshot_bytes(&self.snapshots);
        }
        self.estimated_bytes = total;
    }

    pub(super) fn find_exact_hit(
        &self,
        env_key: SessionEnvKey<'_>,
        analysis: &SegmentationAnalysis,
        search: BeamSearchSettings,
    ) -> Option<&Arc<BeamPrefixSnapshot>> {
        let analysis_id = analysis.analysis_id();
        self.snapshots.iter().find(|prev| {
            prev.analysis_id == analysis_id
                && prev.search == search
                && prev.session_env_key() == env_key
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn select_best_snapshot(
        &self,
        env_key: SessionEnvKey<'_>,
        analysis: &SegmentationAnalysis,
        search: BeamSearchSettings,
        reserve: BeamPathReserve,
        long_sentence_diversity: bool,
        start: &StartDiversification,
        edges_by_start: &[Vec<BeamEdge<'_>>],
        can_reach_end: &[bool],
    ) -> (Option<&BeamPrefixSnapshot>, usize) {
        let mut best_snapshot = None;
        let mut best_horizon = 0usize;
        for candidate in &self.snapshots {
            if candidate.code_len() <= best_horizon {
                continue;
            }
            let horizon = compute_reusable_horizon(
                Some(candidate.as_ref()),
                env_key,
                analysis,
                search,
                reserve,
                long_sentence_diversity,
                start,
                edges_by_start,
                can_reach_end,
            );
            if horizon > best_horizon {
                best_horizon = horizon;
                best_snapshot = Some(candidate.as_ref());
            }
        }
        (best_snapshot, best_horizon)
    }

    #[cfg(feature = "benchmark-timings")]
    pub(super) fn snapshot_count(&self) -> usize {
        self.snapshots.len()
    }

    #[cfg(feature = "benchmark-timings")]
    pub(super) fn snapshot_bytes(&self) -> usize {
        self.estimated_bytes
    }
}

fn push_mru(
    previous: Option<&[Arc<BeamPrefixSnapshot>]>,
    head: Arc<BeamPrefixSnapshot>,
    keep: impl Fn(&Arc<BeamPrefixSnapshot>, &Arc<BeamPrefixSnapshot>) -> bool,
) -> Vec<Arc<BeamPrefixSnapshot>> {
    let limit = cache_defaults::MAX_PREFIX_SNAPSHOTS;
    let mut snapshots = Vec::with_capacity(previous.map_or(1, |prev| (prev.len() + 1).min(limit)));
    let head_ref = Arc::clone(&head);
    snapshots.push(head);
    if let Some(prev) = previous {
        for existing in prev {
            if snapshots.len() >= limit {
                break;
            }
            if keep(existing, &head_ref) {
                snapshots.push(Arc::clone(existing));
            }
        }
    }
    snapshots
}

fn deduplicated_snapshot_bytes(snapshots: &[Arc<BeamPrefixSnapshot>]) -> usize {
    let mut seen = FxHashSet::default();
    let mut total = 0usize;
    for snapshot in snapshots {
        if seen.insert(Arc::as_ptr(snapshot) as usize) {
            snapshot.add_unique_bytes(&mut seen, &mut total);
        }
    }
    total
}

fn octagram_identity(octagram: Option<&OctagramModel>) -> Option<u64> {
    octagram.map(OctagramModel::owner_id)
}

fn user_context_identity(
    user_context: Option<&dyn yivacy_types::ContextScoreSnapshot>,
) -> Option<u64> {
    user_context.map(yivacy_types::ContextScoreSnapshot::owner_id)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn compute_reusable_horizon(
    previous: Option<&BeamPrefixSnapshot>,
    env_key: SessionEnvKey<'_>,
    analysis: &SegmentationAnalysis,
    search: BeamSearchSettings,
    reserve: BeamPathReserve,
    long_sentence_diversity: bool,
    start: &StartDiversification,
    edges_by_start: &[Vec<BeamEdge<'_>>],
    can_reach_end: &[bool],
) -> usize {
    let Some(prev) = previous else {
        return 0;
    };
    if prev.session_env_key() != env_key
        || prev.search != search
        || prev.full_spelling_coverage != analysis.full_spelling_coverage
        || prev.max_correction_edits != analysis.max_sentence_correction_edits
        || prev.reserve_for_width(prev.search.beam_width) != reserve
        || prev.long_sentence_diversity() != long_sentence_diversity
        || prev.start_beam_width != start.beam_width
        || prev.reserve_for_width(prev.start_beam_width) != start.reserve
    {
        return 0;
    }
    let code_len = edges_by_start.len();
    let prev_code_len = prev.code_len();
    let limit = code_len.min(prev_code_len);
    let mut horizon = 0;
    for (pos, curr_edges) in edges_by_start.iter().enumerate().take(limit) {
        if prev.start_positions[pos] != start.positions[pos]
            || prev.can_reach_end[pos] != can_reach_end[pos]
        {
            break;
        }
        let prev_bucket = &prev.edges_by_start[pos];
        if prev_bucket.max_end >= prev_code_len
            || !prev_bucket.matches_beam_edges(curr_edges)
            || curr_edges.iter().any(|edge| edge.edge.end >= code_len)
        {
            break;
        }
        horizon = pos + 1;
    }
    horizon
}
