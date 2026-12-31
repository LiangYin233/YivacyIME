//! Persisted engine and extension parameters, independent of algorithms and host services.

use crate::pinyin::PINYIN_RULES;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, LazyLock};

/// Returns the shared default [`EngineParameters`] instance so `Arc::ptr_eq`
/// fast paths succeed across crates.
pub fn default_engine_parameters() -> &'static Arc<EngineParameters> {
    static DEFAULT: LazyLock<Arc<EngineParameters>> =
        LazyLock::new(|| Arc::new(EngineParameters::default()));
    &DEFAULT
}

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
                "pinyin.max_correction_edits: must be <= {}",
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
                "reranker.min_chars: must be in {}..={}",
                Self::MIN_CHARS_LOWER,
                Self::MIN_CHARS_LIMIT
            ));
        }
        if self.min_code_len > Self::MIN_CODE_LEN_LIMIT {
            return Err(format!(
                "reranker.min_code_len: must be <= {}",
                Self::MIN_CODE_LEN_LIMIT
            ));
        }
        if !(Self::MAX_CANDIDATES_LOWER..=Self::MAX_CANDIDATES_LIMIT).contains(&self.max_candidates)
        {
            return Err(format!(
                "reranker.max_candidates: must be in {}..={}",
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
                "learning.max_auto_learn_chars: must be <= {}",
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

/// Candidate output conversion selected by the user.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OpenCcProfile {
    #[default]
    Unchanged,
    S2t,
    S2tw,
    S2twp,
    S2hk,
}

impl OpenCcProfile {
    /// Every supported output profile in canonical order.
    #[cfg(test)]
    pub const ALL: [Self; 5] = [
        Self::Unchanged,
        Self::S2t,
        Self::S2tw,
        Self::S2twp,
        Self::S2hk,
    ];
}

/// Persisted settings that control candidate extensions.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExtensionConfig {
    pub emoji_enabled: bool,
    pub symbol_enabled: bool,
    pub opencc_profile: OpenCcProfile,
}

impl Default for ExtensionConfig {
    fn default() -> Self {
        Self {
            emoji_enabled: true,
            symbol_enabled: true,
            opencc_profile: OpenCcProfile::Unchanged,
        }
    }
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(config);
}
