//! Persisted engine parameters, independent of algorithms and host services.
use crate::{
    decoder::DECODER_RULES,
    pinyin::{AbbreviationRule, PINYIN_RULES},
    runtime::RUNTIME_RULES,
};
use garde::Validate;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct EngineParameters {
    #[garde(skip)]
    pub learning_enabled: bool,
    #[garde(range(max = self.pinyin.correction_edit_limit))]
    pub max_correction_edits: u8,
    #[garde(range(max = self.ranking.max_user_context_weight_percent))]
    pub user_context_weight_percent: u8,
    #[garde(range(max = self.ranking.max_boundary_penalty_units))]
    pub boundary_penalty_units: u8,
    #[garde(dive)]
    pub pinyin: PinyinParameters,
    #[garde(dive)]
    pub decoder: DecoderParameters,
    #[garde(dive)]
    pub ranking: RankingParameters,
    #[garde(dive)]
    pub octagram: OctagramParameters,
    #[garde(dive)]
    pub learning: LearningParameters,
    #[garde(skip)]
    pub cache: CacheParameters,
    #[garde(dive)]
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AbbreviationConfig {
    FirstLetter,
    InitialPrefixes {
        #[garde(inner(custom(validate_prefix)))]
        prefixes: Vec<String>,
    },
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct PinyinParameters {
    #[garde(range(min = 1, max = 256))]
    pub max_code_length: usize,
    #[garde(skip)]
    pub correction_edit_limit: u8,
    #[garde(dive)]
    pub abbreviations: Vec<AbbreviationConfig>,
    #[garde(custom(validate_keyboard_rows))]
    pub keyboard_rows: Vec<String>,
    #[garde(custom(validate_letters))]
    pub deduplicate_letters: String,
    #[garde(inner(custom(validate_final_derivation)))]
    pub final_spelling_derivations: Vec<FinalDerivationConfig>,
    #[garde(inner(custom(validate_initial_derivation)))]
    pub initial_spelling_derivations: Vec<InitialDerivationConfig>,
    #[garde(inner(custom(validate_missing_vowel)))]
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct DecoderParameters {
    #[garde(range(min = 1))]
    pub max_segment_edges: usize,
    #[garde(range(min = 1))]
    pub max_edge_entries: usize,
    #[garde(range(min = 1))]
    pub max_prefix_entries: usize,
    #[garde(range(min = 1))]
    pub max_prefix_codes: usize,
    #[garde(range(min = 1))]
    pub max_word_candidates: usize,
    #[garde(skip)]
    pub max_correction_candidates: usize,
    #[garde(range(min = 1))]
    pub max_abbreviation_codes: usize,
    #[garde(range(min = 1))]
    pub max_spelling_states: usize,
    #[garde(range(min = 1))]
    pub max_pinyin_graph_states_per_start: usize,
    #[garde(range(min = 1))]
    pub max_pinyin_code_matches: usize,
    #[garde(range(min = 1))]
    pub max_learned_words_per_search: usize,
    #[garde(range(min = 1))]
    pub paths_per_context: usize,
    #[garde(range(min = 1))]
    pub beam_width: usize,
    #[garde(range(min = 1))]
    pub prune_batch_multiplier: usize,
    #[garde(range(min = 1))]
    pub prune_batch_minimum: usize,
    #[garde(range(min = 1))]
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct RankingParameters {
    #[garde(range(min = 0))]
    pub correction_edit_penalty_q16: i32,
    #[garde(range(min = 0))]
    pub spelling_abbreviation_penalty_q16: i32,
    #[garde(range(min = 0))]
    pub spelling_omission_penalty_q16: i32,
    #[garde(range(min = 0))]
    pub partial_prefix_penalty_q16: i32,
    #[garde(range(min = 0))]
    pub prefix_completion_penalty_per_letter_q16: i32,
    #[garde(range(min = 0))]
    pub complete_code_extension_penalty_q16: i32,
    #[garde(range(min = 0))]
    pub segment_boundary_q16_per_unit: i32,
    #[garde(range(min = 0))]
    pub length_bonus_per_character_q16: i32,
    #[garde(skip)]
    pub length_bonus_character_limit: usize,
    #[garde(range(min = 0))]
    pub q16_score_unit: i32,
    #[garde(custom(finite_positive))]
    pub zero_weight_mass_ratio: f64,
    #[garde(skip)]
    pub unknown_context_penalty_q16: i32,
    #[garde(range(min = 0))]
    pub multi_syllable_length_discount_q16: i32,
    #[garde(range(min = 0))]
    pub incomplete_code_penalty_q16: i32,
    #[garde(range(min = 0))]
    pub raw_segment_penalty_q16: i32,
    #[garde(range(max = 100))]
    pub max_user_context_weight_percent: u8,
    #[garde(skip)]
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct OctagramParameters {
    #[garde(custom(finite_nonnegative))]
    pub q16_per_score_point: f64,
    #[garde(custom(finite))]
    pub collocation_penalty: f64,
    #[garde(custom(finite))]
    pub non_collocation_penalty: f64,
    #[garde(custom(finite))]
    pub weak_collocation_penalty: f64,
    #[garde(custom(finite))]
    pub rear_penalty: f64,
    #[garde(range(min = 1))]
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct LearningParameters {
    #[garde(range(min = 1))]
    pub count_limit: i64,
    #[garde(range(min = 1, max = i64::MAX as usize))]
    pub max_context_entries: usize,
    #[garde(custom(finite_positive))]
    pub half_life_events: f64,
    #[garde(custom(finite_nonnegative))]
    pub context_q16_per_log2_point: f64,
    #[garde(custom(finite_nonnegative))]
    pub default_selection_weight: f64,
    #[garde(custom(finite_nonnegative))]
    pub changed_default_selection_weight: f64,
    #[garde(range(min = 0))]
    pub permanent_preference_q16: i32,
    #[garde(custom(finite_positive))]
    pub context_smoothing: f64,
    #[garde(range(min = 1))]
    pub max_pending_events: usize,
    #[garde(range(min = 1, max = self.max_pending_events))]
    pub event_publication_batch: usize,
    #[garde(range(max = i32::MAX as u64))]
    pub sqlite_busy_timeout_ms: u64,
    #[garde(range(min = 1))]
    pub retry_initial_ms: u64,
    #[garde(range(min = self.retry_initial_ms.max(1)))]
    pub retry_max_ms: u64,
    #[garde(range(min = 1))]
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

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct ServerParameters {
    #[garde(range(min = 1))]
    pub host_reply_timeout_ms: u64,
    #[garde(range(min = 1))]
    pub accept_retry_ms: u64,
    #[garde(range(min = 1))]
    pub frame_timeout_ms: u64,
    #[garde(range(min = 1))]
    pub write_timeout_ms: u64,
    #[garde(range(min = 1))]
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
        Validate::validate(self).map_err(|report| report.to_string())
    }
}

fn require(valid: bool, reason: &str) -> garde::Result {
    if valid {
        Ok(())
    } else {
        Err(garde::Error::new(reason))
    }
}

fn ascii_word(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_lowercase())
}

fn validate_prefix(value: &str, _: &()) -> garde::Result {
    require(
        ascii_word(value)
            && PINYIN_RULES
                .syllables
                .iter()
                .any(|syllable| syllable.starts_with(value) && syllable.len() > value.len()),
        "must be a prefix of a canonical syllable",
    )
}

fn validate_letters(value: &str, _: &()) -> garde::Result {
    require(
        value.bytes().all(|b| b.is_ascii_lowercase()),
        "must contain lowercase ASCII letters",
    )
}

fn validate_keyboard_rows(rows: &[String], _: &()) -> garde::Result {
    let mut keys = std::collections::HashSet::new();
    require(
        rows.iter()
            .all(|row| ascii_word(row) && row.bytes().all(|b| keys.insert(b))),
        "must contain unique lowercase ASCII letters",
    )
}

fn validate_final_derivation(rule: &FinalDerivationConfig, _: &()) -> garde::Result {
    require(
        !rule.initials.is_empty()
            && ascii_word(&rule.canonical_suffix)
            && rule.initials.iter().all(|s| ascii_word(s))
            && rule.initials.iter().any(|s| {
                PINYIN_RULES
                    .syllables
                    .contains(&format!("{}{}", s, rule.canonical_suffix).as_str())
            })
            && !rule.misspellings.is_empty()
            && rule.misspellings.iter().all(|s| ascii_word(s)),
        "invalid spelling or canonical syllable",
    )
}

fn validate_initial_derivation(rule: &InitialDerivationConfig, _: &()) -> garde::Result {
    require(
        ascii_word(&rule.typed_initial)
            && ascii_word(&rule.canonical_initial)
            && !rule.finals.is_empty()
            && rule.finals.iter().all(|s| ascii_word(s))
            && rule.finals.iter().any(|s| {
                PINYIN_RULES
                    .syllables
                    .contains(&format!("{}{}", rule.canonical_initial, s).as_str())
            }),
        "invalid spelling or canonical syllable",
    )
}

fn validate_missing_vowel(rule: &MissingVowelConfig, _: &()) -> garde::Result {
    require(
        ascii_word(&rule.initials)
            && ascii_word(&rule.misspelled_final)
            && !rule.canonical_finals.is_empty()
            && rule.canonical_finals.iter().all(|s| {
                ascii_word(s)
                    && PINYIN_RULES
                        .syllables
                        .iter()
                        .any(|syllable| syllable.ends_with(s))
            }),
        "invalid spelling or canonical final",
    )
}

fn finite(value: &f64, _: &()) -> garde::Result {
    require(value.is_finite(), "must be finite")
}

fn finite_positive(value: &f64, _: &()) -> garde::Result {
    require(
        value.is_finite() && *value > 0.0,
        "must be finite and positive",
    )
}

fn finite_nonnegative(value: &f64, _: &()) -> garde::Result {
    require(
        value.is_finite() && *value >= 0.0,
        "must be finite and nonnegative",
    )
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    rules_tests!(parameters);
}
