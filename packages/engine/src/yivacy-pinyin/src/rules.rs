//! Compiled runtime spelling rules consumed by pinyin graphs and dictionary queries.

use crate::correction::build_one_edit_table;
use crate::{intern_syllable, is_erased_spelling, PINYIN_RULES};
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, LazyLock};
use yivacy_rules::{
    AbbreviationConfig, EngineParameters, FinalDerivationConfig, FuzzyPinyinConfig,
    InitialDerivationConfig, MissingVowelConfig,
};

/// Compiled runtime spelling rules consumed by pinyin graphs and dictionary queries.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpellingRules {
    pub(crate) correction_edit_limit: u8,
    max_sentence_correction_edits: u8,
    abbreviation_configs: Vec<AbbreviationConfig>,
    pub(crate) fuzzy: FuzzyPinyinConfig,
    pub(crate) fuzzy_penalty_q16: i32,
    pub(crate) keyboard_rows: Vec<String>,
    pub(crate) deduplicate_letters: String,
    pub(crate) final_spelling_derivations: Vec<FinalDerivationConfig>,
    pub(crate) initial_spelling_derivations: Vec<InitialDerivationConfig>,
    pub(crate) missing_vowel_derivations: Vec<MissingVowelConfig>,
    pub(crate) spelling_abbreviation_penalty_q16: i32,
    pub(crate) spelling_omission_penalty_q16: i32,
    pub(crate) partial_prefix_penalty_q16: i32,
    pub(crate) abbreviations: BTreeMap<&'static str, Vec<&'static str>>,
    pub(crate) one_edit_variants: HashMap<String, Vec<(&'static str, i32)>>,
    pub(crate) fuzzy_equivalents: HashMap<&'static str, Vec<&'static str>>,
}

impl SpellingRules {
    /// Builds runtime spelling and correction tables from `parameters`.
    pub fn new(parameters: &EngineParameters) -> Self {
        let mut abbreviations = BTreeMap::<&'static str, Vec<&'static str>>::new();
        for syllable in PINYIN_RULES.syllables.iter().copied() {
            Self::visit_prefixes(&parameters.pinyin.abbreviations, syllable, |length| {
                abbreviations
                    .entry(&syllable[..length])
                    .or_default()
                    .push(syllable);
            });
        }
        for targets in abbreviations.values_mut() {
            targets.sort_unstable();
            targets.dedup();
        }
        let one_edit_variants = build_one_edit_table(parameters, &abbreviations);
        let fuzzy = parameters.pinyin.fuzzy;
        let fuzzy_equivalents = build_fuzzy_equivalents(fuzzy);
        let fuzzy_penalty_q16 = (parameters.ranking.correction_edit_penalty_q16 / 4).max(1);
        Self {
            correction_edit_limit: parameters.pinyin.correction_edit_limit,
            max_sentence_correction_edits: parameters.pinyin.max_sentence_correction_edits,
            abbreviation_configs: parameters.pinyin.abbreviations.clone(),
            fuzzy,
            fuzzy_penalty_q16,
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
        let mut initial_variants = [Some(syllable.to_owned()), None];
        let mut initial_count = 1usize;
        if let Some(swapped) = swap_fuzzy_initial(syllable, fuzzy) {
            initial_variants[1] = Some(swapped);
            initial_count = 2;
        }
        let mut targets = Vec::new();
        for variant in initial_variants.into_iter().take(initial_count).flatten() {
            if let Some(canonical) = intern_syllable(&variant) {
                if canonical != syllable && !is_erased_spelling(canonical) {
                    targets.push(canonical);
                }
            }
            if let Some(final_swapped) = swap_fuzzy_final(&variant, fuzzy) {
                if let Some(canonical) = intern_syllable(&final_swapped) {
                    if canonical != syllable && !is_erased_spelling(canonical) {
                        targets.push(canonical);
                    }
                }
            }
        }
        if !targets.is_empty() {
            targets.sort_unstable();
            targets.dedup();
            map.insert(syllable, targets);
        }
    }
    map
}

fn swap_fuzzy_initial(syllable: &str, fuzzy: FuzzyPinyinConfig) -> Option<String> {
    if fuzzy.zh_z {
        if let Some(rest) = syllable.strip_prefix("zh") {
            return Some(format!("z{rest}"));
        }
        if let Some(rest) = syllable.strip_prefix('z') {
            return Some(format!("zh{rest}"));
        }
    }
    if fuzzy.ch_c {
        if let Some(rest) = syllable.strip_prefix("ch") {
            return Some(format!("c{rest}"));
        }
        if let Some(rest) = syllable.strip_prefix('c') {
            return Some(format!("ch{rest}"));
        }
    }
    if fuzzy.sh_s {
        if let Some(rest) = syllable.strip_prefix("sh") {
            return Some(format!("s{rest}"));
        }
        if let Some(rest) = syllable.strip_prefix('s') {
            return Some(format!("sh{rest}"));
        }
    }
    if fuzzy.n_l {
        if let Some(rest) = syllable.strip_prefix('n') {
            return Some(format!("l{rest}"));
        }
        if let Some(rest) = syllable.strip_prefix('l') {
            return Some(format!("n{rest}"));
        }
    }
    if fuzzy.f_h {
        if let Some(rest) = syllable.strip_prefix('f') {
            return Some(format!("h{rest}"));
        }
        if let Some(rest) = syllable.strip_prefix('h') {
            return Some(format!("f{rest}"));
        }
    }
    None
}

fn swap_fuzzy_final(syllable: &str, fuzzy: FuzzyPinyinConfig) -> Option<String> {
    if fuzzy.an_ang {
        if let Some(stem) = syllable.strip_suffix("ang") {
            return Some(format!("{stem}an"));
        }
        if let Some(stem) = syllable.strip_suffix("an") {
            return Some(format!("{stem}ang"));
        }
    }
    if fuzzy.en_eng {
        if let Some(stem) = syllable.strip_suffix("eng") {
            return Some(format!("{stem}en"));
        }
        if let Some(stem) = syllable.strip_suffix("en") {
            return Some(format!("{stem}eng"));
        }
    }
    if fuzzy.in_ing {
        if let Some(stem) = syllable.strip_suffix("ing") {
            return Some(format!("{stem}in"));
        }
        if let Some(stem) = syllable.strip_suffix("in") {
            return Some(format!("{stem}ing"));
        }
    }
    None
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
