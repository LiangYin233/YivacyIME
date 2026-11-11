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
    All {
        next_key: usize,
    },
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
        Self::new_key_rows(dictionary, key_id, start, start + (end - start).min(limit))
    }

    pub(crate) fn new_key_rows(
        dictionary: &'a MemoryDictionary,
        key_id: u32,
        start: usize,
        end: usize,
    ) -> Self {
        Self {
            dictionary,
            cursor: KeyCursor::Empty,
            key_id,
            next_row: start,
            row_end: end,
            remaining: end - start,
        }
    }

    pub(crate) fn new_all(dictionary: &'a MemoryDictionary) -> Self {
        Self {
            dictionary,
            cursor: KeyCursor::All { next_key: 0 },
            key_id: 0,
            next_row: 0,
            row_end: 0,
            remaining: dictionary.candidate_count(),
        }
    }

    pub(crate) fn new_by_code(
        dictionary: &'a MemoryDictionary,
        start: usize,
        end: usize,
        limit: usize,
        literal_only: bool,
    ) -> Self {
        let remaining = dictionary.sum_key_rows(start, end, limit, literal_only);
        Self {
            dictionary,
            cursor: KeyCursor::ByCode {
                next: start,
                end,
                literal_only,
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
        let remaining = capped_row_sum(dictionary, key_ids.iter().copied(), limit, false);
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
                KeyCursor::All { next_key } => {
                    if *next_key >= self.dictionary.key_count() {
                        return false;
                    }
                    let key_id = *next_key as u32;
                    *next_key += 1;
                    Some(key_id)
                }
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

/// Unique codes in code order, optionally constrained to a prefix.
pub struct CodeIter<'a> {
    pub(crate) dictionary: &'a MemoryDictionary,
    pub(crate) prefix: Option<String>,
    pub(crate) next_position: usize,
    pub(crate) previous: Option<&'a str>,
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
            if self
                .prefix
                .as_deref()
                .is_some_and(|prefix| !code.starts_with(prefix))
            {
                return None;
            }
            if self.previous == Some(code) {
                continue;
            }
            self.previous = Some(code);
            return Some(code.to_owned());
        }
        None
    }
}

fn capped_row_sum(
    dictionary: &MemoryDictionary,
    keys: impl IntoIterator<Item = u32>,
    limit: usize,
    literal_only: bool,
) -> usize {
    let mut total = 0usize;
    for key_id in keys {
        if literal_only && dictionary.key_is_authoritative(key_id) {
            continue;
        }
        total = total.saturating_add(dictionary.key_row_count(key_id));
        if total >= limit {
            return limit;
        }
    }
    total
}

impl MemoryDictionary {
    pub(crate) fn sum_key_rows(
        &self,
        start: usize,
        end: usize,
        limit: usize,
        literal_only: bool,
    ) -> usize {
        capped_row_sum(
            self,
            (start..end).map(|position| self.layout.key_id_by_code(self.bytes(), position)),
            limit,
            literal_only,
        )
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
