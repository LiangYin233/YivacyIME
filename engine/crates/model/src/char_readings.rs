//! Bind the rare-reading table to exactly one immutable dictionary and model pack.
use crate::unigram::DictionaryWeightScale;
use rustc_hash::FxHashMap;
use std::{ops::Deref, sync::Arc};
use yivacy_dict::MemoryDictionary;
use yivacy_lm::NeuralReranker;

type Readings = FxHashMap<Box<str>, FxHashMap<char, (f64, i32)>>;

pub struct DictionaryReranker {
    model: Arc<NeuralReranker>,
    rare: Readings,
}

impl DictionaryReranker {
    pub fn new(model: Arc<NeuralReranker>, dictionary: &MemoryDictionary) -> Self {
        let rare = rare_readings(dictionary, model.rare_reading_threshold());
        Self { model, rare }
    }

    pub(crate) fn rare_reading(&self, text: &str, reading: &str) -> Option<(f64, i32)> {
        let bucket = self.rare.get(reading)?;
        bucket.get(&text.chars().next()?).copied()
    }
}

impl Deref for DictionaryReranker {
    type Target = NeuralReranker;
    fn deref(&self) -> &Self::Target {
        &self.model
    }
}

fn rare_readings(dictionary: &MemoryDictionary, threshold: f64) -> Readings {
    let mut rare = Readings::default();
    if threshold == 0.0 {
        return rare;
    }
    // Group by the image's code, not by candidate frequency or by row count.
    let mut weights = FxHashMap::<(char, &str), u64>::default();
    let mut totals = FxHashMap::<char, u64>::default();
    for (ch, reading, weight) in dictionary.single_han_rows() {
        let weight = weight.max(0) as u64;
        *weights.entry((ch, reading)).or_default() += weight;
        *totals.entry(ch).or_default() += weight;
    }
    let scale = DictionaryWeightScale::new(dictionary);
    for ((ch, reading), weight) in weights {
        let total = totals[&ch];
        let share = weight as f64 / total.max(1) as f64;
        if share < threshold {
            let base = if weight == 0 {
                scale.score_q16(0)
            } else {
                scale.score_for_mass(weight as f64)
            };
            if !rare.contains_key(reading) {
                rare.insert(reading.into(), FxHashMap::default());
            }
            rare.get_mut(reading).unwrap().insert(ch, (share, base));
        }
    }
    rare
}

#[cfg(test)]
mod tests {
    use super::*;
    use yivacy_dict::DictionaryEntry as Row;
    #[test]
    fn sums_readings_and_indexes_only_strictly_rare_single_han_rows() {
        let dictionary = MemoryDictionary::new([
            Row::from_syllables("行", ["hang"], 1),
            Row::from_syllables("行", ["xing"], 99),
            Row::from_syllables("重", ["chong"], 1),
            Row::from_syllables("重", ["zhong"], 19),
            Row::from_syllables("单", ["dan"], 0),
            Row::from_syllables("行走", ["xing", "zou"], 999),
        ]);
        let scale = DictionaryWeightScale::new(&dictionary);
        let index = rare_readings(&dictionary, 0.05);
        assert_eq!(index["hang"][&'行'], (0.01, scale.score_q16(1)));
        assert_eq!(index["dan"][&'单'], (0.0, scale.score_q16(0)));
        assert_eq!(index.values().map(|bucket| bucket.len()).sum::<usize>(), 2);
        assert!(rare_readings(&dictionary, 0.0).is_empty());
    }
}
