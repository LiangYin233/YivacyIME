use super::policy::CandidateRole;
use super::rerank::{RerankChannel, RerankScoring, RerankerBinding};
use super::CandidateRanker;
use crate::analysis::SegmentationAnalysis;
use crate::entry::{CandidateMatchKind, RankedEntry};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use yivacy_dict::MemoryDictionary;
use yivacy_lm::diagnostics::{candidate_row, json, update, Value};
use yivacy_rules::decoder_defaults;
use yivacy_types::{CandidateAttribute, CandidateSource};

struct Index {
    owner: u64,
    characters: HashSet<char>,
    alternate: HashMap<String, Vec<u32>>,
}

impl Index {
    fn new(dict: &MemoryDictionary) -> Self {
        let mut alternate = HashMap::<String, Vec<u32>>::new();
        for key in 0..dict.key_count() as u32 {
            if dict.key_is_authoritative(key) {
                let reading = dict.key_syllables(key).collect::<String>();
                if reading != dict.key_code(key) {
                    alternate.entry(reading).or_default().push(key);
                }
            }
        }
        let characters = (0..dict.candidate_count())
            .filter_map(|row| {
                let mut chars = dict.row_text(row).chars();
                let first = chars.next()?;
                chars.next().is_none().then_some(first)
            })
            .collect();
        Self {
            owner: dict.owner_id(),
            characters,
            alternate,
        }
    }
}

thread_local! {
    static INDEX: RefCell<Option<Index>> = const { RefCell::new(None) };
}

#[derive(Default, Clone)]
struct Path {
    worst: usize,
    pieces: Vec<Value>,
}

#[derive(Clone, Copy)]
struct CoverEdge {
    start: usize,
    end: usize,
    key_id: u32,
    is_abbreviation: bool,
    correction_edits: u8,
}

// At each pair of input and UTF-8 text boundaries, a smaller worst rank
// dominates any larger one for every possible continuation.
fn cover(dict: &MemoryDictionary, expected: &str, len: usize, edges: &[CoverEdge]) -> Option<Path> {
    let mut paths = vec![HashMap::new(); len + 1];
    paths[0].insert(0, Path::default());
    for start in 0..len {
        let prefixes = std::mem::take(&mut paths[start]);
        for (&offset, path) in &prefixes {
            for edge in edges.iter().filter(|edge| edge.start == start) {
                for (i, entry) in dict.lookup_key(edge.key_id, usize::MAX).enumerate() {
                    if !expected[offset..].starts_with(entry.text()) {
                        continue;
                    }
                    let next = offset + entry.text().len();
                    let worst = path.worst.max(i + 1);
                    if paths[edge.end]
                        .get(&next)
                        .is_some_and(|old: &Path| old.worst <= worst)
                    {
                        continue;
                    }
                    let mut pieces = path.pieces.clone();
                    pieces.push(json!({
                        "text": entry.text(),
                        "code": entry.code(),
                        "key_id": edge.key_id,
                        "rank_in_bucket": i + 1,
                        "is_abbreviation": edge.is_abbreviation,
                        "correction_edits": edge.correction_edits,
                    }));
                    paths[edge.end].insert(next, Path { worst, pieces });
                }
            }
        }
    }
    paths[len].remove(&expected.len())
}

