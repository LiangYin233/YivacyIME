//! Syllable-trie index of user-learned phrases with canonical readings.

use yivacy_pinyin::SyllableTrie;
use yivacy_types::{
    LearnedWord, LearnedWordGroup, LearnedWordLayer, ReadingTrie, is_valid_entry_text,
};

/// Learned phrases with a known reading, grouped and indexed in a syllable trie
/// so a decoder can traverse all matching readings in a single pass.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LearnedWordIndex {
    groups: Vec<LearnedWordGroup>,
    trie: SyllableTrie,
}

impl LearnedWordIndex {
    /// Groups rows by their complete reading and sorts each group using the
    /// same deterministic preference order used by learned phrase ranking.
    ///
    /// Rows with a blank code, empty text, or text over the entry limit are skipped.
    pub fn new(words: impl IntoIterator<Item = (Vec<String>, LearnedWord)>) -> Self {
        let mut index = Self::default();
        for (reading, word) in words {
            if word.code.is_empty() || reading.is_empty() || !is_valid_entry_text(&word.text) {
                continue;
            }
            if let Some(group) = index.trie.get_group_index(&reading) {
                index.groups[group].words.push(word);
            } else {
                index.insert_group(reading, word);
            }
        }
        for group in &mut index.groups {
            if group.words.len() > 1 {
                group.words.sort_by(LearnedWord::preference_order);
                index
                    .trie
                    .update_priority(&group.reading, group.words[0].preference_q16);
            }
        }
        index
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    /// Inserts or updates a single learned phrase in place, preserving all invariants.
    pub fn upsert(&mut self, reading: &[String], word: LearnedWord) {
        if word.code.is_empty() || reading.is_empty() || !is_valid_entry_text(&word.text) {
            return;
        }
        if let Some(idx) = self.trie.get_group_index(reading) {
            let words = &mut self.groups[idx].words;
            if let Some(existing) = words
                .iter_mut()
                .find(|existing| existing.code == word.code && existing.text == word.text)
            {
                existing.preference_q16 = existing.preference_q16.max(word.preference_q16);
            } else {
                words.push(word);
            }
            words.sort_by(LearnedWord::preference_order);
            let max_priority = words[0].preference_q16;
            self.trie
                .update_priority(&self.groups[idx].reading, max_priority);
        } else {
            self.insert_group(reading.to_vec(), word);
        }
    }

    fn insert_group(&mut self, reading: Vec<String>, word: LearnedWord) {
        self.trie
            .insert(&reading, self.groups.len(), word.preference_q16);
        self.groups.push(LearnedWordGroup {
            reading,
            words: vec![word],
        });
    }
}

impl LearnedWordLayer for LearnedWordIndex {
    fn reading_trie(&self) -> &dyn ReadingTrie {
        &self.trie
    }

    fn group(&self, group_index: usize) -> Option<&LearnedWordGroup> {
        self.groups.get(group_index)
    }
}
