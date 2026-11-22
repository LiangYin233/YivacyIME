//! Compiled runtime spelling rules consumed by pinyin graphs and dictionary queries.

use crate::correction::build_one_edit_table;
use crate::PINYIN_RULES;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock};
use yivacy_rules::{
    AbbreviationConfig, EngineParameters, FinalDerivationConfig, InitialDerivationConfig,
    MissingVowelConfig,
};

/// Compiled runtime spelling rules consumed by pinyin graphs and dictionary queries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpellingRules {
    pub(crate) correction_edit_limit: u8,
    max_sentence_correction_edits: u8,
    abbreviation_configs: Vec<AbbreviationConfig>,
    pub(crate) keyboard_rows: Vec<String>,
    pub(crate) deduplicate_letters: String,
    pub(crate) final_spelling_derivations: Vec<FinalDerivationConfig>,
    pub(crate) initial_spelling_derivations: Vec<InitialDerivationConfig>,
    pub(crate) missing_vowel_derivations: Vec<MissingVowelConfig>,
    pub(crate) spelling_abbreviation_penalty_q16: i32,
    pub(crate) spelling_omission_penalty_q16: i32,
    pub(crate) partial_prefix_penalty_q16: i32,
    pub(crate) abbreviations: BTreeMap<String, Vec<String>>,
    pub(crate) one_edit_variants: HashMap<String, Vec<(String, i32)>>,
}

impl SpellingRules {
    /// Builds runtime spelling and correction tables from `parameters`.
    pub fn new(parameters: &EngineParameters) -> Self {
        let mut abbreviations = BTreeMap::<String, Vec<String>>::new();
        for syllable in PINYIN_RULES.syllables.iter().copied() {
            Self::visit_prefixes(&parameters.pinyin.abbreviations, syllable, |length| {
                abbreviations
                    .entry(syllable[..length].into())
                    .or_default()
                    .push(syllable.into());
            });
        }
        for targets in abbreviations.values_mut() {
            targets.sort();
            targets.dedup();
        }
        let one_edit_variants = build_one_edit_table(parameters, &abbreviations);
        Self {
            correction_edit_limit: parameters.pinyin.correction_edit_limit,
            max_sentence_correction_edits: parameters.pinyin.max_sentence_correction_edits,
            abbreviation_configs: parameters.pinyin.abbreviations.clone(),
            keyboard_rows: parameters.pinyin.keyboard_rows.clone(),
            deduplicate_letters: parameters.pinyin.deduplicate_letters.clone(),
            final_spelling_derivations: parameters.pinyin.final_spelling_derivations.clone(),
            initial_spelling_derivations: parameters.pinyin.initial_spelling_derivations.clone(),
            missing_vowel_derivations: parameters.pinyin.missing_vowel_derivations.clone(),
            spelling_abbreviation_penalty_q16: parameters.ranking.spelling_abbreviation_penalty_q16,
            spelling_omission_penalty_q16: parameters.ranking.spelling_omission_penalty_q16,
            partial_prefix_penalty_q16: parameters.ranking.partial_prefix_penalty_q16,
            abbreviations,
            one_edit_variants,
        }
    }

    fn visit_prefixes(rules: &[AbbreviationConfig], syllable: &str, mut visit: impl FnMut(usize)) {
        for rule in rules {
            match rule {
                AbbreviationConfig::FirstLetter if syllable.len() > 1 => visit(1),
                AbbreviationConfig::InitialPrefixes { prefixes } => {
                    for prefix in prefixes {
                        if syllable.len() > prefix.len() && syllable.starts_with(prefix) {
                            visit(prefix.len());
                        }
                    }
                }
                _ => {}
            }
        }
    }

    pub fn correction_edit_limit(&self) -> u8 {
        self.correction_edit_limit
    }

    pub fn max_sentence_correction_edits(&self) -> u8 {
        self.max_sentence_correction_edits
    }

    pub fn effective_max_correction_edits(&self) -> u8 {
        self.max_sentence_correction_edits
            .max(self.correction_edit_limit)
    }

    pub fn spelling_abbreviation_penalty_q16(&self) -> i32 {
        self.spelling_abbreviation_penalty_q16
    }

    pub fn spelling_omission_penalty_q16(&self) -> i32 {
        self.spelling_omission_penalty_q16
    }

    pub fn partial_prefix_penalty_q16(&self) -> i32 {
        self.partial_prefix_penalty_q16
    }

    pub fn for_each_abbreviation_prefix(&self, syllable: &str, visit: impl FnMut(usize)) {
        Self::visit_prefixes(&self.abbreviation_configs, syllable, visit)
    }
}

impl Default for SpellingRules {
    fn default() -> Self {
        Self::new(&EngineParameters::default())
    }
}

/// Returns the shared default [`SpellingRules`] instance.
pub fn default_spelling_rules() -> Arc<SpellingRules> {
    static DEFAULT: LazyLock<Arc<SpellingRules>> =
        LazyLock::new(|| Arc::new(SpellingRules::default()));
    Arc::clone(&DEFAULT)
}
