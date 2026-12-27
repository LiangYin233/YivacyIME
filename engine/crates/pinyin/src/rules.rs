//! Compiled runtime spelling rules consumed by pinyin graphs and dictionary queries.

use crate::correction::build_one_edit_table;
use crate::scoring_penalties;
use crate::{PINYIN_RULES, is_erased_spelling};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock};
use yivacy_rules::{
    AbbreviationConfig, EngineParameters, FuzzyPinyinConfig, fuzzy_syllable_equivalents,
};

/// Compiled runtime spelling rules consumed by pinyin graphs and dictionary queries.
#[derive(Clone, Debug)]
pub struct SpellingRules {
    pub(crate) fuzzy: FuzzyPinyinConfig,
    pub(crate) abbreviations: BTreeMap<&'static str, Vec<&'static str>>,
    pub(crate) abbreviation_prefix_lengths: HashMap<&'static str, u8>,
    pub(crate) one_edit_variants: HashMap<String, Vec<(&'static str, i32)>>,
    pub(crate) fuzzy_equivalents: HashMap<&'static str, Vec<&'static str>>,
}

impl PartialEq for SpellingRules {
    fn eq(&self, other: &Self) -> bool {
        // All remaining tables are deterministic functions of `(fuzzy, abbreviations)`.
        self.fuzzy == other.fuzzy && self.abbreviations == other.abbreviations
    }
}

impl Eq for SpellingRules {}

impl SpellingRules {
    pub(crate) const FUZZY_PENALTY_Q16: i32 = {
        let penalty = scoring_penalties::CORRECTION_EDIT_PENALTY_Q16 / 4;
        if penalty < 1 { 1 } else { penalty }
    };

    /// Builds runtime spelling and correction tables from `parameters`.
    pub fn new(parameters: &EngineParameters) -> Self {
        let mut abbreviations = BTreeMap::<&'static str, Vec<&'static str>>::new();
        let mut abbreviation_prefix_lengths = HashMap::<&'static str, u8>::new();
        for syllable in PINYIN_RULES.syllables.iter().copied() {
            let mut mask = 0u8;
            Self::visit_prefixes(&parameters.pinyin.abbreviations, syllable, |length| {
                debug_assert!(length < u8::BITS as usize);
                mask |= 1u8 << length;
                abbreviations
                    .entry(&syllable[..length])
                    .or_default()
                    .push(syllable);
            });
            if mask != 0 {
                abbreviation_prefix_lengths.insert(syllable, mask);
            }
        }
        for targets in abbreviations.values_mut() {
            targets.sort_unstable();
            targets.dedup();
        }
        let one_edit_variants = build_one_edit_table(&abbreviations);
        let fuzzy = parameters.pinyin.fuzzy;
        let fuzzy_equivalents = build_fuzzy_equivalents(fuzzy);
        Self {
            fuzzy,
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
    pub fn for_each_abbreviation_prefix(&self, syllable: &str, mut visit: impl FnMut(usize)) {
        if let Some(&mask) = self.abbreviation_prefix_lengths.get(syllable) {
            for length in 1..u8::BITS as usize {
                if mask & (1u8 << length) != 0 {
                    visit(length);
                }
            }
        }
    }

    pub fn fuzzy(&self) -> FuzzyPinyinConfig {
        self.fuzzy
    }

    pub(crate) fn fuzzy_equivalents(&self, syllable: &str) -> &[&'static str] {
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
