//! Syllable trie for joint pinyin-graph matching of multiple readings.

use crate::is_pinyin_syllable;
use std::collections::BTreeMap;

/// Read-only syllable trie queried by [`crate::PinyinGraph::match_reading_trie`].
pub trait ReadingTrie {
    fn is_empty(&self) -> bool;
    fn root(&self) -> usize;
    fn child(&self, node: usize, syllable: &str) -> Option<usize>;
    fn non_pinyin_children(&self, node: usize) -> &[(String, usize)];
    fn group_index(&self, node: usize) -> Option<usize>;
    fn subtree_max_priority(&self, node: usize) -> i32;
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct SyllableTrieNode {
    children: BTreeMap<String, usize>,
    non_pinyin_children: Vec<(String, usize)>,
    group_index: Option<usize>,
    max_priority: i32,
}

impl Default for SyllableTrieNode {
    fn default() -> Self {
        Self {
            children: BTreeMap::new(),
            non_pinyin_children: Vec::new(),
            group_index: None,
            max_priority: i32::MIN,
        }
    }
}

/// Mutable syllable trie storing reading groups and per-subtree priority bounds.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct SyllableTrie {
    nodes: Vec<SyllableTrieNode>,
}

impl SyllableTrie {
    /// Inserts `reading` mapped to `group_index` and propagates `priority` along its path.
    pub fn insert(&mut self, reading: &[String], group_index: usize, priority: i32) {
        if reading.is_empty() {
            return;
        }
        if self.nodes.is_empty() {
            self.nodes.push(SyllableTrieNode::default());
        }
        let mut node = 0usize;
        self.nodes[node].max_priority = self.nodes[node].max_priority.max(priority);
        for syllable in reading {
            let child = if let Some(&existing) = self.nodes[node].children.get(syllable) {
                existing
            } else {
                let child = self.nodes.len();
                self.nodes.push(SyllableTrieNode::default());
                self.nodes[node].children.insert(syllable.clone(), child);
                if !is_pinyin_syllable(syllable) {
                    self.nodes[node]
                        .non_pinyin_children
                        .push((syllable.clone(), child));
                }
                child
            };
            self.nodes[child].max_priority = self.nodes[child].max_priority.max(priority);
            node = child;
        }
        self.nodes[node].group_index = Some(group_index);
    }

    /// Raises subtree priority bounds along an existing `reading` path.
    pub fn update_priority(&mut self, reading: &[String], priority: i32) {
        if self.nodes.is_empty() {
            return;
        }
        let mut node = 0usize;
        self.nodes[node].max_priority = self.nodes[node].max_priority.max(priority);
        for syllable in reading {
            let Some(&child) = self.nodes[node].children.get(syllable) else {
                return;
            };
            self.nodes[child].max_priority = self.nodes[child].max_priority.max(priority);
            node = child;
        }
    }
}

impl ReadingTrie for SyllableTrie {
    fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    fn root(&self) -> usize {
        0
    }

    fn child(&self, node: usize, syllable: &str) -> Option<usize> {
        self.nodes
            .get(node)
            .and_then(|item| item.children.get(syllable).copied())
    }

    fn non_pinyin_children(&self, node: usize) -> &[(String, usize)] {
        self.nodes
            .get(node)
            .map_or(&[], |item| item.non_pinyin_children.as_slice())
    }

    fn group_index(&self, node: usize) -> Option<usize> {
        self.nodes.get(node).and_then(|item| item.group_index)
    }

    fn subtree_max_priority(&self, node: usize) -> i32 {
        self.nodes
            .get(node)
            .map_or(i32::MIN, |item| item.max_priority)
    }
}
