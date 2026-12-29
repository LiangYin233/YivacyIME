//! Terminal beam paths: K-best alternatives, output quotas, and candidate emission.

use super::BeamLattice;
use super::learned::BeamEdge;
use super::path::{BeamPathReserve, PathArena, PathFlags, candidate_has_permanent_user_entry};
use crate::defaults::{decoder_defaults, k_best};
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
        let embedded_reserve_cap = decoder_defaults::embedded_ascii_slots(candidate_limit);
        let mut reserved_embedded = Vec::with_capacity(embedded_reserve_cap);
        let mut heap = BinaryHeap::with_capacity(complete.len());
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
                nodes,
                token_key,
                branch_limit,
                text,
            };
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
            embedded_emitted: 0,
        };
        let max_pops = candidate_limit
            .saturating_mul(k_best::POPS_PER_CANDIDATE)
            .max(k_best::MIN_POPS);
        // Slot 1 is always the highest-scoring complete path. Its single-point
        // alternatives are then admitted round-robin before greedy K-best so a
        // Cartesian cluster cannot crowd out a one-branch recovery.
        let Some(best) = heap.pop() else {
            return Some(Vec::new());
        };
        if is_cancelled(cancellation) {
            return None;
        }
        sink.emit(&best, edges_by_start, scoring);
        emit_fork_alternatives(
            &self.arena,
            &best,
            &mut heap,
            &mut sink,
            edges_by_start,
            scoring,
            cancellation,
        )?;
        // Keep distinct texts in score order. A common prefix or suffix can
        // hide the one word that distinguishes the intended sentence.
        for _ in 1..max_pops {
            if sink.is_full() {
                break;
            }
            let Some(item) = heap.pop() else { break };
            if is_cancelled(cancellation) {
                return None;
            }
            sink.emit(&item, edges_by_start, scoring);
            if !sink.is_full() {
                push_recombined_children(&self.arena, &item, &mut heap);
            }
        }
        for item in reserved_embedded {
            if is_cancelled(cancellation) {
                return None;
            }
            if sink.candidates.len() >= candidate_limit {
                break;
            }
            sink.emit(&item, edges_by_start, scoring);
        }
        Some(sink.candidates)
    }
}

fn emit_fork_alternatives(
    arena: &PathArena,
    best: &KBestDecodedItem,
    heap: &mut BinaryHeap<KBestDecodedItem>,
    sink: &mut DecodedCandidateSink<'_>,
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
        local.truncate(k_best::FORK_ALTERNATIVES_PER_BRANCH);
        branch_alternatives.push(local);
    }
    branch_alternatives.sort_by(|left, right| right[0].cmp(&left[0]));
    let mut remaining = (sink
        .candidate_limit
        .saturating_mul(k_best::FORK_SLOT_PERCENT)
        / 100)
        .min(sink.candidate_limit.saturating_sub(2));
    for rank in 0..k_best::FORK_ALTERNATIVES_PER_BRANCH {
        for group in &branch_alternatives {
            if remaining == 0 || sink.is_full() {
                return Some(());
            }
            if let Some(item) = group.get(rank)
                && let Some(entry) = sink.emit(item, edges_by_start, scoring)
            {
                entry.beam_fork = true;
                remaining -= 1;
            }
        }
    }
    Some(())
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
    seen_texts: HashSet<Rc<str>>,
    correction_words: usize,
    correction_first_words: HashMap<String, usize>,
    embedded_emitted: usize,
}

impl DecodedCandidateSink<'_> {
    fn is_full(&self) -> bool {
        self.candidates.len() >= self.candidate_limit
            || self.candidates.len().saturating_sub(self.embedded_emitted) >= self.regular_limit
    }

    fn emit<'edge, 'scoring>(
        &mut self,
        item: &KBestDecodedItem,
        edges_by_start: &[Vec<BeamEdge<'edge>>],
        scoring: &BeamScoringContext<'scoring>,
    ) -> Option<&mut RankedEntry> {
        let text = item.text.as_ref();
        if self.seen_texts.contains(text) {
            return None;
        }
        let is_correction_word =
            item.flags.correction_edits > 0 && !yivacy_types::is_single_candidate_char(text);
        if is_correction_word {
            if self.correction_words >= self.max_correction_words {
                return None;
            }
            let first_word = self
                .arena
                .chain_first_word(&item.nodes)
                .unwrap_or("")
                .to_owned();
            let first_word_slots = self
                .correction_first_words
                .get(&first_word)
                .copied()
                .unwrap_or(0);
            if first_word_slots >= decoder_defaults::MAX_CORRECTION_CANDIDATES_PER_FIRST_WORD {
                return None;
            }
            *self.correction_first_words.entry(first_word).or_default() += 1;
            self.correction_words += 1;
        }
        // Quota-rejected paths must not mask another path to the same text.
        self.seen_texts.insert(Rc::clone(&item.text));
        let counts_toward_embedded = item.flags.has_reservable_embedded_ascii
            && item.flags.correction_edits == 0
            && self.embedded_emitted < self.reserved_embedded_len;
        self.embedded_emitted += usize::from(counts_toward_embedded);
        let candidate =
            self.build_decoded_candidate(item, text.to_owned(), edges_by_start, scoring);
        self.candidates.push(candidate);
        self.candidates.last_mut()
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
            nodes,
            token_key,
            branch_limit,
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
    nodes: Vec<u32>,
    token_key: Rc<[u32]>,
    branch_limit: usize,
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
