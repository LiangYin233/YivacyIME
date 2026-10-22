//! Row and code iterators over an image.

use super::*;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct TrieCursor {
    pub(crate) node_index: u32,
    pub(crate) step: u8,
}

#[derive(Clone, Copy)]
pub(crate) struct TrieNodeView {
    pub(crate) child_start: usize,
    pub(crate) child_count: usize,
    pub(crate) label_start: usize,
    pub(crate) label_len: usize,
    pub(crate) terminal_id: u32,
    pub(crate) max_weight: i32,
    pub(crate) logical_id: u32,
}

impl<'a> DictionaryEntryIter<'a> {
    pub(crate) fn new(dictionary: &'a MemoryDictionary, start: usize, end: usize) -> Self {
        Self {
            dictionary,
            next: start,
            end,
        }
    }

    pub fn len(&self) -> usize {
        self.end - self.next
    }

    pub fn is_empty(&self) -> bool {
        self.next == self.end
    }
}

pub struct DictionaryEntryIter<'a> {
    pub(crate) dictionary: &'a MemoryDictionary,
    pub(crate) next: usize,
    pub(crate) end: usize,
}

impl<'a> Iterator for DictionaryEntryIter<'a> {
    type Item = DictionaryEntryView<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.next == self.end {
            return None;
        }
        let row_id = u32::try_from(self.next).expect("validated row count fits u32");
        self.next += 1;
        Some(DictionaryEntryView::from_image(self.dictionary, row_id))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.end - self.next;
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for DictionaryEntryIter<'_> {}

pub(crate) struct TrieChildIter<'a> {
    pub(crate) dictionary: &'a MemoryDictionary,
    pub(crate) spelling: bool,
    pub(crate) state: TrieCursor,
    pub(crate) next_child: usize,
    pub(crate) end_child: usize,
    pub(crate) internal: bool,
}

impl Iterator for TrieChildIter<'_> {
    type Item = (u16, TrieCursor);

    fn next(&mut self) -> Option<Self::Item> {
        if self.internal {
            self.internal = false;
            let node_index = self.state.node_index as usize;
            let node = self.dictionary.node(self.spelling, node_index);
            let step = usize::from(self.state.step);
            if step >= node.label_len {
                return None;
            }
            let symbol = self.dictionary.trie_symbol(self.spelling, node_index, step);
            let next_step = self.state.step + 1;
            let next = if usize::from(next_step) == node.label_len {
                TrieCursor {
                    node_index: self.state.node_index,
                    step: 0,
                }
            } else {
                TrieCursor {
                    node_index: self.state.node_index,
                    step: next_step,
                }
            };
            return Some((symbol, next));
        }
        if self.next_child == self.end_child {
            return None;
        }
        let child = self.next_child;
        self.next_child += 1;
        let symbol = self.dictionary.trie_symbol(self.spelling, child, 0);
        Some((
            symbol,
            self.dictionary.trie_state_for_child(self.spelling, child),
        ))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CodePrefixMatch {
    pub code: String,
    pub byte_len: usize,
}

pub struct CodePrefixMatches<'a> {
    pub(crate) dictionary: &'a MemoryDictionary,
    pub(crate) input: &'a str,
    pub(crate) cursor: Option<TrieCursor>,
    pub(crate) byte_offset: usize,
}

impl Iterator for CodePrefixMatches<'_> {
    type Item = CodePrefixMatch;

    fn next(&mut self) -> Option<Self::Item> {
        while self.byte_offset < self.input.len() {
            let byte = self.input.as_bytes()[self.byte_offset];
            let state = self.cursor?;
            let next_state = self
                .dictionary
                .trie_advance(false, state, u16::from(byte))?;
            self.byte_offset += 1;
            self.cursor = Some(next_state);
            if let Some(code_id) = self.dictionary.trie_terminal(false, next_state) {
                return Some(CodePrefixMatch {
                    code: self.dictionary.code_for_id(code_id),
                    byte_len: self.byte_offset,
                });
            }
        }
        None
    }
}

impl CodePrefixMatches<'_> {
    pub fn is_input_prefix(&self) -> bool {
        self.byte_offset == self.input.len() && self.cursor.is_some()
    }
}
