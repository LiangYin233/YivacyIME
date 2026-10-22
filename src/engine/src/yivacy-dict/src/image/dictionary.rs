//! The mapped dictionary: lookups, key accessors and trie helpers.

use super::*;

pub struct MemoryDictionary {
    pub(crate) backing: Arc<dyn DictionaryBacking>,
    pub(crate) layout: ImageLayout,
    pub(crate) owner_id: u64,
}

impl Clone for MemoryDictionary {
    fn clone(&self) -> Self {
        Self {
            backing: Arc::clone(&self.backing),
            layout: self.layout,
            owner_id: self.owner_id,
        }
    }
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

pub(crate) type SpellingPending =
    BinaryHeap<Reverse<(Reverse<i32>, i32, usize, u32, usize, TrieCursor)>>;

impl MemoryDictionary {
    pub fn new(entries: impl IntoIterator<Item = DictionaryEntry>) -> Self {
        Self::try_new(entries).expect("dictionary rows fit in the compiled image format")
    }

    pub fn try_new(
        entries: impl IntoIterator<Item = DictionaryEntry>,
    ) -> Result<Self, YivacyError> {
        let bytes = compile_image(entries)?;
        Self::from_bytes(bytes)
    }

    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, YivacyError> {
        Self::from_backing(Arc::new(OwnedBacking::new(bytes)))
    }

    pub fn from_backing(backing: Arc<dyn DictionaryBacking>) -> Result<Self, YivacyError> {
        let layout = ImageLayout::parse(backing.as_bytes())?;
        Ok(Self {
            backing,
            layout,
            owner_id: new_entry_owner_id(),
        })
    }

    pub fn to_image_bytes(&self) -> &[u8] {
        self.backing.as_bytes()
    }

    pub fn image_size_bytes(&self) -> usize {
        self.backing.as_bytes().len()
    }

    pub fn image_section_sizes(&self) -> impl Iterator<Item = (&'static str, usize)> + '_ {
        SECTION_NAMES
            .iter()
            .copied()
            .zip(self.layout.sections.iter().map(|section| section.length))
    }

    pub fn owner_id(&self) -> u64 {
        self.owner_id
    }

    pub fn candidate_count(&self) -> usize {
        self.layout.candidate_count
    }

    pub fn key_count(&self) -> usize {
        self.layout.key_count
    }

    pub fn reading_count(&self) -> usize {
        self.layout.reading_count
    }

    pub fn literal_count(&self) -> usize {
        self.layout.key_count - self.layout.reading_count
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

    pub fn row_view(&self, row_id: u32) -> Option<DictionaryEntryView<'_>> {
        if row_id as usize >= self.layout.candidate_count {
            return None;
        }
        let key_id = self.key_for_row(row_id as usize);
        Some(DictionaryEntryView::from_image(self, key_id, row_id))
    }

    pub fn key_is_authoritative(&self, key_id: u32) -> bool {
        (key_id as usize) < self.layout.reading_count
    }

    pub fn key_code(&self, key_id: u32) -> &str {
        let key_id = key_id as usize;
        let start = self.layout.key_code_start(self.bytes(), key_id);
        let end = self.layout.key_code_end(self.bytes(), key_id);
        std::str::from_utf8(
            &self.layout.section_bytes(self.bytes(), section::CODE_POOL)[start..end],
        )
        .expect("validated key code")
    }

    pub fn key_max_weight(&self, key_id: u32) -> i32 {
        self.layout.key_max_weight(self.bytes(), key_id as usize)
    }

    pub fn key_syllables(&self, key_id: u32) -> SyllableIter<'_> {
        if !self.key_is_authoritative(key_id) {
            return SyllableIter {
                source: SyllableIterSource::Image(self),
                next: 0,
                end: 0,
            };
        }
        let start = self
            .layout
            .key_syllable_start(self.bytes(), key_id as usize);
        let end = self.layout.key_syllable_end(self.bytes(), key_id as usize);
        SyllableIter {
            source: SyllableIterSource::Image(self),
            next: start,
            end,
        }
    }

    pub fn key_row_count(&self, key_id: u32) -> usize {
        let key_id = key_id as usize;
        let start = self.layout.key_row_start(self.bytes(), key_id);
        let end = self.layout.key_row_end(self.bytes(), key_id);
        end.saturating_sub(start)
    }

    /// Iterates every row of one key, ordered by descending weight.
    pub fn lookup_key(&self, key_id: u32, limit: usize) -> DictionaryEntryIter<'_> {
        if key_id as usize >= self.layout.key_count {
            return DictionaryEntryIter::empty(self);
        }
        DictionaryEntryIter::new_key(self, key_id, limit)
    }

