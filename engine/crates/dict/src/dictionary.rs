//! Mapped dictionary access, entry views, and lookup iterators.

use crate::DictionaryEntry;
use crate::image::{EMPTY_ID, ImageLayout, TrieNodeView, partition_point, section, table};
use crate::prefix_index::PrefixIndexNode;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use yivacy_types::{SharedResourceBytes, YivacyError};

static NEXT_DICTIONARY_OWNER_ID: AtomicU64 = AtomicU64::new(1);

fn next_dictionary_owner_id() -> u64 {
    NEXT_DICTIONARY_OWNER_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy)]
pub struct DictionaryEntryView<'a> {
    dictionary: &'a MemoryDictionary,
    key_id: u32,
    row_id: u32,
}

impl<'a> DictionaryEntryView<'a> {
    pub(crate) fn from_image(dictionary: &'a MemoryDictionary, key_id: u32, row_id: u32) -> Self {
        Self {
            dictionary,
            key_id,
            row_id,
        }
    }

    pub fn text(self) -> &'a str {
        self.dictionary.row_text(self.row_id as usize)
    }

    pub fn code(self) -> &'a str {
        self.dictionary.key_code(self.key_id)
    }

    pub fn key_id(self) -> u32 {
        self.key_id
    }

    pub fn row_id(self) -> u32 {
        self.row_id
    }

    pub fn syllables(self) -> SyllableIter<'a> {
        self.dictionary.key_syllables(self.key_id)
    }

    pub fn weight(self) -> i32 {
        self.dictionary.row_weight(self.row_id as usize)
    }

    pub fn annotation(self) -> Option<&'a str> {
        let annotation = self.dictionary.row_annotation(self.row_id as usize);
        (!annotation.is_empty()).then_some(annotation)
    }

    pub fn reading_is_authoritative(self) -> bool {
        self.dictionary.key_is_authoritative(self.key_id)
    }
}

#[derive(Clone, Copy)]
pub struct SyllableIter<'a> {
    dictionary: &'a MemoryDictionary,
    next: usize,
    end: usize,
}

impl<'a> Iterator for SyllableIter<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        if self.next == self.end {
            return None;
        }
        let syllable_id = self.dictionary.key_syllable_id(self.next);
        self.next += 1;
        Some(self.dictionary.syllable_text(usize::from(syllable_id)))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.end - self.next;
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for SyllableIter<'_> {}

#[inline]
fn hash_syllable_bytes(bytes: &[u8]) -> usize {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for &byte in bytes {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    (hash ^ (hash >> 32)) as usize
}

/// Pre-indexed lookup tables over the small `SYLLABLES` pool:
/// 1. `lookup_slots` maps canonical syllable bytes to `id + 1` in O(1);
/// 2. `by_first_byte` buckets non-pinyin reading tokens by initial ASCII letter.
/// 3. `initial_ranges` bounds the syllable ids that can match each initial.
#[derive(Default)]
pub(crate) struct SyllableIndex {
    pub(crate) by_first_byte: [Vec<u16>; 26],
    initial_ranges: [Range<usize>; 26],
    lookup_slots: Box<[u32]>,
    lookup_mask: usize,
}

impl SyllableIndex {
    fn build(layout: &ImageLayout, backing_bytes: &[u8]) -> Self {
        let count = layout.syllable_count;
        if count == 0 {
            return Self::default();
        }
        let capacity = (count * 2).next_power_of_two().max(16);
        let mask = capacity - 1;
        let mut slots = vec![0u32; capacity].into_boxed_slice();
        let mut by_first_byte: [Vec<u16>; 26] = Default::default();
        let mut initial_ranges: [Range<usize>; 26] = Default::default();

        for id in 0..count {
            let text = layout.syllable_str(backing_bytes, id);
            let bytes = text.as_bytes();
            let mut slot_index = hash_syllable_bytes(bytes) & mask;
            while slots[slot_index] != 0 {
                slot_index = (slot_index + 1) & mask;
            }
            slots[slot_index] = (id as u32) + 1;

            // The image validates every syllable as nonempty lowercase ASCII.
            let initial = usize::from(bytes[0] - b'a');
            let range = &mut initial_ranges[initial];
            if range.end == 0 {
                range.start = id;
            }
            range.end = id + 1;
            if yivacy_pinyin::is_pinyin_syllable(text) {
                continue;
            }
            let token_id = u16::try_from(id).expect("image validation bounds syllable ids to u16");
            by_first_byte[initial].push(token_id);
        }

        Self {
            by_first_byte,
            initial_ranges,
            lookup_slots: slots,
            lookup_mask: mask,
        }
    }

    #[inline]
    fn get(&self, dictionary: &MemoryDictionary, syllable: &[u8]) -> Option<u16> {
        if self.lookup_slots.is_empty() {
            return None;
        }
        let mut slot_index = hash_syllable_bytes(syllable) & self.lookup_mask;
        loop {
            let slot = self.lookup_slots[slot_index];
            if slot == 0 {
                return None;
            }
            let id = (slot - 1) as usize;
            if dictionary.syllable_bytes(id) == syllable {
                return Some(id as u16);
            }
            slot_index = (slot_index + 1) & self.lookup_mask;
        }
    }
}

#[derive(Clone)]
pub struct MemoryDictionary {
    backing: SharedResourceBytes,
    pub(crate) layout: ImageLayout,
    pub(crate) owner_id: u64,
    pub(crate) syllable_index: Arc<SyllableIndex>,
}

impl std::fmt::Debug for MemoryDictionary {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MemoryDictionary")
            .field("candidate_count", &self.layout.candidate_count)
            .field("key_count", &self.layout.key_count)
            .field("owner_id", &self.owner_id)
            .finish()
    }
}

