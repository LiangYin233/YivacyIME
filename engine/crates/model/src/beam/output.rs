//! Terminal beam paths: K-best alternatives, output quotas, and candidate emission.

use super::BeamLattice;
use super::learned::BeamEdge;
use super::path::{
    BeamPathReserve, PathArena, PathFlags, candidate_has_permanent_user_entry,
    embedded_ascii_reserve_slots,
};
use crate::defaults::decoder_defaults;
use crate::entry::{CandidateMatchKind, RankedEntry};
use crate::scoring::{BeamScoringContext, candidate_attributes};
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::rc::Rc;
use std::sync::atomic::AtomicBool;
use yivacy_dict::MemoryDictionary;
use yivacy_types::{Candidate, CandidateAttribute, CandidateSource, is_cancelled};

impl BeamLattice {
    /// Turns the paths that reached the end of the input into candidates.
    pub(super) fn collect_decoded(
        &mut self,
        dictionary: &MemoryDictionary,
        edges_by_start: &[Vec<BeamEdge<'_>>],
        code: &str,
        scoring: &BeamScoringContext<'_>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<RankedEntry>> {
        let complete_index = self.beams.len() - 1;
        let complete = std::mem::take(&mut self.beams[complete_index]);
        let correction_limit = if self.max_correction_edits > 0 {
            decoder_defaults::MAX_CORRECTION_CANDIDATES
        } else {
            0
        };
        let candidate_limit = self
            .search
            .limit
            .min(decoder_defaults::MAX_BEAM_CANDIDATES + correction_limit);
        let max_correction_words = match self.reserve {
            BeamPathReserve::Exact(_) | BeamPathReserve::ExactWithOmission(_) => {
                correction_limit.min(candidate_limit.saturating_sub(1))
            }
            BeamPathReserve::None | BeamPathReserve::Correction(_) => correction_limit,
        };
        let embedded_reserve_cap = embedded_ascii_reserve_slots(candidate_limit);
        let mut reserved_embedded = Vec::with_capacity(embedded_reserve_cap);
        let mut heap = BinaryHeap::with_capacity(complete.len());
        let mut structural_items: Vec<KBestDecodedItem> = Vec::new();
        for path in complete {
            if is_cancelled(cancellation) {
                return None;
            }
            let is_reservable_embedded = path.is_reservable_embedded_ascii();
            let nodes = self.arena.collect_chain(path.node);
            let branch_limit = nodes.len();
            let text = Rc::from(self.arena.chain_full_text(&nodes));
            let token_key = self.arena.chain_token_key(&nodes);
            let item = KBestDecodedItem {
                score_q16: path.score_q16,
                octagram_score_q16: path.octagram_score_q16,
                flags: path.flags,
                prefix_words: path.prefix_words,
                nodes,
                token_key,
                branch_limit,
                deviation_depth: 0,
                text,
            };
            structural_items.push(item.clone());
            if is_reservable_embedded && reserved_embedded.len() < embedded_reserve_cap {
                reserved_embedded.push(item.clone());
            }
            heap.push(item);
        }
        let regular_limit = candidate_limit.saturating_sub(reserved_embedded.len());
        let consumed_code_len = u16::try_from(code.chars().count()).unwrap_or(u16::MAX);
        let mut sink = DecodedCandidateSink {
            arena: &self.arena,
            dictionary,
            code,
            consumed_code_len,
            max_correction_words,
            reserved_embedded_len: reserved_embedded.len(),
            candidate_limit,
            regular_limit,
            candidates: Vec::with_capacity(candidate_limit),
            seen_texts: HashSet::with_capacity_and_hasher(candidate_limit, Default::default()),
            correction_words: 0,
            correction_first_words: HashMap::default(),
            correction_slots: HashMap::default(),
            embedded_emitted: 0,
            profiles: Vec::with_capacity(candidate_limit),
        };
        let max_pops = candidate_limit
            .saturating_mul(K_BEST_POPS_PER_CANDIDATE)
            .max(K_BEST_MIN_POPS);
        let deep_reserve = (candidate_limit / 4).clamp(1, K_BEST_DEEP_RESERVE_SLOTS);
        let shallow_quota = candidate_limit.saturating_sub(deep_reserve);
        let fork_quota = (candidate_limit.saturating_mul(K_BEST_FORK_SLOT_PERCENT) / 100)
            .min(shallow_quota.saturating_sub(1));

        // Slot 1 is always the highest-scoring complete path. Its single-point
        // alternatives are then admitted round-robin before greedy K-best so a
        // Cartesian cluster cannot crowd out a one-branch recovery.
        let Some(best) = heap.pop() else {
            return Some(Vec::new());
        };
        if is_cancelled(cancellation) {
            return None;
        }
        let best_text = best.text.as_ref().to_owned();
        sink.emit(&best, best_text, edges_by_start, scoring);
        emit_fork_alternatives(
            &self.arena,
            &best,
            &mut heap,
            &mut sink,
            fork_quota,
            shallow_quota,
            edges_by_start,
            scoring,
            cancellation,
        )?;
        emit_structural_diversity(
            &mut structural_items,
            &best,
            &mut sink,
            shallow_quota,
            edges_by_start,
            scoring,
            cancellation,
        )?;
        emit_k_best_paths(
            &self.arena,
            &mut heap,
            &mut sink,
            shallow_quota,
            candidate_limit,
            max_pops,
            reserved_embedded,
            edges_by_start,
            scoring,
            cancellation,
        )?;
        Some(sink.candidates)
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "internal k-best fork emitter passes borrowed decode state directly"
)]
fn emit_fork_alternatives(
    arena: &PathArena,
    best: &KBestDecodedItem,
    heap: &mut BinaryHeap<KBestDecodedItem>,
    sink: &mut DecodedCandidateSink<'_>,
    fork_quota: usize,
    shallow_quota: usize,
    edges_by_start: &[Vec<BeamEdge<'_>>],
    scoring: &BeamScoringContext<'_>,
    cancellation: Option<&AtomicBool>,
) -> Option<()> {
    let mut branch_alternatives: Vec<Vec<KBestDecodedItem>> = Vec::new();
    for index in 0..best.branch_limit {
        if is_cancelled(cancellation) {
            return None;
        }
        let mut local: Vec<_> = recombined_children(arena, best, index).collect();
        if local.is_empty() {
            continue;
        }
        for child in &local {
            heap.push(child.clone());
        }
        local.sort_by(|left, right| right.cmp(left));
        local.truncate(K_BEST_FORK_ALTERNATIVES_PER_BRANCH);
        branch_alternatives.push(local);
    }
    branch_alternatives.sort_by(|left, right| match (left.first(), right.first()) {
        (Some(left), Some(right)) => right.cmp(left),
        (Some(_), None) => Ordering::Less,
        (None, Some(_)) => Ordering::Greater,
        (None, None) => Ordering::Equal,
    });
    let mut forks_emitted = 0usize;
    for rank in 0..K_BEST_FORK_ALTERNATIVES_PER_BRANCH {
        if forks_emitted >= fork_quota || sink.is_full() || sink.candidates.len() >= shallow_quota {
            break;
        }
        for group in &branch_alternatives {
            if forks_emitted >= fork_quota
                || sink.is_full()
                || sink.candidates.len() >= shallow_quota
            {
                break;
            }
            let Some(item) = group.get(rank) else {
                continue;
            };
            let text = item.text.as_ref().to_owned();
            if sink.emit(item, text, edges_by_start, scoring) {
                forks_emitted += 1;
            }
        }
    }
    Some(())
}

/// Keeps one terminal candidate from other segmentation shapes, then one
/// from other opening-word groups, before score-greedy filling.
fn emit_structural_diversity(
    structural_items: &mut [KBestDecodedItem],
    best: &KBestDecodedItem,
    sink: &mut DecodedCandidateSink<'_>,
    shallow_quota: usize,
    edges_by_start: &[Vec<BeamEdge<'_>>],
    scoring: &BeamScoringContext<'_>,
    cancellation: Option<&AtomicBool>,
) -> Option<()> {
    structural_items.sort_by(|left, right| right.cmp(left));
    let mut used_edge_counts = vec![best.nodes.len()];
    let mut used_prefixes = vec![best.prefix_words];
    let mut seen_structural_texts: HashSet<&str> = HashSet::default();
    let mut structural_emitted = 0usize;
    for item in structural_items.iter() {
        if is_cancelled(cancellation) {
            return None;
        }
        if structural_emitted >= K_BEST_STRUCTURAL_SLOTS / 2
            || sink.is_full()
            || sink.candidates.len() >= shallow_quota
        {
            break;
        }
        if !seen_structural_texts.insert(item.text.as_ref()) {
            continue;
        }
        if used_edge_counts.contains(&item.nodes.len()) {
            continue;
        }
        if sink.emit(item, item.text.as_ref().to_owned(), edges_by_start, scoring) {
            structural_emitted += 1;
        }
        used_edge_counts.push(item.nodes.len());
        used_prefixes.push(item.prefix_words);
    }
    let mut seen_prefix_texts: HashSet<&str> = HashSet::default();
    for item in structural_items.iter() {
        if is_cancelled(cancellation) {
            return None;
        }
        if structural_emitted >= K_BEST_STRUCTURAL_SLOTS
            || sink.is_full()
            || sink.candidates.len() >= shallow_quota
        {
            break;
        }
        if !seen_prefix_texts.insert(item.text.as_ref()) {
            continue;
        }
        if used_prefixes.contains(&item.prefix_words)
            || (item.prefix_words == best.prefix_words && item.nodes.len() == best.nodes.len())
        {
            continue;
        }
        if sink.emit(item, item.text.as_ref().to_owned(), edges_by_start, scoring) {
            structural_emitted += 1;
        }
        used_prefixes.push(item.prefix_words);
    }
    Some(())
}

/// Fills shallow slots from single-deviation paths, lets multi-point paths
/// compete once the shallow quota is reached, then flushes deferred variants
/// and reserved embedded ASCII candidates.
#[expect(
    clippy::too_many_arguments,
    reason = "internal k-best emitter passes borrowed decode state directly"
)]
fn emit_k_best_paths(
    arena: &PathArena,
    heap: &mut BinaryHeap<KBestDecodedItem>,
    sink: &mut DecodedCandidateSink<'_>,
    shallow_quota: usize,
    candidate_limit: usize,
    max_pops: usize,
    reserved_embedded: Vec<KBestDecodedItem>,
    edges_by_start: &[Vec<BeamEdge<'_>>],
    scoring: &BeamScoringContext<'_>,
    cancellation: Option<&AtomicBool>,
) -> Option<()> {
    let mut pops = 1usize;
    let mut deferred: Vec<KBestDecodedItem> = Vec::new();
    let mut consecutive_deferred = 0usize;
    let mut deep_heap: BinaryHeap<KBestDecodedItem> = BinaryHeap::new();
    while !sink.is_full() {
        let filling_shallow = sink.candidates.len() < shallow_quota && !heap.is_empty();
        let item = if filling_shallow {
            heap.pop()
        } else {
            let take_shallow = match (heap.peek(), deep_heap.peek()) {
                (Some(shallow), Some(deep)) => shallow >= deep,
                (Some(_), None) => true,
                (None, Some(_)) => false,
                (None, None) => break,
            };
            if take_shallow {
                heap.pop()
            } else {
                deep_heap.pop()
            }
        };
        let Some(item) = item else {
            break;
        };
        if is_cancelled(cancellation) {
            return None;
        }
        pops += 1;
        if pops > max_pops {
            break;
        }
        if item.deviation_depth == 0 {
            push_recombined_children(arena, &item, heap);
        } else {
            push_recombined_children(arena, &item, &mut deep_heap);
        }
        if sink.seen_texts.contains(item.text.as_ref()) {
            continue;
        }
        if sink.is_similar_variant(item.text.as_ref()) {
            deferred.push(item);
            if !filling_shallow {
                consecutive_deferred += 1;
                if consecutive_deferred >= K_BEST_DEFERRED_FLUSH_THRESHOLD {
                    break;
                }
            }
            continue;
        }
        let text = item.text.as_ref().to_owned();
        if sink.emit(&item, text, edges_by_start, scoring) {
            consecutive_deferred = 0;
        }
    }
    if !sink.is_full() && !deferred.is_empty() {
        deferred.sort_by(|left, right| right.cmp(left));
        for item in deferred {
            if is_cancelled(cancellation) {
                return None;
            }
            if sink.is_full() {
                break;
            }
            let text = item.text.as_ref().to_owned();
            sink.emit(&item, text, edges_by_start, scoring);
        }
    }
    for item in reserved_embedded {
        if is_cancelled(cancellation) {
            return None;
        }
        if sink.candidates.len() >= candidate_limit {
            break;
        }
        let text = item.text.as_ref().to_owned();
        sink.emit(&item, text, edges_by_start, scoring);
    }
    Some(())
}

const K_BEST_FORK_SLOT_PERCENT: usize = 60;
const K_BEST_DEEP_RESERVE_SLOTS: usize = 8;
const K_BEST_STRUCTURAL_SLOTS: usize = 6;
const K_BEST_FORK_ALTERNATIVES_PER_BRANCH: usize = 2;
const K_BEST_POPS_PER_CANDIDATE: usize = 32;
const K_BEST_MIN_POPS: usize = 128;
const K_BEST_SIMILAR_PREFIX_PERCENT: usize = 75;
const K_BEST_MAX_SIMILAR_PREFIX_VARIANTS: usize = 4;
const K_BEST_MAX_SAME_TAIL_VARIANTS: usize = 12;
const K_BEST_SIMILAR_TAIL_CHARS: usize = 2;
const K_BEST_DEFERRED_FLUSH_THRESHOLD: usize = 64;

struct EmittedProfile {
    text: String,
    trailing: String,
}

struct DecodedCandidateSink<'a> {
    arena: &'a PathArena,
    dictionary: &'a MemoryDictionary,
    code: &'a str,
    consumed_code_len: u16,
    max_correction_words: usize,
    reserved_embedded_len: usize,
    candidate_limit: usize,
    regular_limit: usize,
    candidates: Vec<RankedEntry>,
    seen_texts: HashSet<String>,
    correction_words: usize,
    correction_first_words: HashMap<String, usize>,
    correction_slots: HashMap<(String, Option<(usize, usize)>), usize>,
    embedded_emitted: usize,
    profiles: Vec<EmittedProfile>,
}

impl DecodedCandidateSink<'_> {
    fn is_full(&self) -> bool {
        self.candidates.len() >= self.candidate_limit
            || self.candidates.len().saturating_sub(self.embedded_emitted) >= self.regular_limit
    }

