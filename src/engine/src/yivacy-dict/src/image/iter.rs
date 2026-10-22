//! Row, key and code iterators over an image.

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

enum KeyCursor {
    Empty,
    Single(Option<u32>),
    ByCode {
        next: usize,
        end: usize,
        literal_only: bool,
    },
    KeyIds(std::vec::IntoIter<u32>),
}

/// Iterates rows within a bounded set of keys.
pub struct DictionaryEntryIter<'a> {
    dictionary: &'a MemoryDictionary,
    cursor: KeyCursor,
    key_id: u32,
    next_row: usize,
    row_end: usize,
    remaining: usize,
}

impl<'a> DictionaryEntryIter<'a> {
    pub(crate) fn empty(dictionary: &'a MemoryDictionary) -> Self {
        Self {
            dictionary,
            cursor: KeyCursor::Empty,
            key_id: 0,
            next_row: 0,
            row_end: 0,
            remaining: 0,
        }
    }

    pub(crate) fn new_key(dictionary: &'a MemoryDictionary, key_id: u32, limit: usize) -> Self {
        let start = dictionary.key_row_start(key_id);
        let end = dictionary.key_row_end(key_id);
        let remaining = end.saturating_sub(start).min(limit);
        Self {
            dictionary,
            cursor: KeyCursor::Single(None),
            key_id,
            next_row: start,
            row_end: start + remaining,
            remaining,
        }
    }

    pub(crate) fn new_by_code(
        dictionary: &'a MemoryDictionary,
        start: usize,
        end: usize,
        limit: usize,
    ) -> Self {
        let remaining = dictionary.sum_key_rows(start, end, limit, false);
        Self {
            dictionary,
            cursor: KeyCursor::ByCode {
                next: start,
                end,
                literal_only: false,
            },
            key_id: 0,
            next_row: 0,
            row_end: 0,
            remaining,
        }
    }

    pub(crate) fn new_literal_by_code(
        dictionary: &'a MemoryDictionary,
        start: usize,
        end: usize,
        limit: usize,
    ) -> Self {
        let remaining = dictionary.sum_key_rows(start, end, limit, true);
        Self {
            dictionary,
            cursor: KeyCursor::ByCode {
                next: start,
                end,
                literal_only: true,
            },
            key_id: 0,
            next_row: 0,
            row_end: 0,
            remaining,
        }
    }

    pub(crate) fn new_key_ids(
        dictionary: &'a MemoryDictionary,
        key_ids: Vec<u32>,
        limit: usize,
    ) -> Self {
        let remaining = key_ids
            .iter()
            .map(|&key_id| dictionary.key_row_count(key_id))
            .scan(0usize, |total, count| {
                *total = total.saturating_add(count).min(limit);
                Some(*total)
            })
            .last()
            .unwrap_or(0);
        Self {
            dictionary,
            cursor: KeyCursor::KeyIds(key_ids.into_iter()),
            key_id: 0,
            next_row: 0,
            row_end: 0,
            remaining,
        }
    }

    pub fn len(&self) -> usize {
        self.remaining
    }

    pub fn is_empty(&self) -> bool {
        self.remaining == 0
    }

    fn advance_key(&mut self) -> bool {
        loop {
            let key_id = match &mut self.cursor {
                KeyCursor::Empty => return false,
                KeyCursor::Single(key_id) => key_id.take(),
                KeyCursor::ByCode {
                    next,
                    end,
                    literal_only,
                } => {
                    if *next >= *end {
                        return false;
                    }
                    let key_id = self
                        .dictionary
                        .layout
                        .key_id_by_code(self.dictionary.bytes(), *next);
                    *next += 1;
                    if *literal_only && self.dictionary.key_is_authoritative(key_id) {
                        continue;
                    }
                    Some(key_id)
                }
                KeyCursor::KeyIds(key_ids) => key_ids.next(),
            };
            let Some(key_id) = key_id else {
                return false;
            };
            let start = self.dictionary.key_row_start(key_id);
            let end = self.dictionary.key_row_end(key_id);
            if start == end {
                continue;
            }
            self.key_id = key_id;
            self.next_row = start;
            self.row_end = end;
            return true;
        }
    }
}