impl PartialEq for MemoryDictionary {
    fn eq(&self, other: &Self) -> bool {
        self.to_image_bytes() == other.to_image_bytes()
    }
}

impl Eq for MemoryDictionary {}

impl Default for MemoryDictionary {
    fn default() -> Self {
        Self::new([])
    }
}

impl MemoryDictionary {
    pub fn owner_id(&self) -> u64 {
        self.owner_id
    }

    pub fn new(entries: impl IntoIterator<Item = DictionaryEntry>) -> Self {
        Self::try_new(entries).expect("dictionary rows fit in the compiled image format")
    }

    pub fn try_new(
        entries: impl IntoIterator<Item = DictionaryEntry>,
    ) -> Result<Self, YivacyError> {
        let bytes = crate::image::compile_image(entries)?;
        Self::from_bytes(bytes)
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, YivacyError> {
        Self::from_backing(Arc::new(bytes))
    }

    pub fn from_shared(bytes: SharedResourceBytes) -> Result<Self, YivacyError> {
        Self::from_backing(bytes)
    }

    fn from_backing(backing: SharedResourceBytes) -> Result<Self, YivacyError> {
        let bytes = backing.as_ref().as_ref();
        let layout = ImageLayout::parse_header(bytes)?;
        let syllable_index = Arc::new(SyllableIndex::build(&layout, bytes));
        Ok(Self {
            backing,
            layout,
            owner_id: next_dictionary_owner_id(),
            syllable_index,
        })
    }

    /// Validates compiled image header, section directory, sentinels, syllable table, and root nodes.
    pub fn validate_bytes(bytes: &[u8]) -> Result<(), YivacyError> {
        ImageLayout::parse_header(bytes).map(|_| ())
    }

    /// Validates this image's header, section directory, sentinels, syllable table, and root nodes.
    pub fn validate(&self) -> Result<(), YivacyError> {
        ImageLayout::parse_header(self.bytes()).map(|_| ())
    }

    pub fn to_image_bytes(&self) -> &[u8] {
        self.backing.as_ref().as_ref()
    }

    #[cfg(test)]
    pub(crate) fn backing_strong_count(&self) -> usize {
        Arc::strong_count(&self.backing)
    }

    pub fn candidate_count(&self) -> usize {
        self.layout.candidate_count
    }

    pub fn key_count(&self) -> usize {
        self.layout.key_count
    }

    /// Narrows a lexical key range to keys starting with `prefix`, returning `(exact_range, prefix_range)`.
    pub fn narrow_code_prefix(
        &self,
        bounds: Range<usize>,
        prefix: &str,
    ) -> (Range<usize>, Range<usize>) {
        if bounds.is_empty() {
            return (0..0, 0..0);
        }
        let prefix_bytes = prefix.as_bytes();
        let start = bounds.start
            + partition_point(bounds.len(), |offset| {
                self.key_code_bytes((bounds.start + offset) as u32) < prefix_bytes
            });
        let prefix_len = partition_point(bounds.end - start, |offset| {
            self.key_code_bytes((start + offset) as u32)
                .starts_with(prefix_bytes)
        });
        let prefix_end = start + prefix_len;
        let exact_len = partition_point(prefix_len, |offset| {
            self.key_code_bytes((start + offset) as u32).len() == prefix_bytes.len()
        });
        (start..start + exact_len, start..prefix_end)
    }

    pub fn total_weight(&self) -> u64 {
        self.layout.total_weight
    }

    pub fn minimum_positive_weight(&self) -> Option<i32> {
        (self.layout.total_weight > 0).then_some(self.layout.minimum_positive_weight)
    }

    pub fn zero_weight_count(&self) -> usize {
        self.layout.zero_weight_count
    }

    /// Iterates every row of one key, ordered by descending weight.
    pub fn lookup_key(
        &self,
        key_id: u32,
        limit: usize,
    ) -> impl Iterator<Item = DictionaryEntryView<'_>> {
        let rows = if (key_id as usize) < self.layout.key_count {
            let range = self.key_rows(key_id);
            range.start..range.start + range.len().min(limit)
        } else {
            0..0
        };
        self.row_range(key_id, rows)
    }

