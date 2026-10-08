//! Deterministic exact and bounded beam ranking used by the portable runtime.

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

#[derive(Clone, Debug)]
struct PartialPath {
    position: usize,
    text: String,
    score_q16: i32,
    edge_count: u16,
}

/// Finds complete multi-entry paths through a code string with a fixed beam.
/// Only exact dictionary edges participate; callers retain raw fallback when no
/// complete path exists. This keeps partial input from becoming a learned word.
pub fn beam_candidates(
    dictionary: &MemoryDictionary,
    code: &str,
    beam_width: usize,
    limit: usize,
) -> Vec<Candidate> {
    if code.is_empty() || beam_width == 0 || limit == 0 {
        return Vec::new();
    }
    let input: Vec<char> = code.chars().collect();
    let mut beams: Vec<Vec<PartialPath>> = vec![Vec::new(); input.len() + 1];
    beams[0].push(PartialPath {
        position: 0,
        text: String::new(),
        score_q16: 0,
        edge_count: 0,
    });
    for position in 0..input.len() {
        if beams[position].is_empty() {
            continue;
        }
        let prefix = input[position].to_string();
        let code_keys: Vec<(String, Vec<char>)> = dictionary
            .codes_with_prefix(&prefix)
            .map(|key| (key.to_owned(), key.chars().collect()))
            .collect();
        let current = std::mem::take(&mut beams[position]);
        for path in current {
            for (key, key_chars) in &code_keys {
                let end = position.saturating_add(key_chars.len());
                if end > input.len() || input[position..end] != key_chars[..] {
                    continue;
                }
                for entry in dictionary.lookup(key, 32) {
                    let mut text = path.text.clone();
                    text.push_str(&entry.text);
                    let score = i64::from(path.score_q16)
                        .saturating_add(i64::from(entry.weight).saturating_mul(1 << 16))
                        .clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                        as i32;
                    beams[end].push(PartialPath {
                        position: end,
                        text,
                        score_q16: score,
                        edge_count: path.edge_count.saturating_add(1),
                    });
                }
            }
        }
        prune_paths(&mut beams[position + 1..], beam_width);
    }
    let mut complete = beams[input.len()].clone();
    complete.sort_by(|left, right| {
        right
            .score_q16
            .cmp(&left.score_q16)
            .then_with(|| right.edge_count.cmp(&left.edge_count))
            .then_with(|| left.text.cmp(&right.text))
    });
    let mut candidates = Vec::new();
    for path in complete.into_iter().take(limit) {
        if candidates
            .iter()
            .any(|candidate: &Candidate| candidate.text == path.text)
        {
            continue;
        }
        candidates.push(Candidate {
            id: (candidates.len() as u32).saturating_add(1),
            text: path.text,
            code: code.to_owned(),
            source: CandidateSource::Dictionary,
            score_q16: path.score_q16,
            annotation: Some("beam".to_owned()),
        });
    }
    candidates
}

fn prune_paths(beams: &mut [Vec<PartialPath>], beam_width: usize) {
    for paths in beams {
        if paths.len() <= beam_width {
            continue;
        }
        paths.sort_by(|left, right| {
            right
                .score_q16
                .cmp(&left.score_q16)
                .then_with(|| right.edge_count.cmp(&left.edge_count))
                .then_with(|| left.text.cmp(&right.text))
                .then_with(|| left.position.cmp(&right.position))
        });
        paths.truncate(beam_width);
    }
}

#[cfg(test)]
mod tests {
    use super::{beam_candidates, exact_candidates};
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

    #[test]
    fn beam_composes_complete_multi_entry_paths_with_stable_ties() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::new("词", "ci", 10),
            DictionaryEntry::new("界", "jie", 20),
            DictionaryEntry::new("借", "jie", 5),
        ]);
        let candidates = beam_candidates(&dictionary, "cijie", 8, 8);
        assert_eq!(candidates[0].text, "词界");
        assert_eq!(candidates[0].score_q16, (10 + 20) << 16);
        assert_eq!(candidates[0].code, "cijie");
        assert!(beam_candidates(&dictionary, "cij", 8, 8).is_empty());
    }
}