impl<'a> Iterator for DictionaryEntryIter<'a> {
    type Item = DictionaryEntryView<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        while self.next_row >= self.row_end && !self.advance_key() {}
        if self.next_row >= self.row_end {
            return None;
        }
        let row_id = u32::try_from(self.next_row).expect("validated row count fits u32");
        self.next_row += 1;
        self.remaining -= 1;
        Some(DictionaryEntryView::from_image(
            self.dictionary,
            self.key_id,
            row_id,
        ))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for DictionaryEntryIter<'_> {}

/// Iterates every row in key order.
pub struct AllDictionaryEntryIter<'a> {
    dictionary: &'a MemoryDictionary,
    next_key: u32,
    key_id: u32,
    next_row: usize,
    row_end: usize,
    remaining: usize,
}

impl<'a> AllDictionaryEntryIter<'a> {
    pub(crate) fn new(dictionary: &'a MemoryDictionary) -> Self {
        Self {
            dictionary,
            next_key: 0,
            key_id: 0,
            next_row: 0,
            row_end: 0,
            remaining: dictionary.candidate_count(),
        }
    }

    pub fn len(&self) -> usize {
        self.remaining
    }

    pub fn is_empty(&self) -> bool {
        self.remaining == 0
    }
}

impl<'a> Iterator for AllDictionaryEntryIter<'a> {
    type Item = DictionaryEntryView<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.remaining == 0 {
            return None;
        }
        while self.next_row >= self.row_end {
            if self.next_key as usize >= self.dictionary.key_count() {
                return None;
            }
            let start = self.dictionary.key_row_start(self.next_key);
            let end = self.dictionary.key_row_end(self.next_key);
            self.key_id = self.next_key;
            self.next_key += 1;
            self.next_row = start;
            self.row_end = end;
        }
        let row_id = u32::try_from(self.next_row).expect("validated row count fits u32");
        self.next_row += 1;
        self.remaining -= 1;
        Some(DictionaryEntryView::from_image(
            self.dictionary,
            self.key_id,
            row_id,
        ))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.remaining, Some(self.remaining))
    }
}

impl ExactSizeIterator for AllDictionaryEntryIter<'_> {}

/// Unique codes in code order.
pub struct CodeIter<'a> {
    pub(crate) dictionary: &'a MemoryDictionary,
    pub(crate) next_position: usize,
    pub(crate) previous: Option<String>,
}

impl Iterator for CodeIter<'_> {
    type Item = String;

    fn next(&mut self) -> Option<Self::Item> {
        while self.next_position < self.dictionary.key_count() {
            let key_id = self
                .dictionary
                .layout
                .key_id_by_code(self.dictionary.bytes(), self.next_position);
            self.next_position += 1;
            let code = self.dictionary.key_code(key_id);
            if self.previous.as_deref() == Some(code) {
                continue;
            }
            let owned = code.to_owned();
            self.previous = Some(owned.clone());
            return Some(owned);
        }
        None
    }
}

/// Unique codes beginning with a prefix.
pub struct CodePrefixIter<'a> {
    pub(crate) dictionary: &'a MemoryDictionary,
    pub(crate) prefix: String,
    pub(crate) next_position: usize,
    pub(crate) previous: Option<String>,
}

impl Iterator for CodePrefixIter<'_> {
    type Item = String;

    fn next(&mut self) -> Option<Self::Item> {
        while self.next_position < self.dictionary.key_count() {
            let key_id = self
                .dictionary
                .layout
                .key_id_by_code(self.dictionary.bytes(), self.next_position);
            self.next_position += 1;
            let code = self.dictionary.key_code(key_id);
            if !code.starts_with(&self.prefix) {
                return None;
            }
            if self.previous.as_deref() == Some(code) {
                continue;
            }
            let owned = code.to_owned();
            self.previous = Some(owned.clone());
            return Some(owned);
        }
        None
    }
}

impl MemoryDictionary {
    pub(crate) fn sum_key_rows(
        &self,
        start: usize,
        end: usize,
        limit: usize,
        literal_only: bool,
    ) -> usize {
        let mut total = 0usize;
        for position in start..end {
            let key_id = self.layout.key_id_by_code(self.bytes(), position);
            if literal_only && self.key_is_authoritative(key_id) {
                continue;
            }
            total = total.saturating_add(self.key_row_count(key_id));
            if total >= limit {
                return limit;
            }
        }
        total
    }
}

pub(crate) struct TrieChildIter<'a> {
    pub(crate) dictionary: &'a MemoryDictionary,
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
            let node = self.dictionary.node(node_index);
            let step = usize::from(self.state.step);
            if step >= node.label_len {
                return None;
            }
            let symbol = self.dictionary.trie_symbol(node_index, step);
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
        let symbol = self.dictionary.trie_symbol(child, 0);
        Some((symbol, self.dictionary.trie_state_for_child(child)))
    }
}