    /// Iterates every row whose key code equals `code`.
    ///
    /// Distinct readings that flatten to the same code share the query but
    /// retain separate key records and syllable sequences.
    pub fn lookup(&self, code: &str, limit: usize) -> DictionaryEntryIter<'_> {
        if limit == 0 {
            return DictionaryEntryIter::empty(self);
        }
        let (start, end) = self.code_range(code);
        DictionaryEntryIter::new_by_code(self, start, end, limit)
    }

    pub fn lookup_reading<'a>(
        &'a self,
        code: &str,
        syllables: &[String],
        limit: usize,
    ) -> DictionaryEntryIter<'a> {
        self.lookup_edge(code, Some(syllables), limit)
    }

    pub fn lookup_edge<'a>(
        &'a self,
        code: &str,
        reading: Option<&[String]>,
        limit: usize,
    ) -> DictionaryEntryIter<'a> {
        if limit == 0 {
            return DictionaryEntryIter::empty(self);
        }
        match reading {
            Some(syllables) => {
                let (start, end) = self.code_range(code);
                let key_ids: Vec<u32> = (start..end)
                    .map(|position| self.layout.key_id_by_code(self.bytes(), position))
                    .filter(|&key_id| {
                        self.key_syllables(key_id)
                            .eq(syllables.iter().map(String::as_str))
                    })
                    .collect();
                DictionaryEntryIter::new_key_ids(self, key_ids, limit)
            }
            None => {
                let start = self.lower_bound_code(code);
                let end = self.upper_bound_code(code);
                DictionaryEntryIter::new_literal_by_code(self, start, end, limit)
            }
        }
    }

    pub fn entries(&self) -> AllDictionaryEntryIter<'_> {
        AllDictionaryEntryIter::new(self)
    }

    pub fn codes(&self) -> CodeIter<'_> {
        CodeIter {
            dictionary: self,
            next_position: 0,
            previous: None,
        }
    }

    pub fn codes_with_prefix<'a>(&'a self, prefix: &str) -> CodePrefixIter<'a> {
        CodePrefixIter {
            dictionary: self,
            prefix: prefix.to_owned(),
            next_position: self.lower_bound_code(prefix),
            previous: None,
        }
    }

    pub fn single_syllable_codes_for_initial(&self, initial: char) -> std::vec::IntoIter<String> {
        let root = TrieCursor {
            node_index: 0,
            step: 0,
        };
        let mut codes = Vec::new();
        for (syllable_id, cursor) in self.trie_children(root) {
            if cursor.step != 0 {
                continue;
            }
            let Some(key_id) = self.trie_terminal(cursor) else {
                continue;
            };
            if self.key_code(key_id as u32).chars().next() != Some(initial) {
                continue;
            }
            let syllable = self.syllable_text(usize::from(syllable_id));
            if !syllable.starts_with(initial) {
                continue;
            }
            codes.push(self.key_code(key_id as u32).to_owned());
        }
        codes.sort();
        codes.dedup();
        codes.into_iter()
    }

    pub fn to_jsonl(&self) -> String {
        let mut output = String::new();
        for entry in self.entries() {
            let text = serde_json::to_string(entry.text()).expect("a Rust string is valid JSON");
            let code = serde_json::to_string(entry.code()).expect("a Rust string is valid JSON");
            if entry.reading_is_authoritative() {
                let syllables: Vec<String> = entry.syllables().map(str::to_owned).collect();
                let syllables =
                    serde_json::to_string(&syllables).expect("syllables are valid JSON");
                output.push_str(&format!(
                    "{{\"text\":{text},\"code\":{code},\"syllables\":{syllables},\"weight\":{}}}\n",
                    entry.weight()
                ));
            } else {
                output.push_str(&format!(
                    "{{\"text\":{text},\"code\":{code},\"syllables\":null,\"weight\":{}}}\n",
                    entry.weight()
                ));
            }
        }
        output
    }

    pub fn from_jsonl(contents: &str) -> Result<Self, YivacyError> {
        Self::try_new(crate::decode_jsonl_entries(contents)?)
    }
}

impl MemoryDictionary {
    pub(crate) fn bytes(&self) -> &[u8] {
        self.backing.as_bytes()
    }

    pub(crate) fn row_text(&self, row_id: usize) -> &str {
        let start = self
            .layout
            .u32_at(self.bytes(), section::ROW_TEXT_OFFSETS, row_id) as usize;
        let end = self
            .layout
            .u32_at(self.bytes(), section::ROW_TEXT_OFFSETS, row_id + 1) as usize;
        std::str::from_utf8(
            &self.layout.section_bytes(self.bytes(), section::TEXT_POOL)[start..end],
        )
        .expect("validated row text")
    }

    pub(crate) fn row_weight(&self, row_id: usize) -> i32 {
        self.layout
            .i32_at(self.bytes(), section::ROW_WEIGHTS, row_id)
    }

    pub(crate) fn key_row_start(&self, key_id: u32) -> usize {
        self.layout.key_row_start(self.bytes(), key_id as usize)
    }

    pub(crate) fn key_row_end(&self, key_id: u32) -> usize {
        self.layout.key_row_end(self.bytes(), key_id as usize)
    }