    fn is_similar_variant(&self, text: &str) -> bool {
        let length = text.chars().count();
        let trailing = trailing_chars(text, K_BEST_SIMILAR_TAIL_CHARS);
        let mut similar_prefix = 0usize;
        let mut same_tail = 0usize;
        for profile in &self.profiles {
            if profile.trailing == trailing {
                same_tail += 1;
            }
            let other_length = profile.text.chars().count();
            let max_length = length.max(other_length);
            if max_length > 0
                && common_prefix_chars(text, &profile.text) * 100
                    > max_length * K_BEST_SIMILAR_PREFIX_PERCENT
            {
                similar_prefix += 1;
            }
        }
        similar_prefix >= K_BEST_MAX_SIMILAR_PREFIX_VARIANTS
            || same_tail >= K_BEST_MAX_SAME_TAIL_VARIANTS
    }

    fn emit<'edge, 'scoring>(
        &mut self,
        item: &KBestDecodedItem,
        text: String,
        edges_by_start: &[Vec<BeamEdge<'edge>>],
        scoring: &BeamScoringContext<'scoring>,
    ) -> bool {
        if self.seen_texts.contains(&text) {
            return false;
        }
        let is_correction_word =
            item.flags.correction_edits > 0 && !yivacy_types::is_single_candidate_char(&text);
        if is_correction_word {
            if self.correction_words >= self.max_correction_words {
                return false;
            }
            let first_word = self
                .arena
                .chain_first_word(&item.nodes)
                .unwrap_or("")
                .to_owned();
            let edit_span = self
                .arena
                .chain_first_correction_span(&item.nodes, edges_by_start);
            let first_word_slots = self
                .correction_first_words
                .get(&first_word)
                .copied()
                .unwrap_or(0);
            let slot_key = (first_word.clone(), edit_span);
            let slot_count = self.correction_slots.get(&slot_key).copied().unwrap_or(0);
            if first_word_slots >= decoder_defaults::MAX_CORRECTION_CANDIDATES_PER_FIRST_WORD
                || slot_count >= decoder_defaults::MAX_CORRECTION_CANDIDATES_PER_EDIT_POSITION
            {
                return false;
            }
            *self.correction_first_words.entry(first_word).or_default() += 1;
            *self.correction_slots.entry(slot_key).or_default() += 1;
            self.correction_words += 1;
        }
        // Quota-rejected paths must not mask another path to the same text.
        self.seen_texts.insert(text.clone());
        let counts_toward_embedded = item.flags.has_reservable_embedded_ascii
            && item.flags.correction_edits == 0
            && self.embedded_emitted < self.reserved_embedded_len;
        self.embedded_emitted += usize::from(counts_toward_embedded);
        self.profiles.push(EmittedProfile {
            text: text.clone(),
            trailing: trailing_chars(&text, K_BEST_SIMILAR_TAIL_CHARS),
        });
        let candidate = self.build_decoded_candidate(item, text, edges_by_start, scoring);
        self.candidates.push(candidate);
        true
    }

    fn build_decoded_candidate(
        &self,
        item: &KBestDecodedItem,
        text: String,
        edges_by_start: &[Vec<BeamEdge<'_>>],
        scoring: &BeamScoringContext<'_>,
    ) -> RankedEntry {
        let token_path =
            self.arena
                .chain_learning_tokens(&item.nodes, self.dictionary, edges_by_start);
        let permanent_user_entry = item.flags.correction_edits == 0
            && candidate_has_permanent_user_entry(
                scoring.user_context,
                self.code,
                &text,
                &token_path,
            );
        let match_kind = if item.flags.ends_with_partial {
            CandidateMatchKind::PrefixCompletion
        } else if item.flags.abbreviation_used {
            CandidateMatchKind::Abbreviation
        } else {
            CandidateMatchKind::FullSpelling
        };
        let annotation = self.arena.chain_first_annotation(&item.nodes);
        RankedEntry::decoded(
            Candidate {
                id: (self.candidates.len() as u32).saturating_add(1),
                text,
                consumed_code_len: self.consumed_code_len,
                code: self.code.to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: item
                    .score_q16
                    .clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                    as i32,
                attributes: {
                    let mut attributes = candidate_attributes(
                        item.octagram_score_q16
                            .clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                            as i32,
                        permanent_user_entry,
                        item.flags.abbreviation_used,
                    );
                    if item.flags.correction_edits > 0 {
                        attributes.insert(0, CandidateAttribute::Correction);
                    }
                    attributes
                },
                annotation,
            },
            match_kind,
            token_path,
            item.flags.uses_penalized_embedded_literal,
            item.flags.has_reservable_embedded_ascii,
        )
    }
}

fn common_prefix_chars(left: &str, right: &str) -> usize {
    left.chars()
        .zip(right.chars())
        .take_while(|(left, right)| left == right)
        .count()
}

fn trailing_chars(text: &str, limit: usize) -> String {
    let mut chars: Vec<char> = text.chars().rev().take(limit).collect();
    chars.reverse();
    chars.into_iter().collect()
}

fn recombined_children<'a>(
    arena: &'a PathArena,
    item: &'a KBestDecodedItem,
    index: usize,
) -> impl Iterator<Item = KBestDecodedItem> + 'a {
    arena.recombined(item.nodes[index]).iter().map(move |arc| {
        let mut nodes = arena.collect_chain(arc.alt_node);
        let branch_limit = nodes.len();
        nodes.extend_from_slice(&item.nodes[index + 1..]);
        let text = Rc::from(arena.chain_full_text(&nodes));
        let token_key = arena.chain_token_key(&nodes);
        KBestDecodedItem {
            score_q16: item.score_q16.saturating_sub(arc.score_gap),
            octagram_score_q16: item.octagram_score_q16.saturating_sub(arc.octagram_gap),
            flags: item.flags,
            prefix_words: item.prefix_words,
            nodes,
            token_key,
            branch_limit,
            deviation_depth: item.deviation_depth.saturating_add(1),
            text,
        }
    })
}

fn push_recombined_children(
    arena: &PathArena,
    item: &KBestDecodedItem,
    target: &mut BinaryHeap<KBestDecodedItem>,
) {
    for index in 0..item.branch_limit {
        target.extend(recombined_children(arena, item, index));
    }
}

#[derive(Clone)]
struct KBestDecodedItem {
    score_q16: i64,
    octagram_score_q16: i64,
    flags: PathFlags,
    prefix_words: [u32; 3],
    nodes: Vec<u32>,
    token_key: Rc<[u32]>,
    branch_limit: usize,
    deviation_depth: u8,
    text: Rc<str>,
}

impl PartialEq for KBestDecodedItem {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for KBestDecodedItem {}

impl Ord for KBestDecodedItem {
    fn cmp(&self, other: &Self) -> Ordering {
        self.score_q16
            .cmp(&other.score_q16)
            .then_with(|| {
                other
                    .flags
                    .correction_edits
                    .cmp(&self.flags.correction_edits)
            })
            .then_with(|| self.nodes.len().cmp(&other.nodes.len()))
            .then_with(|| other.text.cmp(&self.text))
            .then_with(|| other.token_key.cmp(&self.token_key))
    }
}

impl PartialOrd for KBestDecodedItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}
