use super::*;
use yivacy_lm::diagnostics::{candidate_row, json, update, Value};

impl CandidateRanker<'_> {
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
                if super::super::diagnostics::matches(trace, entry)
                    && trace["pre_rerank_rank"].is_null()
                {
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
                RerankChannel::Contextual if self.lexical_batch(binding, ranked).is_some() => {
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