pub(super) fn coverage(dict: &MemoryDictionary, analysis: &SegmentationAnalysis) {
    update(|trace| {
        INDEX.with_borrow_mut(|cache| {
            if cache
                .as_ref()
                .is_none_or(|index| index.owner != dict.owner_id())
            {
                *cache = Some(Index::new(dict));
            }
            let Some(index) = cache.as_ref() else {
                return;
            };
            let Some(expected) = trace["expected"].as_str() else {
                return;
            };
            let code = analysis.code().replace('\'', "");
            let mut edges = Vec::new();
            for (start, _) in code.char_indices() {
                for end in start + 1..=code.len() {
                    let Some(piece) = code.get(start..end) else {
                        continue;
                    };
                    for key_id in dict
                        .exact_code_range(piece)
                        .map(|k| k as u32)
                        .chain(index.alternate.get(piece).into_iter().flatten().copied())
                    {
                        edges.push(CoverEdge {
                            start,
                            end,
                            key_id,
                            is_abbreviation: false,
                            correction_edits: 0,
                        });
                    }
                }
            }
            let word = edges
                .iter()
                .filter(|edge| edge.start == 0 && edge.end == code.len())
                .filter_map(|edge| {
                    dict.lookup_key(edge.key_id, usize::MAX)
                        .enumerate()
                        .find(|(_, e)| e.text() == expected)
                })
                .min_by_key(|(rank, _)| *rank);
            let path = cover(dict, expected, code.len(), &edges);
            let dictionary = json!({
                "found_exact_word": word.is_some(),
                "weight": word.map(|(_, e)| e.weight()),
                "rank_in_bucket": word.map(|(i, _)| i + 1),
                "all_chars_found": expected.chars().all(|ch| index.characters.contains(&ch)),
                "decomposable": path.is_some(),
                "max_token_bucket_rank": path.as_ref().map(|p| p.worst),
                "pieces": path.map(|p| p.pieces),
            });

            let analysis_len = analysis.code().chars().count();
            let mut graph = Vec::new();
            let mut search = |segment_edges: &[crate::analysis::SegmentEdge]| {
                graph.extend(
                    segment_edges
                        .iter()
                        .filter(|e| e.is_search_edge(analysis_len))
                        .filter_map(|e| {
                            Some(CoverEdge {
                                start: e.start,
                                end: e.end,
                                key_id: e.key_id()?,
                                is_abbreviation: e.is_abbreviation,
                                correction_edits: e.correction_edits,
                            })
                        }),
                );
                cover(dict, expected, analysis_len, &graph)
            };
            let exact = search(&analysis.edges);
            let corrected = search(&analysis.correction_edges);
            trace["dictionary"] = dictionary;
            trace["analysis"] = json!({
                "full_spelling_coverage": analysis.full_spelling_coverage,
                "weak_full_spelling": analysis.weak_full_spelling,
                "has_confident_full_spelling": analysis.has_confident_full_spelling(),
                "correction_budget": analysis.max_sentence_correction_edits,
                "edges_len": analysis.edges.len(),
                "correction_edges_len": analysis.correction_edges.len(),
                "in_analysis_exact_edges": exact.is_some(),
                "in_analysis_with_correction_edges": corrected.is_some(),
                "exact_max_token_bucket_rank": exact.as_ref().map(|p| p.worst),
                "max_token_bucket_rank": corrected.as_ref().map(|p| p.worst),
                "pieces": corrected.map(|p| p.pieces),
            });
        });
    });
}

pub(super) fn matches(trace: &Value, entry: &RankedEntry) -> bool {
    trace["expected"] == entry.candidate.text
        && trace["input_length"] == entry.candidate.consumed_code_len
}

/// Rank is the position in this stage's output, before any later reordering.
pub(crate) fn stage<'a>(field: &str, entries: impl ExactSizeIterator<Item = &'a RankedEntry>) {
    update(|trace| {
        trace[format!("{field}_count")] = entries.len().into();
        let found = entries.enumerate().find(|(_, e)| matches(trace, e));
        trace[field] = found.is_some().into();
        trace[format!("{field}_rank")] = found.map(|(i, _)| i + 1).into();
        trace[format!("{field}_score_q16")] = found.map(|(_, e)| e.candidate.score_q16).into();
    });
}

pub(super) fn drop_entry(entry: &RankedEntry, reason: &str) {
    update(|trace| {
        if matches(trace, entry) {
            trace["drop_reason"] = reason.into();
        }
    });
}

pub(super) fn drop_sentence(text: &str, reason: &str) {
    update(|trace| {
        if trace["expected"] == text {
            trace["drop_reason"] = reason.into();
        }
    });
}

pub(super) fn record_post_rerank_trim(entry: &RankedEntry, reason: &str) {
    update(|trace| {
        if matches(trace, entry) {
            trace["post_rerank_trim_reason"] = reason.into();
            trace["drop_reason"] = "post_rerank_trim".into();
        }
    });
}

