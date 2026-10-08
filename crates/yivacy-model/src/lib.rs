//! Deterministic exact-lookup ranking used by the M0 runtime loop.

use yivacy_dict::MemoryDictionary;
use yivacy_types::{Candidate, CandidateSource};

/// Converts one code query to immutable, deterministically sorted candidate values.
pub fn exact_candidates(dictionary: &MemoryDictionary, code: &str, limit: usize) -> Vec<Candidate> {
    dictionary
        .lookup(code, limit)
        .iter()
        .enumerate()
        .map(|(index, entry)| Candidate {
            id: (index as u32).saturating_add(1),
            text: entry.text.clone(),
            code: entry.code.clone(),
            source: CandidateSource::Dictionary,
            score_q16: entry.weight.saturating_mul(1 << 16),
            annotation: None,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::exact_candidates;
    use yivacy_dict::{DictionaryEntry, MemoryDictionary};

    #[test]
    fn candidate_order_and_scores_are_independent_of_insertion_order() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::new("书", "shu", 10),
            DictionaryEntry::new("树", "shu", 20),
        ]);
        let candidates = exact_candidates(&dictionary, "shu", 9);
        assert_eq!(
            candidates
                .iter()
                .map(|value| value.text.as_str())
                .collect::<Vec<_>>(),
            ["树", "书"]
        );
        assert_eq!(candidates[0].score_q16, 20 << 16);
    }
}
