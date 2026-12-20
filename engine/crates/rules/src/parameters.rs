//! Persisted engine parameters, independent of algorithms and host services.
use crate::pinyin::PINYIN_RULES;
use serde::{Deserialize, Serialize};

/// Tunable user-facing engine parameters persisted in `engine.json`.
#[derive(Clone, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct EngineParameters {
    pub pinyin: PinyinParameters,
    pub octagram: OctagramParameters,
    pub reranker: RerankerParameters,
    pub learning: LearningParameters,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum AbbreviationConfig {
    FirstLetter,
    InitialPrefixes { prefixes: Vec<String> },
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

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PinyinParameters {
    pub max_correction_edits: u8,
    pub abbreviations: Vec<AbbreviationConfig>,
    pub fuzzy: FuzzyPinyinConfig,
}

impl PinyinParameters {
    pub const DEFAULT_MAX_CODE_LENGTH: usize = 64;
    pub const CORRECTION_EDIT_LIMIT: u8 = 2;
    pub const MAX_SENTENCE_CORRECTION_EDITS: u8 = 4;

    pub fn validate(&self) -> Result<(), String> {
        if self.max_correction_edits > Self::CORRECTION_EDIT_LIMIT {
            return Err(format!(
                "pinyin.max_correction_edits must be <= {}",
                Self::CORRECTION_EDIT_LIMIT
            ));
        }
        for rule in &self.abbreviations {
            if let AbbreviationConfig::InitialPrefixes { prefixes } = rule {
                for prefix in prefixes {
                    if !is_valid_abbreviation_prefix(prefix) {
                        return Err(format!(
                            "pinyin.abbreviations: '{prefix}' must be a prefix of a canonical syllable"
                        ));
                    }
                }
            }
        }
        Ok(())
    }
}

impl Default for PinyinParameters {
    fn default() -> Self {
        Self {
            max_correction_edits: 1,
            abbreviations: vec![
                AbbreviationConfig::FirstLetter,
                AbbreviationConfig::InitialPrefixes {
                    prefixes: vec!["zh".into(), "ch".into(), "sh".into()],
                },
            ],
            fuzzy: FuzzyPinyinConfig::default(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OctagramParameters {
    pub context_enabled: bool,
}

impl OctagramParameters {
    pub const DEFAULT: Self = Self {
        context_enabled: true,
    };
}

impl Default for OctagramParameters {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RerankerParameters {
    pub enabled: bool,
    /// Conditions candidate scoring on the session's recently committed text.
    pub context_enabled: bool,
    pub min_chars: u8,
    pub min_code_len: u8,
    pub max_candidates: u8,
}

impl RerankerParameters {
    pub const MIN_CHARS_LOWER: u8 = 2;
    pub const MIN_CHARS_LIMIT: u8 = 32;
    pub const MIN_CODE_LEN_LIMIT: u8 = 64;
    pub const MAX_CANDIDATES_LOWER: u8 = 2;
    pub const MAX_CANDIDATES_LIMIT: u8 = 50;

    pub const DEFAULT: Self = Self {
        enabled: true,
        context_enabled: true,
        min_chars: 4,
        min_code_len: 12,
        max_candidates: 20,
    };

    pub fn validate(&self) -> Result<(), String> {
        if !(Self::MIN_CHARS_LOWER..=Self::MIN_CHARS_LIMIT).contains(&self.min_chars) {
            return Err(format!(
                "reranker.min_chars must be in {}..={}",
                Self::MIN_CHARS_LOWER,
                Self::MIN_CHARS_LIMIT
            ));
        }
        if self.min_code_len > Self::MIN_CODE_LEN_LIMIT {
            return Err(format!(
                "reranker.min_code_len must be <= {}",
                Self::MIN_CODE_LEN_LIMIT
            ));
        }
        if !(Self::MAX_CANDIDATES_LOWER..=Self::MAX_CANDIDATES_LIMIT).contains(&self.max_candidates)
        {
            return Err(format!(
                "reranker.max_candidates must be in {}..={}",
                Self::MAX_CANDIDATES_LOWER,
                Self::MAX_CANDIDATES_LIMIT
            ));
        }
        Ok(())
    }
}

impl Default for RerankerParameters {
    fn default() -> Self {
        Self::DEFAULT
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LearningParameters {
    pub enabled: bool,
    pub max_auto_learn_chars: u8,
}

impl LearningParameters {
    pub const MAX_AUTO_LEARN_CHARS_LIMIT: u8 = 32;

    pub const DEFAULT: Self = Self {
        enabled: true,
        max_auto_learn_chars: 6,
    };

    pub fn validate(&self) -> Result<(), String> {
        if self.max_auto_learn_chars > Self::MAX_AUTO_LEARN_CHARS_LIMIT {
            return Err(format!(
                "learning.max_auto_learn_chars must be <= {}",
                Self::MAX_AUTO_LEARN_CHARS_LIMIT
            ));
        }
        Ok(())
    }
}

impl Default for LearningParameters {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl EngineParameters {
    pub fn validate_parts(
        pinyin: &PinyinParameters,
        _octagram: &OctagramParameters,
        reranker: &RerankerParameters,
        learning: &LearningParameters,
    ) -> Result<(), String> {
        pinyin.validate()?;
        reranker.validate()?;
        learning.validate()
    }

    pub fn validate(&self) -> Result<(), String> {
        Self::validate_parts(&self.pinyin, &self.octagram, &self.reranker, &self.learning)
    }
}

fn is_valid_abbreviation_prefix(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|b| b.is_ascii_lowercase())
        && PINYIN_RULES
            .syllables
            .iter()
            .any(|syllable| syllable.starts_with(value) && syllable.len() > value.len())
}

/// Internal beam search and recall budget constants.
pub mod decoder_defaults {
    pub const MAX_SEGMENT_EDGES: usize = 256;
    pub const MAX_EDGE_ENTRIES: usize = 16;
    /// Expanded bucket depth for high-conflict edges whose tail ranks are close.
    pub const EXTENDED_EDGE_ENTRIES: usize = 24;
    /// Maximum static score gap between ranks 16 and 24 that enables extension.
    pub const EDGE_ENTRY_EXTENSION_GAP_Q16: i32 = 8_192;
    pub const MAX_OCTAGRAM_SINGLE_SYLLABLE_ENTRIES: usize = 24;
    pub const MAX_OCTAGRAM_MULTI_SYLLABLE_ENTRIES: usize = 24;
    pub const OCTAGRAM_START_EDGE_ENTRIES: usize = 24;
    pub const MAX_PREFIX_ENTRIES: usize = 16;
    pub const MAX_PREFIX_CODES: usize = 64;
    pub const MAX_BEAM_CANDIDATES: usize = 32;
    /// Extra complete paths reserved for correction candidates in the beam.
    pub const MAX_BEAM_CORRECTION_CANDIDATES: usize = 4;
    pub const LONG_SENTENCE_MIN_SYLLABLES: usize = 6;
    /// Reranked composed sentences kept for long queries before the pagination tail.
    pub const MAX_LONG_SENTENCE_CANDIDATES: usize = 4;
    /// Default composed-sentence cap when a short query has no rerank channel.
    pub const MAX_SHORT_SENTENCE_CANDIDATES: usize = 5;
    /// Composed sentences exposed to the Variant and Contextual rerank channels.
    pub const RERANK_SHORT_SENTENCE_CANDIDATES: usize = MAX_BEAM_CANDIDATES;
    /// Leading composed sentences Variant and Contextual reranking may reorder;
    /// keeping this at the old short quota preserves the first page as the pagination pool grows.
    pub const RERANK_SHORT_SENTENCE_INPUT_CANDIDATES: usize = 6;
    pub const MAX_PARTIAL_WORD_CANDIDATES: usize = 10;
    pub const MAX_PREFIX_CANDIDATES: usize = 8;
    pub const MAX_CORRECTION_CANDIDATES: usize = 16;
    /// At most this many correction candidates share the same decoded first word.
    pub const MAX_CORRECTION_CANDIDATES_PER_FIRST_WORD: usize = 2;
    /// At most this many correction candidates share a first word and corrected span.
    pub const MAX_CORRECTION_CANDIDATES_PER_EDIT_POSITION: usize = 2;
    pub const WORDS_BEFORE_SINGLE_CHARS: usize = 5;
    pub const MAX_ABBREVIATION_CODES: usize = 64;
    pub const MAX_SPELLING_STATES: usize = 4_096;
    pub const MAX_PINYIN_GRAPH_STATES_PER_START: usize = 4_096;
    pub const MAX_PINYIN_CODE_MATCHES: usize = 4_096;
    pub const MAX_LEARNED_WORDS_PER_SEARCH: usize = 256;
    pub const PATHS_PER_CONTEXT: usize = 2;
    pub const BEAM_WIDTH: usize = 24;
    /// Inputs at least this long use a wider intermediate beam.
    pub const LONG_SENTENCE_BEAM_MIN_CODE_LEN: usize = 20;
    /// Inputs at least this long use the widest intermediate beam.
    pub const VERY_LONG_SENTENCE_BEAM_MIN_CODE_LEN: usize = 30;
    pub const LONG_SENTENCE_BEAM_WIDTH: usize = 32;
    pub const VERY_LONG_SENTENCE_BEAM_WIDTH: usize = 40;
    pub const LAST_WORD_LIMIT: usize = 8;
    pub const OCTAGRAM_START_BEAM_WIDTH: usize = 40;
    pub const PRUNE_BATCH_MULTIPLIER: usize = 2;
    pub const PRUNE_BATCH_MINIMUM: usize = 32;
    pub const LEARNED_MATCHES_PER_START: usize = 1;
    pub const FULL_SPELLING_CORRECTION_MAX_LEN: usize = 10;
    /// Confident full-spelling inputs up to this length still keep one local
    /// correction edit around fragile tokens.
    pub const CONFIDENT_LOCAL_CORRECTION_MAX_LEN: usize = 16;
    pub const MAX_FULL_SPELLING_ABBREVIATION_LEN: usize = 12;
    /// Lower bound of the margin-gated mid/short rerank channel.
    pub const SHORT_RERANK_MIN_CODE_LEN: usize = 10;
    /// Candidate cap for the margin-gated mid/short rerank channel.
    pub const SHORT_RERANK_MAX_CANDIDATES: usize = 5;
    /// Minimum display length for candidates reranked in the mid/short channel.
    pub const SHORT_RERANK_MIN_CHARS: usize = 3;

    /// Returns the intermediate beam width for an input of `code_len` letters.
    pub const fn beam_width_for_code_len(code_len: usize) -> usize {
        if code_len >= VERY_LONG_SENTENCE_BEAM_MIN_CODE_LEN {
            VERY_LONG_SENTENCE_BEAM_WIDTH
        } else if code_len >= LONG_SENTENCE_BEAM_MIN_CODE_LEN {
            LONG_SENTENCE_BEAM_WIDTH
        } else {
            BEAM_WIDTH
        }
    }
}

/// Internal Q16 scoring weights and penalties.
pub mod ranking_defaults {
    pub const PREDICTION_USER_BIGRAM_ALPHA: f32 = 0.35;
    pub const USER_CONTEXT_WEIGHT_PERCENT: u8 = 20;
    pub const BOUNDARY_PENALTY_UNITS: u8 = 20;
    pub const ASCII_BOUNDARY_PENALTY_UNITS: u8 = 32;
    pub const OCTAGRAM_BOUNDARY_PENALTY_UNITS: u8 = 56;
    /// Milder boundary baseline when Octagram has no positive collocation support.
    pub const OCTAGRAM_MISS_BOUNDARY_PENALTY_UNITS: u8 = 28;
    pub const CORRECTION_EDIT_PENALTY_Q16: i32 = 34_087;
    pub const FULL_SPELLING_CORRECTION_EDIT_PENALTY_Q16: i32 = 81_920;
    /// A single-syllable full-spelling token is fragile below this share of
    /// dictionary mass (about 2^-14.9, normalized from the former weight 40k).
    pub const FRAGILE_SINGLE_SYLLABLE_LOG2_MASS_Q16: i32 = -61_179;
    /// A two-syllable compound is fragile below this share of dictionary mass
    /// (about 2^-14.4, normalized from the former weight 60k).
    pub const FRAGILE_COMPOUND_LOG2_MASS_Q16: i32 = -58_783;
    /// A whole-input dictionary word only proves confidence above this mass share.
    pub const WHOLE_SPAN_CONFIDENT_LOG2_MASS_Q16: i32 = -106_000;
    pub const EMBEDDED_LITERAL_PENALTY_Q16: i32 = 131_072;
    pub const SPELLING_ABBREVIATION_PENALTY_Q16: i32 = 2_048;
    pub const SPELLING_OMISSION_PENALTY_Q16: i32 = 1 << 12;
    pub const PARTIAL_PREFIX_PENALTY_Q16: i32 = 1 << 12;
    pub const PREFIX_COMPLETION_PENALTY_PER_LETTER_Q16: i32 = 1 << 8;
    pub const COMPLETE_CODE_EXTENSION_PENALTY_Q16: i32 = 1 << 16;
    pub const SEGMENT_BOUNDARY_Q16_PER_UNIT: i32 = 1_024;
    pub const Q16_SCORE_UNIT: i32 = 4_096;
    pub const ZERO_WEIGHT_MASS_RATIO: f64 = 0.5;
    pub const INCOMPLETE_CODE_PENALTY_Q16: i32 = 131_072;
    pub const MAX_USER_CONTEXT_WEIGHT_PERCENT: u8 = 50;
    pub const MAX_BOUNDARY_PENALTY_UNITS: u8 = 64;
    pub const JUNK_SENTENCE_MARGIN_Q16: i32 = 65_536;
    /// Wider margin when reranking or scoring can use surrounding context.
    pub const CONTEXTUAL_JUNK_SENTENCE_MARGIN_Q16: i32 = 98_304;
    pub const PENALIZED_EMBEDDED_ASCII_MARGIN_Q16: i32 = 53_248;
    /// Top-2 engine score gap at or below which the mid/short channel reranks.
    pub const SHORT_RERANK_MARGIN_Q16: i32 = 8_192;
    pub const AMBIGUOUS_SEAM_PENALTY_Q16: i32 = 2_048;
    pub const FUNCTION_WORD_BONUS_Q16: i32 = 12_288;
    pub const OCTAGRAM_FUNCTION_WORD_BONUS_Q16: i32 = 8_192;
}

/// Internal Octagram collocation scaling constants.
pub mod octagram_defaults {
    pub const Q16_PER_SCORE_POINT: f64 = 2_560.0;
    pub const COLLOCATION_PENALTY: f64 = -12.0;
    pub const NON_COLLOCATION_PENALTY: f64 = -12.0;
    pub const WEAK_COLLOCATION_PENALTY: f64 = -24.0;
    pub const REAR_PENALTY: f64 = -18.0;
    pub const COLLOCATION_MIN_LENGTH: usize = 3;
}

/// Internal user learning storage and scoring constants.
pub mod learning_defaults {
    pub const COUNT_LIMIT: i64 = 1_000_000;
    pub const MAX_CONTEXT_ENTRIES: usize = 65_536;
    pub const DECAY_INTERVAL_EVENTS: u64 = 512;
    pub const DECAY_FACTOR: f64 = 0.95;
    pub const MIN_EFFECTIVE_FREQUENCY: f64 = 1e-3;
    pub const CONTEXT_EVICTION_BATCH_PERCENT: usize = 5;
    pub const CONTEXT_Q16_PER_LOG2_POINT: f64 = 4096.0;
    pub const DEFAULT_SELECTION_WEIGHT: f64 = 1.0;
    pub const CHANGED_DEFAULT_SELECTION_WEIGHT: f64 = 2.0;
    pub const PERMANENT_PREFERENCE_Q16: i32 = 4096;
    pub const SHORT_PHRASE_PROMOTION_MAX_CHARS: usize = 4;
    pub const SHORT_PHRASE_PROMOTION_THRESHOLD: i64 = 2;
    pub const LONG_PHRASE_PROMOTION_THRESHOLD: i64 = 3;
    pub const CONTEXT_SMOOTHING: f64 = 1.0;
    pub const MAX_PENDING_EVENTS: usize = 8192;
    pub const EVENT_PUBLICATION_BATCH: usize = 128;
    pub const SQLITE_BUSY_TIMEOUT_MS: u64 = 100;
    pub const RETRY_INITIAL_MS: u64 = 20;
    pub const RETRY_MAX_MS: u64 = 1000;
    pub const RETRY_MULTIPLIER: u32 = 2;
}

/// Internal per-refresh decoder cache limits.
pub mod cache_defaults {
    pub const MAX_BEAM_RANKS: usize = 1024;
    pub const MAX_STATIC_BEAM_RANKS: usize = 2048;
    pub const MAX_USER_BUCKET_ROWS: usize = 65536;
    pub const MAX_BEAM_USER_SCORES: usize = 16384;
    pub const MAX_OCTAGRAM_CONTEXTS: usize = 8192;
    pub const MAX_PREPARED_BUCKETS: usize = 2048;
    /// Maximum number of retained incremental beam prefix snapshots per session.
    pub const MAX_PREFIX_SNAPSHOTS: usize = 16;
    /// Soft cap on deduplicated memory retained across beam prefix snapshots.
    pub const MAX_PREFIX_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;
    /// Maximum number of retained segmentation analyses for backspace reuse.
    pub const MAX_ANALYSIS_SNAPSHOTS: usize = 16;
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(parameters);
}
