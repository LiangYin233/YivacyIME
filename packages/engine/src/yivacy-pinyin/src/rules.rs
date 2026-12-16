//! Compiled runtime spelling rules consumed by pinyin graphs and dictionary queries.

use crate::correction::build_one_edit_table;
use crate::{is_erased_spelling, PINYIN_RULES};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock};
use yivacy_rules::{
    fuzzy_syllable_equivalents, ranking_defaults, AbbreviationConfig, EngineParameters,
    FuzzyPinyinConfig,
};

/// Compiled runtime spelling rules consumed by pinyin graphs and dictionary queries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpellingRules {
    pub(crate) fuzzy: FuzzyPinyinConfig,
    pub(crate) fuzzy_penalty_q16: i32,
    pub(crate) abbreviations: BTreeMap<&'static str, Vec<&'static str>>,
    pub(crate) abbreviation_prefix_lengths: HashMap<&'static str, Vec<usize>>,
    pub(crate) one_edit_variants: HashMap<String, Vec<(&'static str, i32)>>,
    pub(crate) fuzzy_equivalents: HashMap<&'static str, Vec<&'static str>>,
}

impl SpellingRules {
    /// Builds runtime spelling and correction tables from `parameters`.
    pub fn new(parameters: &EngineParameters) -> Self {
        let mut abbreviations = BTreeMap::<&'static str, Vec<&'static str>>::new();
        let mut abbreviation_prefix_lengths = HashMap::<&'static str, Vec<usize>>::new();
        for syllable in PINYIN_RULES.syllables.iter().copied() {
            let mut lengths = Vec::new();
            Self::visit_prefixes(&parameters.pinyin.abbreviations, syllable, |length| {
                lengths.push(length);
                abbreviations
                    .entry(&syllable[..length])
                    .or_default()
                    .push(syllable);
            });
            if !lengths.is_empty() {
                abbreviation_prefix_lengths.insert(syllable, lengths);
            }
        }
        for targets in abbreviations.values_mut() {
            targets.sort_unstable();
            targets.dedup();
        }
        let one_edit_variants = build_one_edit_table(&abbreviations);
        let fuzzy = parameters.pinyin.fuzzy;
        let fuzzy_equivalents = build_fuzzy_equivalents(fuzzy);
        let fuzzy_penalty_q16 = (ranking_defaults::CORRECTION_EDIT_PENALTY_Q16 / 4).max(1);
        Self {
            fuzzy,
            fuzzy_penalty_q16,
            abbreviations,
            abbreviation_prefix_lengths,
            one_edit_variants,
            fuzzy_equivalents,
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

    /// Visits the abbreviation prefix lengths of one canonical syllable.
    pub fn for_each_abbreviation_prefix(&self, syllable: &str, visit: impl FnMut(usize)) {
        if let Some(lengths) = self.abbreviation_prefix_lengths.get(syllable) {
            lengths.iter().copied().for_each(visit);
        }
    }

    /// Whether an unchecked configuration allows abbreviating a syllable to no input.
    pub fn has_empty_abbreviation_prefix(&self) -> bool {
        self.abbreviations.contains_key("")
    }

    pub fn fuzzy(&self) -> FuzzyPinyinConfig {
        self.fuzzy
    }

    pub fn fuzzy_equivalents(&self, syllable: &str) -> &[&'static str] {
        self.fuzzy_equivalents
            .get(syllable)
            .map_or(&[], Vec::as_slice)
    }
}

fn build_fuzzy_equivalents(fuzzy: FuzzyPinyinConfig) -> HashMap<&'static str, Vec<&'static str>> {
    let mut map = HashMap::new();
    if !fuzzy.is_any_enabled() {
        return map;
    }
    for &syllable in PINYIN_RULES.syllables {
        if is_erased_spelling(syllable) {
            continue;
        }
        let targets = fuzzy_syllable_equivalents(syllable, fuzzy);
        if !targets.is_empty() {
            map.insert(syllable, targets);
        }
    }
    map
}

impl Default for SpellingRules {
    fn default() -> Self {
        Self::new(yivacy_rules::default_engine_parameters())
    }
}

/// Returns the shared default [`SpellingRules`] instance.
pub fn default_spelling_rules() -> Arc<SpellingRules> {
    static DEFAULT: LazyLock<Arc<SpellingRules>> =
        LazyLock::new(|| Arc::new(SpellingRules::default()));
    Arc::clone(&DEFAULT)
}
