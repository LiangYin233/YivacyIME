//! Mapped row-block summaries for lexical code-prefix searches.

use crate::dictionary::{DictionaryEntryView, MemoryDictionary};
use std::ops::Range;

pub(crate) const PREFIX_BLOCK_ROWS: usize = 64;
pub(crate) const PREFIX_NODE_SIZE: usize = 28;

const FLAG_IS_BRANCH: u16 = 1 << 0;
const FLAG_CONTAINS_SINGLE: u16 = 1 << 1;
const FLAG_HAS_WORDS: u16 = 1 << 2;
const FLAG_HAS_ZERO_WEIGHT: u16 = 1 << 3;

/// The row classes in one lexical subtree.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PrefixIndexSummary {
    pub contains_single: bool,
    pub words: Option<PrefixWordBounds>,
}

/// Weight and length extrema for the multi-character rows in a subtree.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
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
    pub(crate) fn include_row(
        &mut self,
        is_single_char: bool,
        unit_len: usize,
        code_len: usize,
        weight: i32,
    ) {
        if is_single_char {
            self.contains_single = true;
            return;
        }
        let row = PrefixWordBounds {
            max_weight: weight,
            has_zero_weight: weight == 0,
            min_text_len: unit_len,
            max_text_len: unit_len,
            min_code_len: code_len,
        };
        self.words = Some(self.words.map_or(row, |bounds| bounds.merge(row)));
    }

    pub(crate) fn merge(self, other: Self) -> Self {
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

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PrefixNodeRecord {
    pub key_start: u32,
    pub key_end: u32,
    pub payload_a: u32,
    pub payload_b: u32,
    pub summary: PrefixIndexSummary,
    pub is_branch: bool,
}

impl PrefixNodeRecord {
    pub(crate) fn encode(self) -> [u8; PREFIX_NODE_SIZE] {
        let mut out = [0u8; PREFIX_NODE_SIZE];
        out[0..4].copy_from_slice(&self.key_start.to_le_bytes());
        out[4..8].copy_from_slice(&self.key_end.to_le_bytes());
        out[8..12].copy_from_slice(&self.payload_a.to_le_bytes());
        out[12..16].copy_from_slice(&self.payload_b.to_le_bytes());
        let mut flags = 0u16;
        if self.is_branch {
            flags |= FLAG_IS_BRANCH;
        }
        if self.summary.contains_single {
            flags |= FLAG_CONTAINS_SINGLE;
        }
        if let Some(words) = self.summary.words {
            flags |= FLAG_HAS_WORDS;
            if words.has_zero_weight {
                flags |= FLAG_HAS_ZERO_WEIGHT;
            }
            out[16..20].copy_from_slice(&words.max_weight.to_le_bytes());
            out[20..22].copy_from_slice(
                &u16::try_from(words.min_text_len)
                    .unwrap_or(u16::MAX)
                    .to_le_bytes(),
            );
            out[22..24].copy_from_slice(
                &u16::try_from(words.max_text_len)
                    .unwrap_or(u16::MAX)
                    .to_le_bytes(),
            );
            out[24..26].copy_from_slice(
                &u16::try_from(words.min_code_len)
                    .unwrap_or(u16::MAX)
                    .to_le_bytes(),
            );
        }
        out[26..28].copy_from_slice(&flags.to_le_bytes());
        out
    }

    pub(crate) fn decode(bytes: &[u8]) -> Self {
        let key_start = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        let key_end = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        let payload_a = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let payload_b = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let flags = u16::from_le_bytes([bytes[26], bytes[27]]);
        let words = (flags & FLAG_HAS_WORDS != 0).then(|| PrefixWordBounds {
            max_weight: i32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]),
            has_zero_weight: flags & FLAG_HAS_ZERO_WEIGHT != 0,
            min_text_len: usize::from(u16::from_le_bytes([bytes[20], bytes[21]])),
            max_text_len: usize::from(u16::from_le_bytes([bytes[22], bytes[23]])),
            min_code_len: usize::from(u16::from_le_bytes([bytes[24], bytes[25]])),
        });
        Self {
            key_start,
            key_end,
            payload_a,
            payload_b,
            summary: PrefixIndexSummary {
                contains_single: flags & FLAG_CONTAINS_SINGLE != 0,
                words,
            },
            is_branch: flags & FLAG_IS_BRANCH != 0,
        }
    }
}

pub(crate) fn build_prefix_branches(
    nodes: &mut Vec<PrefixNodeRecord>,
    start: usize,
    end: usize,
) -> usize {
    if end - start == 1 {
        return start;
    }
    let middle = start + (end - start) / 2;
    let left = build_prefix_branches(nodes, start, middle);
    let right = build_prefix_branches(nodes, middle, end);
    nodes.push(PrefixNodeRecord {
        key_start: nodes[left].key_start,
        key_end: nodes[right].key_end,
        payload_a: left as u32,
        payload_b: right as u32,
        summary: nodes[left].summary.merge(nodes[right].summary),
        is_branch: true,
    });
    nodes.len() - 1
}

/// A node in the mapped lexical prefix tree.
#[derive(Clone, Copy, Debug)]
pub struct PrefixIndexNode<'a> {
    dictionary: &'a MemoryDictionary,
    index: usize,
}

impl<'a> PrefixIndexNode<'a> {
    pub(crate) fn root(dictionary: &'a MemoryDictionary) -> Option<Self> {
        let index = dictionary.layout.prefix_node_count.checked_sub(1)?;
        Some(Self { dictionary, index })
    }

    fn record(self) -> PrefixNodeRecord {
        self.dictionary
            .layout
            .prefix_node(self.dictionary.bytes(), self.index)
    }

    /// Returns the lexical key positions covered by this node.
    pub fn key_range(self) -> Range<usize> {
        let record = self.record();
        (record.key_start as usize)..(record.key_end as usize)
    }

    /// Returns the row classes and scoring bounds for this subtree.
    pub fn summary(self) -> PrefixIndexSummary {
        self.record().summary
    }

    /// Returns the child nodes in lexical order.
    pub fn children(self) -> Option<[Self; 2]> {
        let record = self.record();
        if !record.is_branch {
            return None;
        }
        let left = record.payload_a as usize;
        let right = record.payload_b as usize;
        if left < self.index && right < self.index {
            Some([left, right].map(|index| Self { index, ..self }))
        } else {
            None
        }
    }

    /// Iterates a leaf's rows within the supplied lexical key range.
    pub fn rows(self, keys: Range<usize>) -> impl Iterator<Item = DictionaryEntryView<'a>> {
        let record = self.record();
        let node_start = record.key_start as usize;
        let node_end = record.key_end as usize;
        let (range, first_row, last_row_end) = if !record.is_branch {
            let range = keys.start.max(node_start)..keys.end.min(node_end);
            (range, record.payload_a as usize, record.payload_b as usize)
        } else {
            (0..0, 0, 0)
        };
        range.flat_map(move |key_id| {
            let rows = self.dictionary.key_rows(key_id as u32);
            let start = if key_id == node_start {
                first_row.clamp(rows.start, rows.end)
            } else {
                rows.start
            };
            let end = if key_id + 1 == node_end {
                last_row_end.clamp(rows.start, rows.end)
            } else {
                rows.end
            };
            let start = start.min(end);
            self.dictionary.row_range(key_id as u32, start..end)
        })
    }
}
