//! Beam path quotas, context recombination, and pruning.

use super::path::{PartialPath, PathArena, PathFlags, RecombinedArc};
use crate::defaults::decoder_defaults;
use rustc_hash::FxHashMap as HashMap;
use std::cmp::Ordering;
use yivacy_types::{ContextScoreSnapshot, LearningToken};

pub(super) const MAX_RECOMBINED_ALTERNATIVES: usize = 16;
const RECOMBINATION_MARGIN_Q16: i64 = 163_840;
const EMBEDDED_ASCII_BEAM_RESERVE: usize = 2;
/// Fraction of the beam protected for competing segmentation shapes.
const SEGMENTATION_RESERVE_DIVISOR: usize = 8;
const MIN_SEGMENTATION_RESERVE_SLOTS: usize = 2;
const MAX_SEGMENTATION_RESERVE_SLOTS: usize = 5;

pub(super) fn embedded_ascii_reserve_slots(beam_width: usize) -> usize {
    if beam_width >= 8 {
        EMBEDDED_ASCII_BEAM_RESERVE
    } else {
        0
    }
}

fn segmentation_reserve_slots(beam_width: usize) -> usize {
    (beam_width / SEGMENTATION_RESERVE_DIVISOR)
        .clamp(
            MIN_SEGMENTATION_RESERVE_SLOTS,
            MAX_SEGMENTATION_RESERVE_SLOTS,
        )
        .min(beam_width / 3)
}

