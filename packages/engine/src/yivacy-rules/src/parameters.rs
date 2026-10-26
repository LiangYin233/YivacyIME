//! Persisted engine parameters, independent of algorithms and host services.
use crate::{
    decoder::DECODER_RULES,
    pinyin::{AbbreviationRule, PINYIN_RULES},
    runtime::RUNTIME_RULES,
};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EngineParameters {
    pub learning_enabled: bool,
    pub max_correction_edits: u8,
    pub user_context_weight_percent: u8,
    pub boundary_penalty_units: u8,
    pub pinyin: PinyinParameters,
    pub decoder: DecoderParameters,
    pub ranking: RankingParameters,
    pub octagram: OctagramParameters,
    pub learning: LearningParameters,
    pub cache: CacheParameters,
    pub server: ServerParameters,
}
impl Default for EngineParameters {
    fn default() -> Self {
        Self {
            learning_enabled: true,
            max_correction_edits: PINYIN_RULES.default_correction_edits,
            user_context_weight_percent: DECODER_RULES.default_user_context_weight_percent,
            boundary_penalty_units: DECODER_RULES.default_segment_boundary_penalty_units,
            pinyin: PinyinParameters::default(),
            decoder: DecoderParameters::default(),
            ranking: RankingParameters::default(),
            octagram: OctagramParameters::default(),
            learning: LearningParameters::default(),
            cache: CacheParameters::default(),
            server: ServerParameters::default(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AbbreviationConfig {
    FirstLetter,
    InitialPrefixes { prefixes: Vec<String> },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinalDerivationConfig {
    pub initials: Vec<String>,
    pub canonical_suffix: String,
    pub misspellings: Vec<String>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InitialDerivationConfig {
    pub typed_initial: String,
    pub canonical_initial: String,
    pub finals: Vec<String>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissingVowelConfig {
    pub initials: String,
    pub misspelled_final: String,
    pub canonical_finals: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PinyinParameters {
    pub max_code_length: usize,
    pub correction_edit_limit: u8,
    pub abbreviations: Vec<AbbreviationConfig>,
    pub keyboard_rows: Vec<String>,
    pub deduplicate_letters: String,
    pub final_spelling_derivations: Vec<FinalDerivationConfig>,
    pub initial_spelling_derivations: Vec<InitialDerivationConfig>,
    pub missing_vowel_derivations: Vec<MissingVowelConfig>,
}
impl Default for PinyinParameters {
    fn default() -> Self {
        Self {
            max_code_length: PINYIN_RULES.max_code_length,
            correction_edit_limit: PINYIN_RULES.max_correction_edits,
            abbreviations: PINYIN_RULES
                .abbreviations
                .iter()
                .map(|rule| match rule {
                    AbbreviationRule::FirstLetter => AbbreviationConfig::FirstLetter,
                    AbbreviationRule::InitialPrefixes(prefixes) => {
                        AbbreviationConfig::InitialPrefixes {
                            prefixes: strings(prefixes),
                        }
                    }
                })
                .collect(),
            deduplicate_letters: "i".into(),
            keyboard_rows: PINYIN_RULES
                .keyboard_rows
                .iter()
                .map(|row| String::from_utf8(row.to_vec()).unwrap())
                .collect(),
            final_spelling_derivations: PINYIN_RULES
                .final_spelling_derivations
                .iter()
                .map(|r| FinalDerivationConfig {
                    initials: strings(r.initials),
                    canonical_suffix: r.canonical_suffix.into(),
                    misspellings: strings(r.misspellings),
                })
                .collect(),
            initial_spelling_derivations: PINYIN_RULES
                .initial_spelling_derivations
                .iter()
                .map(|r| InitialDerivationConfig {
                    typed_initial: r.typed_initial.into(),
                    canonical_initial: r.canonical_initial.into(),
                    finals: strings(r.finals),
                })
                .collect(),
            missing_vowel_derivations: PINYIN_RULES
                .missing_vowel_derivations
                .iter()
                .map(|r| MissingVowelConfig {
                    initials: r.initials.into(),
                    misspelled_final: r.misspelled_final.into(),
                    canonical_finals: strings(r.canonical_finals),
                })
                .collect(),
        }
    }
}
fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DecoderParameters {
    pub max_segment_edges: usize,
    pub max_edge_entries: usize,
    pub max_prefix_entries: usize,
    pub max_prefix_codes: usize,
    pub max_word_candidates: usize,
    pub max_correction_candidates: usize,
    pub max_abbreviation_codes: usize,
    pub max_spelling_states: usize,
    pub max_pinyin_graph_states_per_start: usize,
    pub max_pinyin_code_matches: usize,
    pub max_learned_words_per_search: usize,
    pub paths_per_context: usize,
    pub beam_width: usize,
    pub prune_batch_multiplier: usize,
    pub prune_batch_minimum: usize,
    pub learned_matches_per_start: usize,
}
impl Default for DecoderParameters {
    fn default() -> Self {
        Self {
            max_segment_edges: DECODER_RULES.max_segment_edges,
            max_edge_entries: DECODER_RULES.max_edge_entries,
            max_prefix_entries: DECODER_RULES.max_prefix_entries,
            max_prefix_codes: DECODER_RULES.max_prefix_codes,
            max_word_candidates: DECODER_RULES.max_word_candidates,
            max_correction_candidates: DECODER_RULES.max_correction_candidates,
            max_abbreviation_codes: DECODER_RULES.max_abbreviation_codes,
            max_spelling_states: DECODER_RULES.max_spelling_states,
            max_pinyin_graph_states_per_start: DECODER_RULES.max_pinyin_graph_states_per_start,
            max_pinyin_code_matches: DECODER_RULES.max_pinyin_code_matches,
            max_learned_words_per_search: DECODER_RULES.max_learned_words_per_search,
            paths_per_context: DECODER_RULES.default_paths_per_context,
            beam_width: RUNTIME_RULES.beam_width,
            prune_batch_multiplier: 2,
            prune_batch_minimum: 32,
            learned_matches_per_start: 1,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RankingParameters {
    pub correction_edit_penalty_q16: i32,
    pub spelling_abbreviation_penalty_q16: i32,
    pub spelling_omission_penalty_q16: i32,
    pub partial_prefix_penalty_q16: i32,
    pub prefix_completion_penalty_per_letter_q16: i32,
    pub complete_code_extension_penalty_q16: i32,
    pub segment_boundary_q16_per_unit: i32,
    pub length_bonus_per_character_q16: i32,
    pub length_bonus_character_limit: usize,
    pub q16_score_unit: i32,
    pub zero_weight_mass_ratio: f64,
    pub unknown_context_penalty_q16: i32,
    pub multi_syllable_length_discount_q16: i32,
    pub incomplete_code_penalty_q16: i32,
    pub raw_segment_penalty_q16: i32,
    pub max_user_context_weight_percent: u8,
    pub max_boundary_penalty_units: u8,
}
impl Default for RankingParameters {
    fn default() -> Self {
        Self {
            correction_edit_penalty_q16: DECODER_RULES.correction_edit_penalty_q16,
            spelling_abbreviation_penalty_q16: DECODER_RULES.spelling_abbreviation_penalty_q16,
            spelling_omission_penalty_q16: DECODER_RULES.spelling_omission_penalty_q16,
            partial_prefix_penalty_q16: DECODER_RULES.partial_prefix_penalty_q16,
            prefix_completion_penalty_per_letter_q16: DECODER_RULES
                .prefix_completion_penalty_per_letter_q16,
            complete_code_extension_penalty_q16: DECODER_RULES.complete_code_extension_penalty_q16,
            segment_boundary_q16_per_unit: DECODER_RULES.segment_boundary_q16_per_unit,
            length_bonus_per_character_q16: DECODER_RULES.default_length_bonus_per_character_q16,
            length_bonus_character_limit: 8,
            q16_score_unit: DECODER_RULES.q16_score_unit,
            zero_weight_mass_ratio: 0.5,
            unknown_context_penalty_q16: DECODER_RULES.unknown_context_penalty_q16,
            multi_syllable_length_discount_q16: RUNTIME_RULES.multi_syllable_length_discount_q16,
            incomplete_code_penalty_q16: RUNTIME_RULES.incomplete_code_penalty_q16,
            raw_segment_penalty_q16: 1 << 16,
            max_user_context_weight_percent: DECODER_RULES.max_user_context_weight_percent,
            max_boundary_penalty_units: DECODER_RULES.max_segment_boundary_penalty_units,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OctagramParameters {
    pub q16_per_score_point: f64,
    pub collocation_penalty: f64,
    pub non_collocation_penalty: f64,
    pub weak_collocation_penalty: f64,
    pub rear_penalty: f64,
    pub collocation_min_length: usize,
}
impl Default for OctagramParameters {
    fn default() -> Self {
        Self {
            q16_per_score_point: DECODER_RULES.octagram_q16_per_score_point,
            collocation_penalty: -12.0,
            non_collocation_penalty: -12.0,
            weak_collocation_penalty: -24.0,
            rear_penalty: -18.0,
            collocation_min_length: 3,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LearningParameters {
    pub count_limit: i64,
    pub max_context_entries: usize,
    pub half_life_events: f64,
    pub context_q16_per_log2_point: f64,
    pub default_selection_weight: f64,
    pub changed_default_selection_weight: f64,
    pub permanent_preference_q16: i32,
    pub context_smoothing: f64,
    pub max_pending_events: usize,
    pub event_publication_batch: usize,
    pub sqlite_busy_timeout_ms: u64,
    pub retry_initial_ms: u64,
    pub retry_max_ms: u64,
    pub retry_multiplier: u32,
}
impl Default for LearningParameters {
    fn default() -> Self {
        Self {
            count_limit: 1_000_000,
            max_context_entries: 65_536,
            half_life_events: 1440.0,
            context_q16_per_log2_point: 4096.0,
            default_selection_weight: 1.0,
            changed_default_selection_weight: 2.0,
            permanent_preference_q16: 4096,
            context_smoothing: 1.0,
            max_pending_events: 8192,
            event_publication_batch: 128,
            sqlite_busy_timeout_ms: 100,
            retry_initial_ms: 20,
            retry_max_ms: 1000,
            retry_multiplier: 2,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CacheParameters {
    pub max_beam_ranks: usize,
    pub max_user_bucket_rows: usize,
    pub max_beam_user_scores: usize,
    pub max_correction_scores: usize,
}
impl Default for CacheParameters {
    fn default() -> Self {
        Self {
            max_beam_ranks: 1024,
            max_user_bucket_rows: 65536,
            max_beam_user_scores: 16384,
            max_correction_scores: 8192,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerParameters {
    pub host_reply_timeout_ms: u64,
    pub accept_retry_ms: u64,
    pub frame_timeout_ms: u64,
    pub write_timeout_ms: u64,
    pub shutdown_ack_timeout_ms: u64,
}
impl Default for ServerParameters {
    fn default() -> Self {
        Self {
            host_reply_timeout_ms: 10000,
            accept_retry_ms: 100,
            frame_timeout_ms: 30000,
            write_timeout_ms: 1000,
            shutdown_ack_timeout_ms: 2000,
        }
    }
}

impl EngineParameters {
    pub fn from_json(bytes: &[u8]) -> Result<Self, String> {
        let mut deserializer = serde_json::Deserializer::from_slice(bytes);
        let parameters: Self = serde_path_to_error::deserialize(&mut deserializer)
            .map_err(|error| error.to_string())?;
        deserializer.end().map_err(|error| error.to_string())?;
        parameters.validate()?;
        Ok(parameters)
    }
    pub fn validate(&self) -> Result<(), String> {
        let require = |valid: bool, field: &str, reason: &str| {
            if valid {
                Ok(())
            } else {
                Err(format!("{field}: {reason}"))
            }
        };
        require(
            self.max_correction_edits <= self.pinyin.correction_edit_limit,
            "max_correction_edits",
            "exceeds pinyin.correction_edit_limit",
        )?;
        require(
            (1..=256).contains(&self.pinyin.max_code_length),
            "pinyin.max_code_length",
            "must be in 1..=256 UTF-16 units",
        )?;
        require(
            self.ranking.max_user_context_weight_percent <= 100,
            "ranking.max_user_context_weight_percent",
            "must be at most 100",
        )?;
        require(
            self.user_context_weight_percent <= self.ranking.max_user_context_weight_percent,
            "user_context_weight_percent",
            "must not exceed ranking.max_user_context_weight_percent (at most 100)",
        )?;
        require(
            self.boundary_penalty_units <= self.ranking.max_boundary_penalty_units,
            "boundary_penalty_units",
            "exceeds ranking.max_boundary_penalty_units",
        )?;
        let ascii = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_lowercase());
        for rule in &self.pinyin.abbreviations {
            if let AbbreviationConfig::InitialPrefixes { prefixes } = rule {
                require(
                    prefixes.iter().all(|s| {
                        ascii(s)
                            && PINYIN_RULES
                                .syllables
                                .iter()
                                .any(|syllable| syllable.starts_with(s) && syllable.len() > s.len())
                    }),
                    "pinyin.abbreviations.prefixes",
                    "must be prefixes of canonical syllables",
                )?;
            }
        }
        require(
            self.pinyin
                .deduplicate_letters
                .bytes()
                .all(|b| b.is_ascii_lowercase()),
            "pinyin.deduplicate_letters",
            "must contain lowercase ASCII letters",
        )?;
        let mut keys = std::collections::HashSet::new();
        for row in &self.pinyin.keyboard_rows {
            require(
                ascii(row) && row.bytes().all(|b| keys.insert(b)),
                "pinyin.keyboard_rows",
                "must contain unique lowercase ASCII letters",
            )?;
        }
        for r in &self.pinyin.final_spelling_derivations {
            require(
                !r.initials.is_empty()
                    && ascii(&r.canonical_suffix)
                    && r.initials.iter().all(|s| ascii(s))
                    && r.initials.iter().any(|s| {
                        PINYIN_RULES
                            .syllables
                            .contains(&format!("{}{}", s, r.canonical_suffix).as_str())
                    })
                    && !r.misspellings.is_empty()
                    && r.misspellings.iter().all(|s| ascii(s)),
                "pinyin.final_spelling_derivations",
                "invalid spelling or canonical syllable",
            )?;
        }
        for r in &self.pinyin.initial_spelling_derivations {
            require(
                ascii(&r.typed_initial)
                    && ascii(&r.canonical_initial)
                    && !r.finals.is_empty()
                    && r.finals.iter().all(|s| ascii(s))
                    && r.finals.iter().any(|s| {
                        PINYIN_RULES
                            .syllables
                            .contains(&format!("{}{}", r.canonical_initial, s).as_str())
                    }),
                "pinyin.initial_spelling_derivations",
                "invalid spelling or canonical syllable",
            )?;
        }
        for r in &self.pinyin.missing_vowel_derivations {
            require(
                ascii(&r.initials)
                    && ascii(&r.misspelled_final)
                    && !r.canonical_finals.is_empty()
                    && r.canonical_finals.iter().all(|s| {
                        ascii(s)
                            && PINYIN_RULES
                                .syllables
                                .iter()
                                .any(|syllable| syllable.ends_with(s))
                    }),
                "pinyin.missing_vowel_derivations",
                "invalid spelling or canonical final",
            )?;
        }
        for (valid, field) in [
            (
                self.decoder.max_segment_edges > 0,
                "decoder.max_segment_edges",
            ),
            (
                self.decoder.max_edge_entries > 0,
                "decoder.max_edge_entries",
            ),
            (
                self.decoder.max_prefix_entries > 0,
                "decoder.max_prefix_entries",
            ),
            (
                self.decoder.max_prefix_codes > 0,
                "decoder.max_prefix_codes",
            ),
            (
                self.decoder.max_word_candidates > 0,
                "decoder.max_word_candidates",
            ),
            (
                self.decoder.max_abbreviation_codes > 0,
                "decoder.max_abbreviation_codes",
            ),
            (
                self.decoder.max_spelling_states > 0,
                "decoder.max_spelling_states",
            ),
            (
                self.decoder.max_pinyin_graph_states_per_start > 0,
                "decoder.max_pinyin_graph_states_per_start",
            ),
            (
                self.decoder.max_pinyin_code_matches > 0,
                "decoder.max_pinyin_code_matches",
            ),
            (
                self.decoder.max_learned_words_per_search > 0,
                "decoder.max_learned_words_per_search",
            ),
            (
                self.decoder.paths_per_context > 0,
                "decoder.paths_per_context",
            ),
            (self.decoder.beam_width > 0, "decoder.beam_width"),
            (
                self.decoder.learned_matches_per_start > 0,
                "decoder.learned_matches_per_start",
            ),
            (
                self.octagram.collocation_min_length > 0,
                "octagram.collocation_min_length",
            ),
            (self.learning.count_limit > 0, "learning.count_limit"),
            (
                self.learning.max_context_entries > 0,
                "learning.max_context_entries",
            ),
            (
                self.learning.max_pending_events > 0,
                "learning.max_pending_events",
            ),
            (
                self.learning.event_publication_batch > 0,
                "learning.event_publication_batch",
            ),
            (
                self.learning.retry_initial_ms > 0,
                "learning.retry_initial_ms",
            ),
            (self.learning.retry_max_ms > 0, "learning.retry_max_ms"),
            (
                self.learning.retry_multiplier > 0,
                "learning.retry_multiplier",
            ),
            (
                self.server.host_reply_timeout_ms > 0,
                "server.host_reply_timeout_ms",
            ),
            (self.server.accept_retry_ms > 0, "server.accept_retry_ms"),
            (self.server.frame_timeout_ms > 0, "server.frame_timeout_ms"),
            (self.server.write_timeout_ms > 0, "server.write_timeout_ms"),
            (
                self.server.shutdown_ack_timeout_ms > 0,
                "server.shutdown_ack_timeout_ms",
            ),
            (
                self.decoder.prune_batch_multiplier > 0,
                "decoder.prune_batch_multiplier",
            ),
            (
                self.decoder.prune_batch_minimum > 0,
                "decoder.prune_batch_minimum",
            ),
        ] {
            require(valid, field, "must be positive")?;
        }

        for (value, field) in [
            (
                self.ranking.correction_edit_penalty_q16,
                "ranking.correction_edit_penalty_q16",
            ),
            (
                self.ranking.spelling_abbreviation_penalty_q16,
                "ranking.spelling_abbreviation_penalty_q16",
            ),
            (
                self.ranking.spelling_omission_penalty_q16,
                "ranking.spelling_omission_penalty_q16",
            ),
            (
                self.ranking.partial_prefix_penalty_q16,
                "ranking.partial_prefix_penalty_q16",
            ),
            (
                self.ranking.prefix_completion_penalty_per_letter_q16,
                "ranking.prefix_completion_penalty_per_letter_q16",
            ),
            (
                self.ranking.complete_code_extension_penalty_q16,
                "ranking.complete_code_extension_penalty_q16",
            ),
            (
                self.ranking.segment_boundary_q16_per_unit,
                "ranking.segment_boundary_q16_per_unit",
            ),
            (
                self.ranking.length_bonus_per_character_q16,
                "ranking.length_bonus_per_character_q16",
            ),
            (self.ranking.q16_score_unit, "ranking.q16_score_unit"),
            (
                self.ranking.multi_syllable_length_discount_q16,
                "ranking.multi_syllable_length_discount_q16",
            ),
            (
                self.ranking.incomplete_code_penalty_q16,
                "ranking.incomplete_code_penalty_q16",
            ),
            (
                self.ranking.raw_segment_penalty_q16,
                "ranking.raw_segment_penalty_q16",
            ),
            (
                self.learning.permanent_preference_q16,
                "learning.permanent_preference_q16",
            ),
        ] {
            require(value >= 0, field, "must be nonnegative")?;
        }

        for (value, field) in [
            (
                self.ranking.zero_weight_mass_ratio,
                "ranking.zero_weight_mass_ratio",
            ),
            (self.learning.half_life_events, "learning.half_life_events"),
            (
                self.learning.context_smoothing,
                "learning.context_smoothing",
            ),
        ] {
            require(
                value.is_finite() && value > 0.0,
                field,
                "must be finite and positive",
            )?;
        }

        for (value, field) in [
            (
                self.octagram.q16_per_score_point,
                "octagram.q16_per_score_point",
            ),
            (
                self.learning.context_q16_per_log2_point,
                "learning.context_q16_per_log2_point",
            ),
            (
                self.learning.default_selection_weight,
                "learning.default_selection_weight",
            ),
            (
                self.learning.changed_default_selection_weight,
                "learning.changed_default_selection_weight",
            ),
        ] {
            require(
                value.is_finite() && value >= 0.0,
                field,
                "must be finite and nonnegative",
            )?;
        }
        for (value, field) in [
            (
                self.octagram.collocation_penalty,
                "octagram.collocation_penalty",
            ),
            (
                self.octagram.non_collocation_penalty,
                "octagram.non_collocation_penalty",
            ),
            (
                self.octagram.weak_collocation_penalty,
                "octagram.weak_collocation_penalty",
            ),
            (self.octagram.rear_penalty, "octagram.rear_penalty"),
        ] {
            require(value.is_finite(), field, "must be finite")?;
        }

        require(
            self.learning.sqlite_busy_timeout_ms <= i32::MAX as u64,
            "learning.sqlite_busy_timeout_ms",
            "must be in 0..=2147483647 milliseconds (SQLite signed 32-bit limit)",
        )?;
        require(
            self.learning.max_context_entries <= i64::MAX as usize,
            "learning.max_context_entries",
            "must fit SQLite's signed 64-bit row count",
        )?;
        require(
            self.learning.retry_initial_ms <= self.learning.retry_max_ms,
            "learning.retry_max_ms",
            "must be at least retry_initial_ms",
        )?;
        require(
            self.learning.event_publication_batch <= self.learning.max_pending_events,
            "learning.event_publication_batch",
            "must not exceed max_pending_events",
        )?;

        Ok(())
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    rules_tests!(parameters);
}
