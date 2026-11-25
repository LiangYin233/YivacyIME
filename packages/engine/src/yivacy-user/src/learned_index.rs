//! Syllable-trie index of user-learned phrases with canonical readings.

use std::collections::{BTreeMap, BTreeSet};
use yivacy_pinyin::{ReadingTrie, SyllableTrie};
use yivacy_types::{is_valid_entry_text, LearnedWord, LearnedWordGroup, LearnedWordLayer};

/// Learned phrases with a known reading, grouped and indexed in a syllable trie
/// so a decoder can traverse all matching readings in a single pass.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LearnedWordIndex {
    groups: Vec<LearnedWordGroup>,
    group_by_reading: BTreeMap<Vec<String>, usize>,
    trie: SyllableTrie,
    permanent_phrases: BTreeMap<String, BTreeSet<String>>,
}

impl LearnedWordIndex {
    /// Groups rows by their complete reading and sorts each group using the
    /// same deterministic preference order used by learned phrase ranking.
    ///
    /// Rows with a blank code, empty text, or text over the entry limit are skipped.
    pub fn new(words: Vec<LearnedWord>) -> Self {
        let mut index = Self::default();
        let mut grouped = BTreeMap::<Vec<String>, Vec<LearnedWord>>::new();
        for word in words {
            if word.code.is_empty() || !is_valid_entry_text(&word.text) {
                continue;
            }
            if word.permanent {
                index
                    .permanent_phrases
                    .entry(word.code.clone())
                    .or_default()
                    .insert(word.text.clone());
            }
            if !word.reading.is_empty() {
                grouped.entry(word.reading.clone()).or_default().push(word);
            }
        }
        if grouped.is_empty() {
            return index;
        }
        index.groups.reserve(grouped.len());
        for (reading, mut group_words) in grouped {
            group_words.sort_by(LearnedWord::preference_order);
            let max_priority = group_words[0].preference_q16;
            let group_index = index.groups.len();
            index.group_by_reading.insert(reading.clone(), group_index);
            index.trie.insert(&reading, group_index, max_priority);
            index.groups.push(LearnedWordGroup {
                reading,
                words: group_words,
            });
        }
        index
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    #[must_use]
    pub fn group(&self, group_index: usize) -> Option<&LearnedWordGroup> {
        self.groups.get(group_index)
    }

    pub fn is_permanent_phrase(&self, code: &str, text: &str) -> bool {
        self.permanent_phrases
            .get(code)
            .is_some_and(|texts| texts.contains(text))
    }

    /// Inserts or updates a single learned phrase in place, preserving all invariants.
    pub fn upsert(&mut self, word: LearnedWord) {
        if word.code.is_empty() || !is_valid_entry_text(&word.text) {
            return;
        }
        if word.permanent {
            self.permanent_phrases
                .entry(word.code.clone())
                .or_default()
                .insert(word.text.clone());
        }
        if word.reading.is_empty() {
            return;
        }
        if let Some(&idx) = self.group_by_reading.get(&word.reading) {
            let words = &mut self.groups[idx].words;
            if let Some(existing) = words
                .iter_mut()
                .find(|existing| existing.code == word.code && existing.text == word.text)
            {
                existing.preference_q16 = existing.preference_q16.max(word.preference_q16);
                existing.permanent |= word.permanent;
            } else {
                words.push(word);
            }
            words.sort_by(LearnedWord::preference_order);
            let max_priority = words[0].preference_q16;
            self.trie
                .update_priority(&self.groups[idx].reading, max_priority);
        } else {
            let reading = word.reading.clone();
            let priority = word.preference_q16;
            let group_index = self.groups.len();
            self.group_by_reading.insert(reading.clone(), group_index);
            self.trie.insert(&reading, group_index, priority);
            self.groups.push(LearnedWordGroup {
                reading,
                words: vec![word],
            });
        }
    }
}

impl LearnedWordLayer for LearnedWordIndex {
    fn is_empty(&self) -> bool {
        Self::is_empty(self)
    }

    fn root(&self) -> usize {
        self.trie.root()
    }

    fn child(&self, node: usize, syllable: &str) -> Option<usize> {
        self.trie.child(node, syllable)
    }

    fn non_pinyin_children(&self, node: usize) -> &[(String, usize)] {
        self.trie.non_pinyin_children(node)
    }

    fn group_index(&self, node: usize) -> Option<usize> {
        self.trie.group_index(node)
    }

    fn subtree_max_preference_q16(&self, node: usize) -> i32 {
        self.trie.subtree_max_priority(node)
    }

    fn group(&self, group_index: usize) -> Option<&LearnedWordGroup> {
        Self::group(self, group_index)
    }
}
