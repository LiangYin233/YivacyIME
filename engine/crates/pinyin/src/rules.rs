//! Compiled runtime spelling rules consumed by pinyin graphs and dictionary queries.

use crate::correction::{build_one_edit_table, visit_syllable_variants};
use crate::scoring_penalties;
use crate::{MAX_PINYIN_SYLLABLE_LENGTH, PINYIN_RULES, is_erased_spelling};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock};
use yivacy_rules::{
    AbbreviationConfig, EngineParameters, FuzzyPinyinConfig, fuzzy_syllable_equivalents,
};

// Zero-penalty Ice and Wanxiang variants beyond adjacent swaps and same-row neighbors.
pub(crate) const FINAL_SPELLING_DERIVATIONS: &[(&[&str], &str, &str)] = &[
    (
        &["q", "t", "p", "d", "j", "l", "x", "b", "n", "m"],
        "iao",
        "oia",
    ),
    (&["n", "l"], "ve", "eu"),
    (&["g", "h", "k", "zh", "ch", "sh"], "uang", "augn"),
    (&["j", "q", "x"], "iong", "oign"),
    (PINYIN_RULES.initials, "ong", "on"),
    (&["t", "l"], "eng", "en"),
];

pub(crate) const MISSING_VOWEL_INITIALS: &str = "qwrtypsdfghjklzxcbnm";
pub(crate) const MISSING_VOWEL_MISSPELLED_FINAL: &str = "ng";
pub(crate) const MISSING_VOWEL_CANONICAL_FINALS: &[&str] = &["ang", "eng", "ing", "ong"];

pub(crate) fn uses_u_for_v(initial: char) -> bool {
    matches!(initial, 'j' | 'q' | 'x' | 'y')
}

pub(crate) fn ue_alias(slice: &[u8]) -> Option<&'static str> {
    match slice {
        b"lue" => Some("lve"),
        b"nue" => Some("nve"),
        _ => None,
    }
}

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

pub(crate) fn max_syllable_slice_len(max_correction_edits: u8) -> usize {
    MAX_PINYIN_SYLLABLE_LENGTH + usize::from(max_correction_edits)
}

impl SpellingRules {
    /// Enumerate typed syllables and their corrections up to the first hard boundary.
    pub(crate) fn visit_slices(
        &self,
        chars: &[char],
        start: usize,
        max_edits: u8,
        mut visit: impl FnMut(usize, &str, u8, i32),
    ) {
        let mut typed = String::new();
        let normalize_v = uses_u_for_v(chars[start]);
        for &ch in chars[start..]
            .iter()
            .take(max_syllable_slice_len(max_edits))
        {
            if !ch.is_ascii_lowercase() {
                break;
            }
            typed.push(if normalize_v && ch == 'v' { 'u' } else { ch });
            // Only a leading initial in a longer query can use a single-letter correction.
            let edits = if typed.len() == 1 && (start != 0 || chars.len() < 3) {
                0
            } else {
                max_edits
            };
            visit_syllable_variants(&typed, edits, self, |variant, edits, penalty| {
                let canonical = ue_alias(variant.as_bytes()).unwrap_or(variant);
                visit(start + typed.len(), canonical, edits, penalty);
            });
        }
    }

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
