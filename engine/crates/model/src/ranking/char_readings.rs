//! Bind the rare-reading table to exactly one immutable dictionary and model pack.
use crate::unigram::DictionaryWeightScale;
use rustc_hash::FxHashMap;
use std::{ops::Deref, sync::Arc};
use yivacy_dict::MemoryDictionary;
use yivacy_lm::NeuralReranker;

type Readings = FxHashMap<Box<str>, FxHashMap<char, (f64, i32)>>;

pub struct DictionaryReranker {
    model: Arc<NeuralReranker>,
    rare: Arc<Readings>,
}

impl DictionaryReranker {
    pub fn new(model: Arc<NeuralReranker>, dictionary: &MemoryDictionary) -> Self {
        let rare = Arc::new(rare_readings(dictionary, model.rare_reading_threshold()));
        Self { model, rare }
    }

    /// Reuses this wrapper's rare-reading table with another handle bound to the
    /// same dictionary and threshold.
    #[must_use]
    pub fn with_model(&self, model: Arc<NeuralReranker>) -> Self {
        Self {
            model,
            rare: Arc::clone(&self.rare),
        }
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
    include!("tests.rs");
    yivacy_tests!(char_readings);
}
