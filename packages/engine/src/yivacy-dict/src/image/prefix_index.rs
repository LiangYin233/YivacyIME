//! Row-block summaries for lexical code-prefix searches.

use super::{DictionaryEntryIter, DictionaryEntryView, MemoryDictionary};
use std::ops::Range;

const PREFIX_BLOCK_ROWS: usize = 64;

/// The row classes in one lexical subtree.
#[derive(Clone, Copy, Debug, Default)]
pub struct PrefixIndexSummary {
    pub contains_single: bool,
    pub words: Option<PrefixWordBounds>,
}

/// Weight and length extrema for the multi-character rows in a subtree.
#[derive(Clone, Copy, Debug)]
pub struct PrefixWordBounds {
    pub max_weight: i32,
    pub has_zero_weight: bool,
    pub min_text_len: usize,
    pub max_text_len: usize,
    pub min_code_len: usize,
}

impl PrefixWordBounds {
    fn merge(self, other: Self) -> Self {
        Self {
            max_weight: self.max_weight.max(other.max_weight),
            has_zero_weight: self.has_zero_weight || other.has_zero_weight,
            min_text_len: self.min_text_len.min(other.min_text_len),
            max_text_len: self.max_text_len.max(other.max_text_len),
            min_code_len: self.min_code_len.min(other.min_code_len),
        }
    }
}

impl PrefixIndexSummary {
    fn include_row(&mut self, text_len: usize, code_len: usize, weight: i32) {
        if text_len == 1 {
            self.contains_single = true;
            return;
        }
        let row = PrefixWordBounds {
            max_weight: weight,
            has_zero_weight: weight == 0,
            min_text_len: text_len,
            max_text_len: text_len,
            min_code_len: code_len,
        };
        self.words = Some(self.words.map_or(row, |bounds| bounds.merge(row)));
    }

    fn merge(self, other: Self) -> Self {
        let words = match (self.words, other.words) {
            (Some(left), Some(right)) => Some(left.merge(right)),
            (left, right) => left.or(right),
        };
        Self {
            contains_single: self.contains_single || other.contains_single,
            words,
        }
    }
}

enum NodeKind {
    Branch([usize; 2]),
    Leaf {
        first_row: usize,
        last_row_end: usize,
    },
}

struct Node {
    keys: Range<usize>,
    summary: PrefixIndexSummary,
    kind: NodeKind,
}

struct RowBlock {
    first_key: usize,
    first_row: usize,
    end_key: usize,
    last_row_end: usize,
    summary: PrefixIndexSummary,
}

impl RowBlock {
    fn finish(self) -> Node {
        Node {
            keys: self.first_key..self.end_key,
            summary: self.summary,
            kind: NodeKind::Leaf {
                first_row: self.first_row,
                last_row_end: self.last_row_end,
            },
        }
    }
}

/// Immutable lexical row index shared by dictionary clones.
#[derive(Default)]
pub(crate) struct LexicalPrefixIndex {
    nodes: Vec<Node>,
}

impl LexicalPrefixIndex {
    pub(crate) fn build(dictionary: &MemoryDictionary, row_lengths: &[u16]) -> Self {
        let leaf_count = dictionary.candidate_count().div_ceil(PREFIX_BLOCK_ROWS);
        let mut nodes = Vec::with_capacity(leaf_count.saturating_mul(2).saturating_sub(1));
        let mut block = None;
        let mut row_count = 0;
        for key_position in 0..dictionary.key_count() {
            let key_id = dictionary.key_at_code_position(key_position);
            let code_len = dictionary.key_code(key_id).chars().count();
            let row_start = dictionary.key_row_start(key_id);
            let row_end = dictionary.key_row_end(key_id);
            for (offset, &text_len) in row_lengths[row_start..row_end].iter().enumerate() {
                let row_id = row_start + offset;
                let current = block.get_or_insert_with(|| RowBlock {
                    first_key: key_position,
                    first_row: row_id,
                    end_key: key_position + 1,
                    last_row_end: row_id + 1,
                    summary: PrefixIndexSummary::default(),
                });
                current.end_key = key_position + 1;
                current.last_row_end = row_id + 1;
                current.summary.include_row(
                    usize::from(text_len),
                    code_len,
                    dictionary.row_weight(row_id),
                );
                row_count += 1;
                if row_count == PREFIX_BLOCK_ROWS {
                    nodes.push(
                        block
                            .take()
                            .expect("prefix block contains 64 rows")
                            .finish(),
                    );
                    row_count = 0;
                }
            }
        }
        if let Some(block) = block {
            nodes.push(block.finish());
        }
        if !nodes.is_empty() {
            let end = nodes.len();
            build_branches(&mut nodes, 0, end);
        }
        Self { nodes }
    }
}

fn build_branches(nodes: &mut Vec<Node>, start: usize, end: usize) -> usize {
    if end - start == 1 {
        return start;
    }
    let middle = start + (end - start) / 2;
    let left = build_branches(nodes, start, middle);
    let right = build_branches(nodes, middle, end);
    nodes.push(Node {
        keys: nodes[left].keys.start..nodes[right].keys.end,
        summary: nodes[left].summary.merge(nodes[right].summary),
        kind: NodeKind::Branch([left, right]),
    });
    nodes.len() - 1
}

/// A node in the in-memory lexical prefix tree.
#[derive(Clone, Copy, Debug)]
pub struct PrefixIndexNode<'a> {
    dictionary: &'a MemoryDictionary,
    index: usize,
}

impl<'a> PrefixIndexNode<'a> {
    pub(crate) fn root(dictionary: &'a MemoryDictionary) -> Option<Self> {
        let index = dictionary.prefix_index.nodes.len().checked_sub(1)?;
        Some(Self { dictionary, index })
    }

    fn node(self) -> &'a Node {
        &self.dictionary.prefix_index.nodes[self.index]
    }

    /// Returns the lexical key positions covered by this node.
    pub fn key_range(self) -> Range<usize> {
        self.node().keys.clone()
    }

    /// Returns the row classes and scoring bounds for this subtree.
    pub fn summary(self) -> PrefixIndexSummary {
        self.node().summary
    }

    /// Returns the child nodes in lexical order.
    pub fn children(self) -> Option<[Self; 2]> {
        match self.node().kind {
            NodeKind::Branch(children) => Some(children.map(|index| Self { index, ..self })),
            NodeKind::Leaf { .. } => None,
        }
    }

    /// Iterates a leaf's rows within the supplied lexical key range.
    pub fn rows(self, keys: Range<usize>) -> impl Iterator<Item = DictionaryEntryView<'a>> {
        let node = self.node();
        let (range, first_row, last_row_end) = match node.kind {
            NodeKind::Leaf {
                first_row,
                last_row_end,
            } => {
                let range = keys.start.max(node.keys.start)..keys.end.min(node.keys.end);
                (range, first_row, last_row_end)
            }
            NodeKind::Branch(_) => (0..0, 0, 0),
        };
        range.flat_map(move |position| {
            let key_id = self.dictionary.key_at_code_position(position);
            let start = if position == node.keys.start {
                first_row
            } else {
                self.dictionary.key_row_start(key_id)
            };
            let end = if position + 1 == node.keys.end {
                last_row_end
            } else {
                self.dictionary.key_row_end(key_id)
            };
            DictionaryEntryIter::new_key_rows(self.dictionary, key_id, start, end)
        })
    }
}
