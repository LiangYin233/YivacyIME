//! Persisted engine parameters, independent of algorithms and host services.
use crate::pinyin::PINYIN_RULES;
use garde::Validate;
use serde::{de::DeserializeOwned, Deserialize, Serialize};

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct EngineParameters {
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
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Validate)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AbbreviationConfig {
    FirstLetter,
    InitialPrefixes {
        #[garde(inner(custom(validate_prefix)))]
        prefixes: Vec<String>,
    },
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinalDerivationConfig {
    pub initials: Vec<String>,
    pub canonical_suffix: String,
    pub misspellings: Vec<String>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InitialDerivationConfig {
    pub typed_initial: String,
    pub canonical_initial: String,
    pub finals: Vec<String>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MissingVowelConfig {
    pub initials: String,
    pub misspelled_final: String,
    pub canonical_finals: Vec<String>,
}

/// Configurable fuzzy-pinyin equivalences, all disabled by default.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct FuzzyPinyinConfig {
    pub zh_z: bool,
    pub ch_c: bool,
    pub sh_s: bool,
    pub an_ang: bool,
    pub en_eng: bool,
    pub in_ing: bool,
    pub n_l: bool,
    pub f_h: bool,
}

impl FuzzyPinyinConfig {
    pub const fn is_any_enabled(&self) -> bool {
        self.zh_z
            || self.ch_c
            || self.sh_s
            || self.an_ang
            || self.en_eng
            || self.in_ing
            || self.n_l
            || self.f_h
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct PinyinParameters {
    #[garde(range(max = self.correction_edit_limit))]
    pub max_correction_edits: u8,
    #[garde(range(min = 1, max = 256))]
    pub max_code_length: usize,
    /// Effective upper bound for `max_correction_edits`. Settings validate
    /// against this field, so the bound never drifts from the configured
    /// document.
    #[garde(skip)]
    pub correction_edit_limit: u8,
    /// Maximum cumulative spelling corrections allowed across one sentence when
    /// the input cannot be segmented cleanly as exact full pinyin.
    #[garde(range(max = 8))]
    pub max_sentence_correction_edits: u8,
    #[garde(dive)]
    pub abbreviations: Vec<AbbreviationConfig>,
    #[garde(skip)]
    pub fuzzy: FuzzyPinyinConfig,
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
impl PinyinParameters {
    pub const DEFAULT_MAX_CODE_LENGTH: usize = 64;
}
impl Default for PinyinParameters {
    fn default() -> Self {
        const RETROFLEX_FINALS: &[&str] = &[
            "a", "e", "i", "u", "ai", "ei", "an", "en", "ou", "uo", "ua", "un", "ui", "uan", "uai",
            "uang", "ang", "eng", "ong",
        ];
        Self {
            max_correction_edits: 1,
            max_code_length: Self::DEFAULT_MAX_CODE_LENGTH,
            correction_edit_limit: 2,
            max_sentence_correction_edits: 4,
            abbreviations: vec![
                AbbreviationConfig::FirstLetter,
                AbbreviationConfig::InitialPrefixes {
                    prefixes: strings(&["zh", "ch", "sh"]),
                },
            ],
            fuzzy: FuzzyPinyinConfig::default(),
            deduplicate_letters: "abcdefghijklmnopqrstuvwxyz".into(),
            keyboard_rows: strings(&["qwertyuiop", "asdfghjkl", "zxcvbnm"]),
            // Active untoned typo derivations from Ice and Wanxiang, mapped back to the
            // dictionary's canonical syllable spellings.
            final_spelling_derivations: vec![
                final_derivation(&["z", "c", "s"], "ha", &["ah"]),
                final_derivation(&["z", "c", "s"], "he", &["eh"]),
                final_derivation(&["z", "c", "s"], "hi", &["ih"]),
                final_derivation(&["z", "c", "s"], "hu", &["uh"]),
                final_derivation(&["w", "g", "h", "k"], "ai", &["ia"]),
                final_derivation(&["q", "j", "x"], "ia", &["ai"]),
                final_derivation(&["w", "t", "f", "g", "h", "k", "z"], "ei", &["ie"]),
                final_derivation(&["j", "q", "x"], "ie", &["ei"]),
                final_derivation(
                    &[
                        "r", "t", "y", "p", "s", "d", "g", "h", "k", "l", "z", "c", "b", "n", "m",
                    ],
                    "ao",
                    &["oa"],
                ),
                final_derivation(&["y", "p", "f", "m"], "ou", &["uo"]),
                final_derivation(
                    &[
                        "w", "r", "t", "y", "p", "s", "d", "f", "g", "h", "k", "l", "z", "c", "b",
                        "n", "m",
                    ],
                    "ang",
                    &["nag", "agn"],
                ),
                final_derivation(
                    &[
                        "w", "r", "t", "p", "s", "d", "f", "g", "h", "k", "l", "z", "c", "b", "n",
                        "m",
                    ],
                    "eng",
                    &["wng", "neg", "egn"],
                ),
                final_derivation(
                    &["q", "t", "y", "p", "d", "j", "l", "x", "b", "n", "m"],
                    "ing",
                    &["nig", "ign"],
                ),
                final_derivation(
                    &["r", "t", "y", "s", "d", "g", "h", "k", "l", "z", "c", "n"],
                    "ong",
                    &["nog", "ogn"],
                ),
                final_derivation(
                    &["q", "t", "p", "d", "j", "l", "x", "b", "n", "m"],
                    "iao",
                    &["ioa", "oia"],
                ),
                final_derivation(&["r", "t", "s", "g", "h", "k", "z", "c"], "ui", &["iu"]),
                final_derivation(&["q", "j", "l", "x", "n", "m"], "iu", &["ui"]),
                final_derivation(&["q", "j", "l", "x", "n"], "iang", &["aing", "inag"]),
                final_derivation(&["g", "k", "h", "zh", "sh"], "ua", &["au"]),
                final_derivation(&["g", "h", "k", "zh", "ch", "sh"], "uai", &["aui", "uia"]),
                final_derivation(
                    &[
                        "q", "r", "t", "y", "s", "d", "g", "h", "j", "k", "l", "z", "x", "c",
                    ],
                    "un",
                    &["nu"],
                ),
                final_derivation(&["n", "l"], "ve", &["eu"]),
                final_derivation(&["y", "j", "q", "x"], "ue", &["eu"]),
                final_derivation(
                    &["g", "h", "k", "zh", "ch", "sh"],
                    "uang",
                    &["aung", "uagn", "unag", "augn"],
                ),
                final_derivation(&["j", "q", "x"], "iong", &["inog", "oing", "iogn", "oign"]),
                final_derivation(PINYIN_RULES.initials, "ong", &["on"]),
                final_derivation(&["t", "l"], "eng", &["en"]),
            ],
            initial_spelling_derivations: vec![
                initial_derivation("hz", "zh", RETROFLEX_FINALS),
                initial_derivation("hc", "ch", RETROFLEX_FINALS),
                initial_derivation("hs", "sh", RETROFLEX_FINALS),
            ],
            missing_vowel_derivations: vec![MissingVowelConfig {
                initials: "qwrtypsdfghjklzxcbnm".into(),
                misspelled_final: "ng".into(),
                canonical_finals: strings(&["ang", "eng", "ing", "ong"]),
            }],
        }
    }
}
fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}
fn final_derivation(
    initials: &[&str],
    canonical_suffix: &str,
    misspellings: &[&str],
) -> FinalDerivationConfig {
    FinalDerivationConfig {
        initials: strings(initials),
        canonical_suffix: canonical_suffix.into(),
        misspellings: strings(misspellings),
    }
}
fn initial_derivation(
    typed_initial: &str,
    canonical_initial: &str,
    finals: &[&str],
) -> InitialDerivationConfig {
    InitialDerivationConfig {
        typed_initial: typed_initial.into(),
        canonical_initial: canonical_initial.into(),
        finals: strings(finals),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct DecoderParameters {
    #[garde(range(min = 1))]
    pub max_segment_edges: usize,
    #[garde(range(min = 1))]
    pub max_edge_entries: usize,
    #[garde(range(min = 1))]
    pub max_octagram_single_syllable_entries: usize,
    #[garde(range(min = 1))]
    pub max_octagram_multi_syllable_entries: usize,
    #[garde(range(min = 1))]
    pub octagram_start_edge_entries: usize,
    #[garde(range(min = 1))]
    pub max_prefix_entries: usize,
    #[garde(range(min = 1))]
    pub max_prefix_codes: usize,
    #[garde(range(min = 1))]
    pub max_word_candidates: usize,
    #[garde(range(min = 1))]
    pub max_sentence_candidates: usize,
    #[garde(range(min = 1))]
    pub max_partial_word_candidates: usize,
    #[garde(range(min = 1))]
    pub max_prefix_candidates: usize,
    #[garde(skip)]
    pub max_correction_candidates: usize,
    #[garde(range(min = 1))]
    pub words_before_single_chars: usize,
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
    pub octagram_start_beam_width: usize,
    #[garde(range(min = 1))]
    pub prune_batch_multiplier: usize,
    #[garde(range(min = 1))]
    pub prune_batch_minimum: usize,
    #[garde(range(min = 1))]
    pub learned_matches_per_start: usize,
}
impl DecoderParameters {
    pub const DEFAULT: Self = Self {
        max_segment_edges: 256,
        max_edge_entries: 16,
        max_octagram_single_syllable_entries: 64,
        max_octagram_multi_syllable_entries: 32,
        octagram_start_edge_entries: 24,
        max_prefix_entries: 16,
        max_prefix_codes: 64,
        max_word_candidates: 32,
        max_sentence_candidates: 16,
        max_partial_word_candidates: 10,
        max_prefix_candidates: 8,
        max_correction_candidates: 4,
        words_before_single_chars: 5,
        max_abbreviation_codes: 64,
        max_spelling_states: 4_096,
        max_pinyin_graph_states_per_start: 4_096,
        max_pinyin_code_matches: 4_096,
        max_learned_words_per_search: 256,
        paths_per_context: 2,
        beam_width: 48,
        octagram_start_beam_width: 64,
        prune_batch_multiplier: 2,
        prune_batch_minimum: 32,
        learned_matches_per_start: 1,
    };
}
impl Default for DecoderParameters {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct RankingParameters {
    #[garde(range(max = self.max_user_context_weight_percent))]
    pub user_context_weight_percent: u8,
    #[garde(range(max = self.max_boundary_penalty_units))]
    pub boundary_penalty_units: u8,
    #[garde(range(max = self.max_boundary_penalty_units))]
    pub octagram_boundary_penalty_units: u8,
    #[garde(range(min = 0))]
    pub correction_edit_penalty_q16: i32,
    #[garde(range(min = 0))]
    pub full_spelling_correction_edit_penalty_q16: i32,
    #[garde(range(min = 0))]
    pub embedded_literal_penalty_q16: i32,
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
impl RankingParameters {
    pub const DEFAULT: Self = Self {
        user_context_weight_percent: 20,
        boundary_penalty_units: 32,
        octagram_boundary_penalty_units: 24,
        correction_edit_penalty_q16: 34_087,
        full_spelling_correction_edit_penalty_q16: 81_920,
        embedded_literal_penalty_q16: 131_072,
        spelling_abbreviation_penalty_q16: 2_048,
        spelling_omission_penalty_q16: 1 << 12,
        partial_prefix_penalty_q16: 1 << 12,
        prefix_completion_penalty_per_letter_q16: 1 << 8,
        complete_code_extension_penalty_q16: 1 << 16,
        segment_boundary_q16_per_unit: 1_024,
        length_bonus_per_character_q16: 2_048,
        length_bonus_character_limit: 8,
        q16_score_unit: 4_096,
        zero_weight_mass_ratio: 0.5,
        unknown_context_penalty_q16: -196_608,
        multi_syllable_length_discount_q16: 4_096,
        incomplete_code_penalty_q16: 131_072,
        raw_segment_penalty_q16: 1 << 16,
        max_user_context_weight_percent: 50,
        max_boundary_penalty_units: 64,
    };
}
impl Default for RankingParameters {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct OctagramParameters {
    #[garde(skip)]
    pub context_enabled: bool,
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
impl OctagramParameters {
    pub const DEFAULT: Self = Self {
        context_enabled: true,
        q16_per_score_point: 2_560.0,
        collocation_penalty: -12.0,
        non_collocation_penalty: -12.0,
        weak_collocation_penalty: -24.0,
        rear_penalty: -18.0,
        collocation_min_length: 3,
    };
}
impl Default for OctagramParameters {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(default, deny_unknown_fields)]
pub struct LearningParameters {
    #[garde(skip)]
    pub enabled: bool,
    #[garde(range(min = 1))]
    pub count_limit: i64,
    #[garde(range(min = 1, max = i64::MAX as usize))]
    pub max_context_entries: usize,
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
impl LearningParameters {
    pub const DEFAULT: Self = Self {
        enabled: true,
        count_limit: 1_000_000,
        max_context_entries: 65_536,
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
    };

    pub fn validate(&self) -> Result<(), String> {
        Validate::validate(self).map_err(|report| report.to_string())
    }
}
impl Default for LearningParameters {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CacheParameters {
    pub max_beam_ranks: usize,
    pub max_user_bucket_rows: usize,
    pub max_beam_user_scores: usize,
    pub max_correction_scores: usize,
}
impl CacheParameters {
    pub const DEFAULT: Self = Self {
        max_beam_ranks: 1024,
        max_user_bucket_rows: 65536,
        max_beam_user_scores: 16384,
        max_correction_scores: 8192,
    };
}
impl Default for CacheParameters {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// Parses a strict JSON configuration document and validates it with `garde`.
pub fn parse_validated_json<T>(bytes: &[u8]) -> Result<T, String>
where
    T: DeserializeOwned + Validate<Context = ()>,
{
    let mut deserializer = serde_json::Deserializer::from_slice(bytes);
    let value: T =
        serde_path_to_error::deserialize(&mut deserializer).map_err(|error| error.to_string())?;
    deserializer.end().map_err(|error| error.to_string())?;
    Validate::validate(&value).map_err(|report| report.to_string())?;
    Ok(value)
}

impl EngineParameters {
    pub fn from_json(bytes: &[u8]) -> Result<Self, String> {
        parse_validated_json(bytes)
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
    yivacy_tests!(parameters);
}
