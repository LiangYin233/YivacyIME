//! Mapped dictionary access, entry views, and lookup iterators.

use crate::image::{
    corrupt, partition_point, section, table, ImageLayout, TrieNodeView, DATA_START, EMPTY_ID,
};
use crate::prefix_index::{LexicalPrefixIndex, PrefixIndexNode};
use crate::DictionaryEntry;
use std::ops::Range;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use yivacy_types::{ErrorCode, YivacyError};

static NEXT_DICTIONARY_OWNER_ID: AtomicU64 = AtomicU64::new(1);

fn next_dictionary_owner_id() -> u64 {
    NEXT_DICTIONARY_OWNER_ID.fetch_add(1, Ordering::Relaxed)
}

enum ImageBacking {
    Owned(Vec<u8>),
    Mapped(memmap2::Mmap),
}

impl AsRef<[u8]> for ImageBacking {
    fn as_ref(&self) -> &[u8] {
        match self {
            Self::Owned(bytes) => bytes,
            Self::Mapped(mapping) => mapping,
        }
    }
}

/// Memory-maps a dictionary image file and structurally validates it in place.
pub fn load_image_file(path: &Path) -> Result<MemoryDictionary, YivacyError> {
    let file = std::fs::File::open(path).map_err(|_| YivacyError::new(ErrorCode::Io))?;
    let metadata = file
        .metadata()
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    if metadata.len() < DATA_START as u64 {
        return Err(corrupt());
    }
    // SAFETY: the file handle stays open while creating the read-only map, and
    // `from_backing` validates every section before returning the dictionary.
    let mapping = unsafe {
        memmap2::MmapOptions::new()
            .map(&file)
            .map_err(|_| YivacyError::new(ErrorCode::Io))?
    };
    MemoryDictionary::from_backing(Arc::new(ImageBacking::Mapped(mapping)))
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct EntryIdentity {
    pub owner_id: u64,
    pub row_id: u32,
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

    pub fn identity(self) -> EntryIdentity {
        EntryIdentity {
            owner_id: self.dictionary.owner_id,
            row_id: self.row_id,
        }
    }

    pub fn text(self) -> &'a str {
        self.dictionary.row_text(self.row_id as usize)
    }

    pub fn code(self) -> &'a str {
        self.dictionary.key_code(self.key_id)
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
        Some(self.dictionary.syllable_text(syllable_id as usize))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.end - self.next;
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for SyllableIter<'_> {}

/// Reading tokens that are not pinyin syllables (for example `bluetooth`),
/// bucketed by first letter.
#[derive(Default)]
pub(crate) struct NonPinyinTokenIndex {
    pub(crate) by_first_byte: [Vec<u16>; 26],
    pub(crate) max_token_len: usize,
}

impl NonPinyinTokenIndex {
    fn build(dictionary: &MemoryDictionary) -> Self {
        let mut index = Self::default();
        for id in 0..dictionary.layout.syllable_count {
            let text = dictionary.syllable_text(id);
            let Some(first) = text.bytes().next().filter(u8::is_ascii_lowercase) else {
                continue;
            };
            if yivacy_pinyin::is_pinyin_syllable(text) {
                continue;
            }
            let token_id = u16::try_from(id).expect("image validation bounds syllable ids to u16");
            index.by_first_byte[usize::from(first - b'a')].push(token_id);
            index.max_token_len = index.max_token_len.max(text.len());
        }
        index
    }
}

#[derive(Clone)]
pub struct MemoryDictionary {
    backing: Arc<ImageBacking>,
    pub(crate) layout: ImageLayout,
    pub(crate) owner_id: u64,
    pub(crate) prefix_index: Arc<LexicalPrefixIndex>,
    pub(crate) non_pinyin_tokens: Arc<NonPinyinTokenIndex>,
    pub(crate) key_uniform_unit_len: Arc<[bool]>,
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
        Self::from_backing(Arc::new(ImageBacking::Owned(bytes)))
    }

    fn from_backing(backing: Arc<ImageBacking>) -> Result<Self, YivacyError> {
        let (layout, row_metrics) = ImageLayout::parse(backing.as_ref().as_ref())?;
        let mut dictionary = Self {
            backing,
            layout,
            owner_id: next_dictionary_owner_id(),
            prefix_index: Arc::new(LexicalPrefixIndex::default()),
            non_pinyin_tokens: Arc::new(NonPinyinTokenIndex::default()),
            key_uniform_unit_len: Arc::from([]),
        };
        let mut uniform = Vec::with_capacity(dictionary.layout.key_count);
        for key_id in 0..dictionary.layout.key_count {
            let rows = dictionary.key_rows(key_id as u32);
            let slice = &row_metrics[rows];
            let first_len = slice.first().map_or(0, |metric| metric.unit_len);
            uniform.push(slice.iter().all(|metric| metric.unit_len == first_len));
        }
        dictionary.key_uniform_unit_len = uniform.into();
        dictionary.prefix_index = Arc::new(LexicalPrefixIndex::build(&dictionary, &row_metrics));
        dictionary.non_pinyin_tokens = Arc::new(NonPinyinTokenIndex::build(&dictionary));
        Ok(dictionary)
    }

    pub fn to_image_bytes(&self) -> &[u8] {
        self.backing.as_ref().as_ref()
    }

    #[cfg(test)]
    pub(crate) fn owner_id(&self) -> u64 {
        self.owner_id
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

    /// Returns whether every row of `key_id` shares the same character unit length.
    pub fn key_has_uniform_unit_len(&self, key_id: u32) -> bool {
        self.key_uniform_unit_len
            .get(key_id as usize)
            .copied()
            .unwrap_or(false)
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
        let start = bounds.start
            + partition_point(bounds.len(), |offset| {
                self.key_code((bounds.start + offset) as u32) < prefix
            });
        let prefix_len = partition_point(bounds.end - start, |offset| {
            self.key_code((start + offset) as u32).starts_with(prefix)
        });
        let prefix_end = start + prefix_len;
        let exact_len = partition_point(prefix_len, |offset| {
            self.key_code((start + offset) as u32).len() == prefix.len()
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

    /// Iterates rows matching a segmentation edge (`code` + optional exact `reading`).
    pub fn lookup_edge<'a>(
        &'a self,
        code: &str,
        reading: Option<&[String]>,
        limit: usize,
    ) -> impl Iterator<Item = DictionaryEntryView<'a>> + use<'a> {
        let key_id = if limit == 0 {
            None
        } else {
            self.resolve_edge_key_id(code, reading)
        };
        key_id
            .into_iter()
            .flat_map(move |key_id| self.lookup_key(key_id, limit))
    }

    pub fn entries(&self) -> impl Iterator<Item = DictionaryEntryView<'_>> {
        (0..self.layout.key_count).flat_map(|key_id| self.lookup_key(key_id as u32, usize::MAX))
    }

    /// Returns whether any key code starts with `prefix`.
    pub fn has_code_with_prefix(&self, prefix: &str) -> bool {
        let pos = self.lower_bound_code(prefix);
        pos < self.layout.key_count && self.key_code(pos as u32).starts_with(prefix)
    }

    /// Returns the key range covered by a lexical code prefix.
    pub fn prefix_code_range(&self, prefix: &str) -> Range<usize> {
        let start = self.lower_bound_code(prefix);
        let len = partition_point(self.layout.key_count - start, |offset| {
            self.key_code((start + offset) as u32).starts_with(prefix)
        });
        start..start + len
    }

    /// Returns the key range whose flattened code equals `code`.
    pub fn exact_code_range(&self, code: &str) -> Range<usize> {
        let start = self.lower_bound_code(code);
        let len = partition_point(self.layout.key_count - start, |offset| {
            self.key_code((start + offset) as u32) <= code
        });
        start..start + len
    }

    /// Returns the root of the lexical prefix index when the dictionary has rows.
    pub fn prefix_index_root(&self) -> Option<PrefixIndexNode<'_>> {
        PrefixIndexNode::root(self)
    }

    pub fn single_syllable_codes_for_initial(&self, initial: char) -> std::vec::IntoIter<String> {
        let root = self.node(0);
        let mut codes = Vec::new();
        for child_idx in root.child_start..root.child_start + root.child_count {
            let child = self.node(child_idx);
            if child.label_len == 1 && child.terminal_id != EMPTY_ID {
                let syllable_id =
                    self.layout
                        .u16_at(self.bytes(), section::SPELLING_LABELS, child.label_start);
                let syllable = self.syllable_text(usize::from(syllable_id));
                if syllable.starts_with(initial) && yivacy_pinyin::is_pinyin_syllable(syllable) {
                    codes.push(syllable.to_owned());
                }
            }
        }
        codes.into_iter()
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

    pub fn row_text(&self, row_id: usize) -> &str {
        self.layout
            .table_str(self.bytes(), table::ROW_TEXTS, row_id)
    }

    pub(crate) fn row_weight(&self, row_id: usize) -> i32 {
        self.layout
            .i32_at(self.bytes(), section::ROW_WEIGHTS, row_id)
    }

    pub(crate) fn row_annotation(&self, row_id: usize) -> &str {
        self.layout
            .table_str(self.bytes(), table::ROW_ANNOTATIONS, row_id)
    }

    pub fn key_rows(&self, key_id: u32) -> Range<usize> {
        self.layout
            .table_range(self.bytes(), table::KEY_ROWS, key_id as usize)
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

    pub(crate) fn key_code(&self, key_id: u32) -> &str {
        self.layout
            .table_str(self.bytes(), table::KEY_CODES, key_id as usize)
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
        self.layout
            .u16_at(self.bytes(), section::KEY_SYLLABLE_IDS, position)
    }

    pub(crate) fn syllable_text(&self, syllable_id: usize) -> &str {
        self.layout
            .table_str(self.bytes(), table::SYLLABLES, syllable_id)
    }

    fn lower_bound_code(&self, code: &str) -> usize {
        partition_point(self.layout.key_count, |pos| {
            self.key_code(pos as u32) < code
        })
    }

    pub(crate) fn node(&self, node_index: usize) -> TrieNodeView {
        self.layout.node(self.bytes(), node_index)
    }

    pub(crate) fn trie_symbol(&self, node_index: usize, label_offset: usize) -> u16 {
        let node = self.node(node_index);
        self.layout.u16_at(
            self.bytes(),
            section::SPELLING_LABELS,
            node.label_start + label_offset,
        )
    }

    pub(crate) fn trie_state_for_child(&self, child_index: usize) -> TrieCursor {
        let child = self.node(child_index);
        TrieCursor {
            node_index: child_index as u32,
            step: if child.label_len == 1 { 0 } else { 1 },
        }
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
        let child = node.child_start
            + partition_point(node.child_count, |offset| {
                self.trie_symbol(node.child_start + offset, 0) < symbol
            });
        (child < node.child_start + node.child_count && self.trie_symbol(child, 0) == symbol)
            .then(|| self.trie_state_for_child(child))
    }

    pub(crate) fn trie_children(&self, state: TrieCursor) -> TrieChildIter {
        if state.step > 0 {
            TrieChildIter::Internal(Some(state))
        } else {
            let node = self.node(state.node_index as usize);
            TrieChildIter::Children(node.child_start..node.child_start + node.child_count)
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
        (terminal != EMPTY_ID).then_some(terminal as usize)
    }

    pub(crate) fn syllable_id(&self, syllable: &str) -> Option<u16> {
        let found = partition_point(self.layout.syllable_count, |index| {
            self.syllable_text(index) < syllable
        });
        (found < self.layout.syllable_count && self.syllable_text(found) == syllable)
            .then(|| u16::try_from(found).ok())
            .flatten()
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