    pub(crate) fn key_for_row(&self, row: usize) -> u32 {
        let mut low = 0usize;
        let mut high = self.layout.key_count;
        while low < high {
            let middle = low + (high - low) / 2;
            if self.layout.key_row_end(self.bytes(), middle) <= row {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        low as u32
    }

    pub(crate) fn key_syllable_id(&self, position: usize) -> u16 {
        self.layout
            .u16_at(self.bytes(), section::KEY_SYLLABLE_IDS, position)
    }

    pub(crate) fn syllable_text(&self, syllable_id: usize) -> &str {
        let start =
            self.layout
                .u32_at(self.bytes(), section::SYLLABLE_OFFSETS, syllable_id) as usize;
        let end = self
            .layout
            .u32_at(self.bytes(), section::SYLLABLE_OFFSETS, syllable_id + 1)
            as usize;
        std::str::from_utf8(
            &self
                .layout
                .section_bytes(self.bytes(), section::SYLLABLE_POOL)[start..end],
        )
        .expect("validated syllable text")
    }

    pub(crate) fn key_code_cmp(&self, key_id: u32, code: &str) -> std::cmp::Ordering {
        self.key_code(key_id).cmp(code)
    }

    pub(crate) fn lower_bound_code(&self, code: &str) -> usize {
        let mut low = 0usize;
        let mut high = self.layout.key_count;
        while low < high {
            let middle = low + (high - low) / 2;
            let key_id = self.layout.key_id_by_code(self.bytes(), middle);
            if self.key_code_cmp(key_id, code) == std::cmp::Ordering::Less {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        low
    }

    pub(crate) fn upper_bound_code(&self, code: &str) -> usize {
        let mut low = 0usize;
        let mut high = self.layout.key_count;
        while low < high {
            let middle = low + (high - low) / 2;
            let key_id = self.layout.key_id_by_code(self.bytes(), middle);
            if self.key_code_cmp(key_id, code) != std::cmp::Ordering::Greater {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        low
    }

    pub(crate) fn code_range(&self, code: &str) -> (usize, usize) {
        (self.lower_bound_code(code), self.upper_bound_code(code))
    }

    pub(crate) fn node(&self, node_index: usize) -> TrieNodeView {
        TrieNodeView {
            child_start: self.layout.node_child_start(self.bytes(), node_index),
            child_count: self.layout.node_child_count(self.bytes(), node_index),
            label_start: self.layout.node_label_start(self.bytes(), node_index),
            label_len: self.layout.node_label_len(self.bytes(), node_index),
            terminal_id: self.layout.node_terminal(self.bytes(), node_index),
            max_weight: self.layout.node_max_weight(self.bytes(), node_index),
            logical_id: self.layout.node_logical_id(self.bytes(), node_index),
        }
    }

    pub(crate) fn trie_symbol(&self, node_index: usize, label_offset: usize) -> u16 {
        let node = self.node(node_index);
        let symbol_index = node.label_start + label_offset;
        self.layout
            .u16_at(self.bytes(), section::SPELLING_LABELS, symbol_index)
    }

    pub(crate) fn trie_state_for_child(&self, child_index: usize) -> TrieCursor {
        let child = self.node(child_index);
        if child.label_len == 1 {
            TrieCursor {
                node_index: child_index as u32,
                step: 0,
            }
        } else {
            TrieCursor {
                node_index: child_index as u32,
                step: 1,
            }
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
            let step = state.step + 1;
            return Some(if usize::from(step) == node.label_len {
                TrieCursor {
                    node_index: state.node_index,
                    step: 0,
                }
            } else {
                TrieCursor {
                    node_index: state.node_index,
                    step,
                }
            });
        }
        let mut low = node.child_start;
        let mut high = low + node.child_count;
        while low < high {
            let middle = low + (high - low) / 2;
            let child_symbol = self.trie_symbol(middle, 0);
            match child_symbol.cmp(&symbol) {
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
                std::cmp::Ordering::Equal => return Some(self.trie_state_for_child(middle)),
            }
        }
        None
    }

    pub(crate) fn trie_children(&self, state: TrieCursor) -> TrieChildIter<'_> {
        let node = self.node(state.node_index as usize);
        if state.step > 0 {
            TrieChildIter {
                dictionary: self,
                state,
                next_child: 0,
                end_child: 0,
                internal: true,
            }
        } else {
            TrieChildIter {
                dictionary: self,
                state,
                next_child: node.child_start,
                end_child: node.child_start + node.child_count,
                internal: false,
            }
        }
    }

    pub(crate) fn trie_logical_id(&self, state: TrieCursor) -> u32 {
        let node = self.node(state.node_index as usize);
        if state.step == 0 {
            node.logical_id
        } else {
            node.logical_id - (node.label_len as u32) + u32::from(state.step)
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
        let mut low = 0usize;
        let mut high = self.layout.syllable_count;
        while low < high {
            let middle = low + (high - low) / 2;
            match self.syllable_text(middle).cmp(syllable) {
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
                std::cmp::Ordering::Equal => return u16::try_from(middle).ok(),
            }
        }
        None
    }
}