fn prefix_reserve_slots(beam_width: usize) -> usize {
    if beam_width >= decoder_defaults::LONG_SENTENCE_BEAM_WIDTH {
        (beam_width / 5).clamp(2, 8)
    } else {
        0
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) enum BeamPathReserve {
    #[default]
    None,
    Correction(usize),
    Exact(usize),
    ExactWithOmission(usize),
}

impl BeamPathReserve {
    pub(super) fn slots(self) -> usize {
        match self {
            Self::None => 0,
            Self::Correction(slots) | Self::Exact(slots) | Self::ExactWithOmission(slots) => slots,
        }
    }

    pub(super) fn protects(self, path: &PartialPath) -> bool {
        match self {
            Self::None => false,
            Self::Correction(_) => path.flags.correction_edits > 0,
            Self::Exact(_) | Self::ExactWithOmission(_) => path.flags.correction_edits == 0,
        }
    }
}

/// Slot quotas shared by path pruning and the beam's retained-score floor.
#[derive(Clone, Copy, Debug)]
pub(super) struct BeamQuota {
    pub(super) reserve_slots: usize,
    pub(super) embedded_slots: usize,
    pub(super) effective_beam: usize,
    pub(super) omission_count: usize,
    pub(super) normal_beam: usize,
    pub(super) unprotected_cap: usize,
    pub(super) non_omission_cap: usize,
}

impl BeamQuota {
    pub(super) fn new(
        beam_width: usize,
        reserve: BeamPathReserve,
        embedded_count: usize,
        segmentation_reserve: usize,
        prefix_reserve: usize,
        has_protected: bool,
        omission_paths: usize,
    ) -> Self {
        let reserve_slots = reserve.slots();
        let embedded_slots = if embedded_count > 0 {
            embedded_ascii_reserve_slots(beam_width)
        } else {
            0
        };
        let effective_beam = beam_width.saturating_sub(embedded_slots);
        let omission_cap =
            if matches!(reserve, BeamPathReserve::ExactWithOmission(_)) && beam_width >= 4 {
                (beam_width / 8).max(1)
            } else {
                0
            };
        let normal_beam = effective_beam.saturating_sub(segmentation_reserve + prefix_reserve);
        let protected_reserve = if reserve_slots > 0 && has_protected {
            reserve_slots.min(normal_beam)
        } else {
            0
        };
        let omission_count = if omission_cap > 0 {
            omission_paths
                .min(omission_cap)
                .min(normal_beam.saturating_sub(protected_reserve))
        } else {
            0
        };
        let unprotected_cap = normal_beam
            .saturating_sub(protected_reserve)
            .saturating_sub(omission_count);
        let non_omission_cap = normal_beam.saturating_sub(omission_count);
        Self {
            reserve_slots,
            embedded_slots,
            effective_beam,
            omission_count,
            normal_beam,
            unprotected_cap,
            non_omission_cap,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct PruneContextKey {
    previous_word_id: u32,
    last_word_id: u32,
    flags: PathFlags,
    octagram_history_hash: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct SegmentationKey {
    edge_count: u16,
    last_step_len: u8,
}

fn segmentation_key(path: &PartialPath) -> SegmentationKey {
    SegmentationKey {
        edge_count: path.edge_count,
        last_step_len: path.last_step_len,
    }
}

#[derive(Default)]
pub(super) struct PruneScratch {
    pub(super) last_word_limit: usize,
    pub(super) octagram_history_diversity: bool,
    pub(super) long_sentence_diversity: bool,
    last_word_counts: HashMap<u32, usize>,
    context_counts: HashMap<PruneContextKey, PruneContext>,
    text_indices: Vec<(usize, Option<usize>)>,
    selected: Vec<usize>,
    deferred: Vec<usize>,
    recombined_pending: Vec<(u32, RecombinedArc)>,
    segmentation_counts: HashMap<SegmentationKey, usize>,
    selected_segments: Vec<SegmentationKey>,
    selected_prefixes: Vec<[u32; 3]>,
}

#[derive(Default)]
struct PruneContext {
    count: usize,
    text_index: Option<usize>,
    winner_index: Option<usize>,
    recombined_count: usize,
}

/// Returns whether the whole candidate is one permanent user entry.
///
/// A composed sentence may contain user-word tokens, but only the complete
/// candidate counts: partial matches never mark a composition as a user word.
pub(super) fn candidate_has_permanent_user_entry(
    model: Option<&dyn ContextScoreSnapshot>,
    candidate_code: &str,
    candidate_text: &str,
    token_path: &[LearningToken],
) -> bool {
    model.is_some_and(|model| {
        yivacy_types::with_candidate_code(candidate_code, token_path, |code| {
            model.is_permanent_phrase(code, candidate_text)
        })
    })
}

pub(super) fn path_order(arena: &PathArena, left: &PartialPath, right: &PartialPath) -> Ordering {
    right
        .score_q16
        .cmp(&left.score_q16)
        .then_with(|| {
            left.flags
                .correction_edits
                .cmp(&right.flags.correction_edits)
        })
        .then_with(|| right.edge_count.cmp(&left.edge_count))
        .then_with(|| arena.cmp_full_text(left.node, right.node))
        .then_with(|| {
            arena
                .word(left.last_word_id)
                .cmp(arena.word(right.last_word_id))
        })
        .then_with(|| {
            arena
                .word(left.previous_word_id)
                .cmp(arena.word(right.previous_word_id))
        })
}

fn context_key(path: &PartialPath, history_diversity: bool) -> PruneContextKey {
    let octagram_history_hash = if history_diversity {
        path.octagram_history.stable_hash()
    } else {
        0
    };
    PruneContextKey {
        previous_word_id: path.previous_word_id,
        last_word_id: path.last_word_id,
        flags: path.flags,
        octagram_history_hash,
    }
}

fn group_contains_full_text(
    arena: &PathArena,
    group: &PruneContext,
    path: &PartialPath,
    paths: &[PartialPath],
    text_indices: &[(usize, Option<usize>)],
) -> bool {
    let mut previous = group.text_index;
    while let Some(node_index) = previous {
        let (prior_index, prior_previous) = text_indices[node_index];
        let prior = &paths[prior_index];
        if prior.text_hash == path.text_hash
            && prior.text_len == path.text_len
            && arena.eq_full_text(prior.node, path.node)
        {
            return true;
        }
        previous = prior_previous;
    }
    false
}

fn try_append_recombined_arc(
    arena: &PathArena,
    group: &mut PruneContext,
    index: usize,
    path: &PartialPath,
    paths: &[PartialPath],
    text_indices: &mut Vec<(usize, Option<usize>)>,
    recombined_pending: &mut Vec<(u32, RecombinedArc)>,
) {
    let Some(winner_index) = group.winner_index else {
        return;
    };
    let winner = &paths[winner_index];
    if group
        .recombined_count
        .saturating_add(arena.recombined(winner.node).len())
        >= MAX_RECOMBINED_ALTERNATIVES
    {
        return;
    }
    let score_gap = winner.score_q16.saturating_sub(path.score_q16);
    if (0..=RECOMBINATION_MARGIN_Q16).contains(&score_gap) && path.node != winner.node {
        text_indices.push((index, group.text_index));
        group.text_index = Some(text_indices.len() - 1);
        group.recombined_count += 1;
        recombined_pending.push((
            winner.node,
            RecombinedArc {
                alt_node: path.node,
                score_gap,
                octagram_gap: winner
                    .octagram_score_q16
                    .saturating_sub(path.octagram_score_q16),
            },
        ));
    }
}

fn try_recombine_into_existing(
    arena: &PathArena,
    index: usize,
    path: &PartialPath,
    paths: &[PartialPath],
    scratch: &mut PruneScratch,
) -> bool {
    let key = context_key(path, scratch.octagram_history_diversity);
    let PruneScratch {
        context_counts,
        text_indices,
        recombined_pending,
        ..
    } = scratch;
    let Some(group) = context_counts.get_mut(&key) else {
        return false;
    };
    if group.winner_index.is_none() {
        return false;
    }
    if !group_contains_full_text(arena, group, path, paths, text_indices) {
        try_append_recombined_arc(
            arena,
            group,
            index,
            path,
            paths,
            text_indices,
            recombined_pending,
        );
    }
    true
}

fn try_select_path(
    arena: &PathArena,
    index: usize,
    path: &PartialPath,
    paths: &[PartialPath],
    paths_per_context: usize,
    recombine: bool,
    scratch: &mut PruneScratch,
) -> bool {
    let key = context_key(path, scratch.octagram_history_diversity);
    let PruneScratch {
        context_counts,
        text_indices,
        selected,
        recombined_pending,
        ..
    } = scratch;
    let group = context_counts.entry(key).or_default();
    if group_contains_full_text(arena, group, path, paths, text_indices) {
        return false;
    }
    if group.count >= paths_per_context {
        if recombine {
            try_append_recombined_arc(
                arena,
                group,
                index,
                path,
                paths,
                text_indices,
                recombined_pending,
            );
        }
        return false;
    }
    text_indices.push((index, group.text_index));
    group.text_index = Some(text_indices.len() - 1);
    if group.winner_index.is_none() {
        group.winner_index = Some(index);
    }
    group.count += 1;
    selected.push(index);
    true
}

pub(super) fn prune_paths(
    arena: &mut PathArena,
    paths: &mut Vec<PartialPath>,
    beam_width: usize,
    paths_per_context: usize,
    reserve: BeamPathReserve,
    recombine: bool,
    scratch: &mut PruneScratch,
) {
    paths.sort_by(|left, right| path_order(arena, left, right));
    let paths_per_context = if recombine {
        1
    } else {
        paths_per_context.max(1)
    };
    scratch.context_counts.clear();
    scratch.last_word_counts.clear();
    scratch.text_indices.clear();
    scratch.selected.clear();
    scratch.deferred.clear();
    scratch.recombined_pending.clear();
    scratch.segmentation_counts.clear();
    scratch.selected_segments.clear();
    scratch.selected_prefixes.clear();
    let dominant_segmentation = scratch
        .long_sentence_diversity
        .then(|| paths.first().map(segmentation_key))
        .flatten();
    let dominant_prefix = scratch
        .long_sentence_diversity
        .then(|| paths.first().map(|path| path.prefix_words))
        .flatten();
    let (segmentation_reserve, prefix_reserve) = if scratch.long_sentence_diversity {
        for path in paths.iter() {
            *scratch
                .segmentation_counts
                .entry(segmentation_key(path))
                .or_default() += 1;
        }
        let has_segmentation_alternatives = dominant_segmentation.is_some_and(|dominant| {
            scratch
                .segmentation_counts
                .iter()
                .any(|(&key, &count)| key != dominant && count >= 2)
        });
        let has_prefix_alternatives = dominant_prefix
            .is_some_and(|dominant| paths.iter().any(|path| path.prefix_words != dominant));
        (
            if has_segmentation_alternatives {
                segmentation_reserve_slots(beam_width)
            } else {
                0
            },
            if has_prefix_alternatives {
                prefix_reserve_slots(beam_width)
            } else {
                0
            },
        )
    } else {
        (0, 0)
    };
    let quota = BeamQuota::new(
        beam_width,
        reserve,
        paths
            .iter()
            .filter(|path| path.is_reservable_embedded_ascii())
            .count(),
        segmentation_reserve,
        prefix_reserve,
        paths.iter().any(|path| reserve.protects(path)),
        paths
            .iter()
            .filter(|path| path.flags.length_changing_correction)
            .count(),
    );
    let mut selected_unprotected = 0usize;
    let mut selected_omission = 0usize;
    let mut selected_non_omission = 0usize;
    let mut selected_embedded = 0usize;
    let mut selected_segmentation_reserved = 0usize;
    let mut selected_prefix_reserved = 0usize;
    let mut min_selected_score = i64::MAX;
    for (index, path) in paths.iter().enumerate() {
        if scratch.selected.len() == beam_width {
            if !recombine
                || min_selected_score.saturating_sub(path.score_q16) > RECOMBINATION_MARGIN_Q16
            {
                break;
            }
            try_recombine_into_existing(arena, index, path, paths, scratch);
            continue;
        }
        let takes_embedded_slot = quota.embedded_slots > 0
            && path.is_reservable_embedded_ascii()
            && selected_embedded < quota.embedded_slots;
        let takes_omission_slot = quota.omission_count > 0
            && path.flags.length_changing_correction
            && selected_omission < quota.omission_count;
        let segmentation = segmentation_key(path);
        let prefix = path.prefix_words;
        let takes_prefix_slot = !takes_embedded_slot
            && !takes_omission_slot
            && prefix_reserve > 0
            && selected_prefix_reserved < prefix_reserve
            && dominant_prefix.is_some_and(|dominant| prefix != dominant)
            && !scratch.selected_prefixes.contains(&prefix);
        let takes_segmentation_slot = !takes_embedded_slot
            && !takes_omission_slot
            && !takes_prefix_slot
            && segmentation_reserve > 0
            && selected_segmentation_reserved < segmentation_reserve
            && dominant_segmentation.is_some_and(|dominant| segmentation != dominant)
            && scratch
                .segmentation_counts
                .get(&segmentation)
                .copied()
                .unwrap_or(0)
                >= 2
            && !scratch.selected_segments.contains(&segmentation);
        let is_protected =
            takes_omission_slot || (quota.reserve_slots > 0 && reserve.protects(path));
        let regular_selected = scratch.selected.len().saturating_sub(
            selected_embedded + selected_prefix_reserved + selected_segmentation_reserved,
        );
        let exceeds_regular_cap = !takes_embedded_slot
            && !takes_prefix_slot
            && !takes_segmentation_slot
            && (regular_selected >= quota.normal_beam
                || (quota.omission_count > 0
                    && !takes_omission_slot
                    && selected_non_omission >= quota.non_omission_cap)
                || (!is_protected && selected_unprotected >= quota.unprotected_cap));
        let repeated = scratch.last_word_limit > 0
            && !takes_embedded_slot
            && !takes_prefix_slot
            && !takes_segmentation_slot
            && !is_protected
            && scratch
                .last_word_counts
                .get(&path.last_word_id)
                .copied()
                .unwrap_or(0)
                >= scratch.last_word_limit;
        if exceeds_regular_cap || repeated {
            if !(recombine && try_recombine_into_existing(arena, index, path, paths, scratch)) {
                scratch.deferred.push(index);
            }
            continue;
        }
        if try_select_path(
            arena,
            index,
            path,
            paths,
            paths_per_context,
            recombine,
            scratch,
        ) {
            min_selected_score = min_selected_score.min(path.score_q16);
            if scratch.last_word_limit > 0 {
                *scratch
                    .last_word_counts
                    .entry(path.last_word_id)
                    .or_default() += 1;
            }
            if scratch.long_sentence_diversity {
                scratch.selected_segments.push(segmentation);
                scratch.selected_prefixes.push(prefix);
            }
            if takes_omission_slot {
                selected_omission += 1;
            }
            if takes_embedded_slot {
                selected_embedded += 1;
            } else if takes_prefix_slot {
                selected_prefix_reserved += 1;
            } else if takes_segmentation_slot {
                selected_segmentation_reserved += 1;
            } else {
                if !takes_omission_slot {
                    selected_non_omission += 1;
                }
                if !is_protected {
                    selected_unprotected += 1;
                }
            }
            if !recombine && scratch.selected.len() == beam_width {
                break;
            }
        }
    }
    if scratch.selected.len() < beam_width && !scratch.deferred.is_empty() {
        let deferred = std::mem::take(&mut scratch.deferred);
        for &index in &deferred {
            if scratch.selected.len() == beam_width {
                if !recombine
                    || min_selected_score.saturating_sub(paths[index].score_q16)
                        > RECOMBINATION_MARGIN_Q16
                {
                    break;
                }
                try_recombine_into_existing(arena, index, &paths[index], paths, scratch);
                continue;
            }
            if try_select_path(
                arena,
                index,
                &paths[index],
                paths,
                paths_per_context,
                recombine,
                scratch,
            ) {
                min_selected_score = min_selected_score.min(paths[index].score_q16);
            }
        }
        scratch.deferred = deferred;
        scratch.selected.sort_unstable();
    }
    for &(winner_node, arc) in &scratch.recombined_pending {
        arena.add_recombined(winner_node, arc);
    }
    scratch.recombined_pending.clear();
    let mut selected = scratch.selected.iter().copied().peekable();
    let mut index = 0;
    paths.retain(|_| {
        let keep = selected.peek().copied() == Some(index);
        if keep {
            selected.next();
        }
        index += 1;
        keep
    });
}