    /// Iterates every row whose key code equals `code`.
    pub fn lookup<'a>(
        &'a self,
        code: &str,
        limit: usize,
    ) -> impl Iterator<Item = DictionaryEntryView<'a>> + use<'a> {
        let keys = if limit == 0 {
            0..0
        } else {
            self.exact_code_range(code)
        };
        keys.flat_map(move |key_id| self.lookup_key(key_id as u32, limit))
            .take(limit)
    }

    /// Resolves the unique key ID matching `(code, reading)`, if present.
    pub fn resolve_edge_key_id(&self, code: &str, reading: Option<&[String]>) -> Option<u32> {
        let range = self.exact_code_range(code);
        match reading {
            Some(syllables) => range
                .into_iter()
                .find(|&key_id| {
                    self.key_syllables(key_id as u32)
                        .eq(syllables.iter().map(String::as_str))
                })
                .map(|key_id| key_id as u32),
            None => range
                .into_iter()
                .find(|&key_id| !self.key_is_authoritative(key_id as u32))
                .map(|key_id| key_id as u32),
        }
    }

    /// Returns the key range covered by a lexical code prefix.
    pub fn prefix_code_range(&self, prefix: &str) -> Range<usize> {
        let prefix_bytes = prefix.as_bytes();
        let start = self.lower_bound_code_bytes(prefix_bytes);
        let len = partition_point(self.layout.key_count - start, |offset| {
            self.key_code_bytes((start + offset) as u32)
                .starts_with(prefix_bytes)
        });
        start..start + len
    }

    /// Returns the key range whose flattened code equals `code`.
    pub fn exact_code_range(&self, code: &str) -> Range<usize> {
        let code_bytes = code.as_bytes();
        let start = self.lower_bound_code_bytes(code_bytes);
        let len = partition_point(self.layout.key_count - start, |offset| {
            self.key_code_bytes((start + offset) as u32) <= code_bytes
        });
        start..start + len
    }

    /// Returns the root of the lexical prefix index when the dictionary has rows.
    pub fn prefix_index_root(&self) -> Option<PrefixIndexNode<'_>> {
        PrefixIndexNode::root(self)
    }

    pub fn single_syllable_codes_for_initial(
        &self,
        initial: char,
    ) -> impl Iterator<Item = &str> + '_ {
        self.single_syllable_terminals_for_initial(initial)
            .map(|(syllable, _)| syllable)
    }

    /// Returns the spelling trie label and terminal key for each matching pinyin syllable.
    pub fn single_syllable_terminals_for_initial(
        &self,
        initial: char,
    ) -> impl Iterator<Item = (&str, u32)> + '_ {
        let root = self.node(0);
        self.trie_child_range(root).filter_map(move |child_idx| {
            let child = self.node(child_idx);
            if child.label_len == 1
                && child.terminal_id != EMPTY_ID
                && child.label_start < self.layout.label_count
            {
                let syllable_id =
                    self.layout
                        .u16_at(self.bytes(), section::SPELLING_LABELS, child.label_start);
                let syllable = self.syllable_text(usize::from(syllable_id));
                if syllable.starts_with(initial) && yivacy_pinyin::is_pinyin_syllable(syllable) {
                    return Some((syllable, child.terminal_id));
                }
            }
            None
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) struct TrieCursor {
    pub(crate) node_index: u32,
    pub(crate) step: u8,
}

impl MemoryDictionary {
    pub(crate) fn bytes(&self) -> &[u8] {
        self.backing.as_ref().as_ref()
    }

    /// All single Han rows in image order, including zero-weight rows. Inspect the
    /// compact offset table first, so word strings never need to be decoded or paged in.
    pub fn single_han_rows(&self) -> impl Iterator<Item = (char, &str, i32)> + '_ {
        let offsets = self
            .layout
            .section_bytes(self.bytes(), section::ROW_TEXT_OFFSETS);
        let mut previous = 0;
        let mut key = 0;
        let mut end = 0;
        offsets
            .chunks_exact(4)
            .enumerate()
            .filter_map(move |(i, bytes)| {
                let next = u32::from_le_bytes(bytes.try_into().ok()?);
                let start = std::mem::replace(&mut previous, next);
                if i == 0 || next.checked_sub(start) != Some(3) {
                    return None;
                }
                let row = i - 1;
                let ch = self.row_text(row).chars().next()?;
                if !('\u{4e00}'..='\u{9fff}').contains(&ch) {
                    return None;
                }
                if row >= end {
                    key += partition_point(self.key_count() - key, |j| {
                        self.key_rows((key + j) as u32).end <= row
                    });
                    if key >= self.key_count() {
                        return None;
                    }
                    end = self.key_rows(key as u32).end;
                }
                Some((ch, self.key_code(key as u32), self.row_weight(row)))
            })
    }

    pub fn row_text(&self, row_id: usize) -> &str {
        if row_id >= self.layout.candidate_count {
            return "";
        }
        self.layout
            .table_str(self.bytes(), table::ROW_TEXTS, row_id)
    }

    pub(crate) fn row_weight(&self, row_id: usize) -> i32 {
        if row_id >= self.layout.candidate_count {
            return 0;
        }
        self.layout
            .i32_at(self.bytes(), section::ROW_WEIGHTS, row_id)
    }

    pub(crate) fn row_annotation(&self, row_id: usize) -> &str {
        self.layout.row_annotation(self.bytes(), row_id)
    }

    pub fn key_rows(&self, key_id: u32) -> Range<usize> {
        self.layout
            .table_range(self.bytes(), table::KEY_ROWS, key_id as usize)
    }

    pub fn entry_view(&self, key_id: u32, row_id: u32) -> DictionaryEntryView<'_> {
        DictionaryEntryView::from_image(self, key_id, row_id)
    }

    pub(crate) fn row_range(
        &self,
        key_id: u32,
        rows: Range<usize>,
    ) -> impl Iterator<Item = DictionaryEntryView<'_>> {
        rows.map(move |row_id| DictionaryEntryView::from_image(self, key_id, row_id as u32))
    }

    pub fn key_is_authoritative(&self, key_id: u32) -> bool {
        !self
            .layout
            .table_range(self.bytes(), table::KEY_SYLLABLES, key_id as usize)
            .is_empty()
    }

    pub fn key_code(&self, key_id: u32) -> &str {
        if (key_id as usize) >= self.layout.key_count {
            return "";
        }
        self.layout
            .table_str(self.bytes(), table::KEY_CODES, key_id as usize)
    }

    #[inline]
    pub(crate) fn key_code_bytes(&self, key_id: u32) -> &[u8] {
        if (key_id as usize) >= self.layout.key_count {
            return &[];
        }
        self.layout
            .table_bytes(self.bytes(), table::KEY_CODES, key_id as usize)
    }

    pub(crate) fn key_max_weight(&self, key_id: u32) -> i32 {
        self.layout.key_max_weight(self.bytes(), key_id as usize)
    }

    pub fn key_syllables(&self, key_id: u32) -> SyllableIter<'_> {
        let range = self
            .layout
            .table_range(self.bytes(), table::KEY_SYLLABLES, key_id as usize);
        SyllableIter {
            dictionary: self,
            next: range.start,
            end: range.end,
        }
    }

    pub(crate) fn key_syllable_id(&self, position: usize) -> u16 {
        let count = self.layout.item_count(section::KEY_SYLLABLE_IDS, 2);
        if position >= count {
            return u16::MAX;
        }
        self.layout
            .u16_at(self.bytes(), section::KEY_SYLLABLE_IDS, position)
    }

    #[inline]
    pub(crate) fn syllable_bytes(&self, syllable_id: usize) -> &[u8] {
        if syllable_id >= self.layout.syllable_count {
            return &[];
        }
        self.layout
            .table_bytes(self.bytes(), table::SYLLABLES, syllable_id)
    }

    #[inline]
    pub(crate) fn syllable_text(&self, syllable_id: usize) -> &str {
        self.layout.syllable_str(self.bytes(), syllable_id)
    }

    fn lower_bound_code_bytes(&self, code: &[u8]) -> usize {
        partition_point(self.layout.key_count, |pos| {
            self.key_code_bytes(pos as u32) < code
        })
    }

    pub(crate) fn node(&self, node_index: usize) -> TrieNodeView {
        self.layout.node(self.bytes(), node_index)
    }

    pub(crate) fn trie_symbol(&self, node_index: usize, label_offset: usize) -> u16 {
        let node = self.node(node_index);
        let pos = node.label_start.saturating_add(label_offset);
        if pos >= self.layout.label_count {
            return u16::MAX;
        }
        self.layout
            .u16_at(self.bytes(), section::SPELLING_LABELS, pos)
    }

    pub(crate) fn trie_state_for_child(&self, child_index: usize) -> TrieCursor {
        let child = self.node(child_index);
        TrieCursor {
            node_index: child_index as u32,
            step: if child.label_len == 1 { 0 } else { 1 },
        }
    }

    fn trie_child_range(&self, node: TrieNodeView) -> Range<usize> {
        let end = node
            .child_start
            .saturating_add(node.child_count)
            .min(self.layout.spelling_node_count);
        node.child_start.min(end)..end
    }

    pub(crate) fn trie_advance(&self, state: TrieCursor, symbol: u16) -> Option<TrieCursor> {
        let node = self.node(state.node_index as usize);
        if state.step > 0 {
            if usize::from(state.step) >= node.label_len
                || self.trie_symbol(state.node_index as usize, usize::from(state.step)) != symbol
            {
                return None;
            }
            return Some(advance_label_cursor(
                state.node_index,
                state.step,
                node.label_len,
            ));
        }
        let children = self.trie_child_range(node);
        let child = children.start
            + partition_point(children.len(), |offset| {
                self.trie_symbol(children.start + offset, 0) < symbol
            });
        (child < children.end && self.trie_symbol(child, 0) == symbol)
            .then(|| self.trie_state_for_child(child))
    }

    pub(crate) fn trie_children(&self, state: TrieCursor, initial: u8) -> TrieChildIter {
        if state.step > 0 {
            TrieChildIter::Internal(Some(state))
        } else {
            let node = self.node(state.node_index as usize);
            let mut children = self.trie_child_range(node);
            // Child labels are ordered by syllable id. Restrict broad branches
            // before decoding strings; small branches are cheaper to scan.
            if children.len() >= 16 && initial.is_ascii_lowercase() {
                let ids = &self.syllable_index.initial_ranges[usize::from(initial - b'a')];
                children.start += partition_point(children.len(), |offset| {
                    usize::from(self.trie_symbol(children.start + offset, 0)) < ids.start
                });
                children.end = children.start
                    + partition_point(children.len(), |offset| {
                        usize::from(self.trie_symbol(children.start + offset, 0)) < ids.end
                    });
            }
            TrieChildIter::Children(children)
        }
    }

    pub(crate) fn trie_max_weight(&self, state: TrieCursor) -> i32 {
        self.node(state.node_index as usize).max_weight
    }

    pub(crate) fn trie_terminal(&self, state: TrieCursor) -> Option<usize> {
        if state.step != 0 {
            return None;
        }
        let terminal = self.node(state.node_index as usize).terminal_id;
        (terminal != EMPTY_ID && (terminal as usize) < self.layout.key_count)
            .then_some(terminal as usize)
    }

    #[inline]
    pub(crate) fn syllable_id(&self, syllable: &str) -> Option<u16> {
        self.syllable_index.get(self, syllable.as_bytes())
    }
}

fn advance_label_cursor(node_index: u32, step: u8, label_len: usize) -> TrieCursor {
    let next_step = step + 1;
    TrieCursor {
        node_index,
        step: if usize::from(next_step) == label_len {
            0
        } else {
            next_step
        },
    }
}

pub(crate) enum TrieChildIter {
    Internal(Option<TrieCursor>),
    Children(Range<usize>),
}

impl TrieChildIter {
    pub(crate) fn next_with(&mut self, dictionary: &MemoryDictionary) -> Option<(u16, TrieCursor)> {
        match self {
            Self::Internal(slot) => {
                let state = slot.take()?;
                let node_index = state.node_index as usize;
                let node = dictionary.node(node_index);
                let step = usize::from(state.step);
                if step >= node.label_len {
                    return None;
                }
                let symbol = dictionary.trie_symbol(node_index, step);
                Some((
                    symbol,
                    advance_label_cursor(state.node_index, state.step, node.label_len),
                ))
            }
            Self::Children(range) => {
                let child = range.next()?;
                let symbol = dictionary.trie_symbol(child, 0);
                Some((symbol, dictionary.trie_state_for_child(child)))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(dictionary);
}