impl CandidateRanker<'_> {
    pub(super) fn record_structure(&self, entry: &RankedEntry) {
        update(|trace| {
            let candidate = &entry.candidate;
            let (lens, reading): (Vec<usize>, Vec<String>) = if !entry.token_path.is_empty() {
                (
                    entry
                        .token_path
                        .iter()
                        .map(|token| token.text.chars().count())
                        .collect(),
                    entry
                        .token_path
                        .iter()
                        .flat_map(|token| token.reading.iter().cloned())
                        .collect(),
                )
            } else if !candidate.is_correction() && candidate.source == CandidateSource::Dictionary
            {
                let (_, reading) = self.fallback_reading(entry);
                (vec![candidate.text.chars().count()], reading)
            } else {
                (Vec::new(), Vec::new())
            };
            let count = lens.len();
            let singles = lens.iter().filter(|&&len| len == 1).count();
            let divisor = count.max(1) as f64;
            let key = format!("{}:{}", candidate.consumed_code_len, candidate.text);
            trace["structure"][key] = json!({
                "is_exact_word": entry.match_kind == CandidateMatchKind::FullSpelling
                    && self.classify_candidate(entry) == CandidateRole::ExactWord,
                "is_multi_word_compound": count >= 2 && singles == 0,
                "segment_count": count,
                "mean_token_len": candidate.text.chars().count() as f64 / divisor,
                "single_char_token_ratio": singles as f64 / divisor,
                "token_lens": lens,
                "reading": reading,
                "attr_gram": candidate.has_attribute(CandidateAttribute::Gram),
            });
        });
    }

    pub(super) fn record_pre_rerank(
        &self,
        ranked: &[RankedEntry],
        channel: Option<(RerankerBinding<'_>, RerankChannel)>,
    ) {
        let mut expected_index = None;
        update(|trace| {
            let reason = match self.reranker {
                None => "no_model",
                Some(binding) if !binding.params.enabled => "disabled",
                _ if channel.is_some() => "insufficient_eligible_candidates",
                Some(binding) if !binding.params.context_enabled => {
                    "below_min_code_len_context_disabled"
                }
                _ => "below_min_code_len_empty_context",
            };
            trace["skip_reason"] = reason.into();
            let mut rows = Vec::with_capacity(ranked.len());
            for (index, entry) in ranked.iter().enumerate() {
                let mut row = candidate_row(&entry.candidate);
                row["pre_rerank_rank"] = (index + 1).into();
                rows.push(row);
                if matches(trace, entry) && trace["pre_rerank_rank"].is_null() {
                    trace["pre_rerank_rank"] = (index + 1).into();
                    trace["exclusion_reason"] = "channel_skipped".into();
                    expected_index = Some(index);
                }
            }
            trace["candidates"] = rows.into();
        });
        for entry in ranked.iter().take(5) {
            self.record_structure(entry);
        }
        if let Some(index) = expected_index {
            if index >= 5 {
                self.record_structure(&ranked[index]);
            }
        }
    }

    pub(super) fn record_batch(
        &self,
        binding: RerankerBinding<'_>,
        channel: RerankChannel,
        ranked: &[RankedEntry],
        selected: &[usize],
        scoring: RerankScoring,
    ) {
        update(|trace| {
            let name = match channel {
                RerankChannel::Long => "Long",
                RerankChannel::Variant => "Variant",
                RerankChannel::Contextual if scoring == RerankScoring::NextCharacter => {
                    "ContextualChar"
                }
                RerankChannel::Contextual if scoring == RerankScoring::Lexical => {
                    "ContextualLexical"
                }
                RerankChannel::Contextual => "ContextualShort",
            };
            trace["rerank_channel"] = name.into();
            trace["skip_reason"] = Value::Null;
            trace["left_context"] = match binding.context {
                yivacy_lm::TextScoringContext::Session(text) if binding.params.context_enabled => {
                    text
                }
                _ => "",
            }
            .into();
            trace["batch"] = json!(selected.iter().map(|i| i + 1).collect::<Vec<_>>());
            trace["scores"] = vec![json!({}); selected.len()].into();
            if let Some(rank) = trace["pre_rerank_rank"].as_u64() {
                let index = rank as usize - 1;
                let included = selected.contains(&index);
                trace["in_rerank_batch"] = included.into();
                trace["exclusion_reason"] = if included {
                    Value::Null
                } else {
                    self.exclusion(
                        &ranked[index],
                        binding,
                        name,
                        scoring,
                        ranked[0].candidate.text.chars().count(),
                    )
                    .into()
                };
            }
        });
    }

    fn exclusion(
        &self,
        entry: &RankedEntry,
        binding: RerankerBinding<'_>,
        name: &str,
        scoring: RerankScoring,
        first_len: usize,
    ) -> &'static str {
        let candidate = &entry.candidate;
        let len = candidate.text.chars().count();
        let confident = self.analysis.has_confident_full_spelling();
        let lexical = matches!(name, "ContextualLexical" | "ContextualChar");
        if usize::from(candidate.consumed_code_len) != self.input_code_len {
            "partial_input"
        } else if candidate.source != CandidateSource::Dictionary {
            "non_dictionary"
        } else if confident && candidate.is_correction() {
            "correction_under_confident"
        } else if confident && candidate.is_abbreviation() {
            "abbr_under_confident"
        } else if entry.is_prefix_completion {
            "prefix_completion"
        } else if entry.uses_penalized_embedded_literal {
            "embedded_literal"
        } else if candidate.has_attribute(CandidateAttribute::User) {
            "user_attr"
        } else if len > Self::max_rerank_candidate_chars(binding) {
            "max_chars"
        } else if lexical && entry.match_kind != CandidateMatchKind::FullSpelling {
            "not_full_spelling"
        } else if lexical && len != first_len {
            "length_mismatch"
        } else if lexical && !scoring.accepts_lexical_role(self.classify_candidate(entry)) {
            "lexical_role"
        } else if len
            < match name {
                "Variant" => 2,
                "Long" => usize::from(binding.params.min_chars),
                "ContextualShort" => decoder_defaults::SHORT_RERANK_MIN_CHARS,
                _ => 0,
            }
        {
            "min_chars"
        } else if lexical && !binding.model.supports_lexical_text(&candidate.text) {
            "unsupported_lexical_text"
        } else {
            "outside_top_k"
        }
    }
}
