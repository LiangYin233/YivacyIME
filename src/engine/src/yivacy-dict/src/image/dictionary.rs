//! The mapped dictionary: lookups, row accessors and trie helpers.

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
            .field("code_count", &self.layout.code_count)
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
        ((row_id as usize) < self.layout.candidate_count)
            .then(|| DictionaryEntryView::from_image(self, row_id))
    }

    pub fn lookup(&self, code: &str, limit: usize) -> DictionaryEntryIter<'_> {
        if limit == 0 {
            return DictionaryEntryIter::new(self, 0, 0);
        }
        let Some(code_id) = self.find_code_id(code) else {
            return DictionaryEntryIter::new(self, 0, 0);
        };
        let start =
            self.layout
                .u32_at(self.bytes(), section::CODE_BUCKET_OFFSETS, code_id) as usize;
        let end = self
            .layout
            .u32_at(self.bytes(), section::CODE_BUCKET_OFFSETS, code_id + 1)
            as usize;
        DictionaryEntryIter::new(self, start, start + end.saturating_sub(start).min(limit))
    }

    pub fn lookup_reading<'a>(
        &'a self,
        code: &str,
        syllables: &'a [String],
        limit: usize,
    ) -> impl Iterator<Item = DictionaryEntryView<'a>> + 'a {
        self.lookup_edge(code, Some(syllables), limit)
    }

    pub fn lookup_edge<'a>(
        &'a self,
        code: &str,
        reading: Option<&'a [String]>,
        limit: usize,
    ) -> impl Iterator<Item = DictionaryEntryView<'a>> + 'a {
        self.lookup(code, usize::MAX)
            .filter(move |entry| {
                reading.is_none_or(|reading| syllables_equal(entry.syllables(), reading))
            })
            .take(limit)
    }

    pub fn entries(&self) -> DictionaryEntryIter<'_> {
        DictionaryEntryIter::new(self, 0, self.layout.candidate_count)
    }

    pub fn codes(&self) -> impl Iterator<Item = String> + '_ {
        (0..self.layout.code_count).map(|code_id| self.code_for_id(code_id))
    }

    pub fn codes_with_prefix<'a>(&'a self, prefix: &str) -> impl Iterator<Item = String> + 'a {
        let first = self.lower_bound_code(prefix);
        let prefix = prefix.to_owned();
        (first..self.layout.code_count)
            .map(move |code_id| self.code_for_id(code_id))
            .take_while(move |code| code.starts_with(&prefix))
    }

    pub fn matching_code_prefixes<'a>(&'a self, input: &'a str) -> CodePrefixMatches<'a> {
        CodePrefixMatches {
            dictionary: self,
            input,
            cursor: Some(TrieCursor {
                node_index: 0,
                step: 0,
            }),
            byte_offset: 0,
        }
    }

    pub fn single_syllable_codes_for_initial(
        &self,
        initial: char,
    ) -> impl Iterator<Item = String> + '_ {
        let index = if initial.is_ascii_lowercase() {
            usize::from(initial as u8 - b'a')
        } else {
            26
        };
        let start =
            self.layout
                .u32_at(self.bytes(), section::SINGLE_SYLLABLE_OFFSETS, index) as usize;
        let end = self
            .layout
            .u32_at(self.bytes(), section::SINGLE_SYLLABLE_OFFSETS, index + 1)
            as usize;
        (start..end).map(move |position| {
            let code_id =
                self.layout
                    .u32_at(self.bytes(), section::SINGLE_SYLLABLE_CODE_IDS, position)
                    as usize;
            self.code_for_id(code_id)
        })
    }

    pub fn to_jsonl(&self) -> String {
        let mut output = String::new();
        for entry in self.entries() {
            let text = serde_json::to_string(entry.text()).expect("a Rust string is valid JSON");
            let code = serde_json::to_string(&entry.code()).expect("a Rust string is valid JSON");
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

    pub(crate) fn row_is_authoritative(&self, row_id: usize) -> bool {
        self.layout.authority(self.bytes(), row_id)
    }

    fn row_reading_or_literal_id(&self, row_id: usize) -> usize {
        self.layout
            .u32_at(self.bytes(), section::ROW_READING_IDS, row_id) as usize
    }

    pub(crate) fn row_syllables(&self, row_id: usize) -> SyllableIter<'_> {
        if !self.row_is_authoritative(row_id) {
            return SyllableIter {
                source: SyllableIterSource::Image(self),
                next: 0,
                end: 0,
            };
        }
        self.reading_syllables(self.row_reading_or_literal_id(row_id))
    }

    pub(crate) fn reading_syllables(&self, reading_id: usize) -> SyllableIter<'_> {
        let start = self
            .layout
            .u32_at(self.bytes(), section::READING_SYLLABLE_OFFSETS, reading_id)
            as usize;
        let end = self.layout.u32_at(
            self.bytes(),
            section::READING_SYLLABLE_OFFSETS,
            reading_id + 1,
        ) as usize;
        SyllableIter {
            source: SyllableIterSource::Image(self),
            next: start,
            end,
        }
    }

    pub(crate) fn reading_syllable_id(&self, position: usize) -> u16 {
        self.layout
            .u16_at(self.bytes(), section::READING_SYLLABLE_IDS, position)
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

    pub(crate) fn row_code(&self, row_id: usize) -> String {
        if self.row_is_authoritative(row_id) {
            self.reading_code(self.row_reading_or_literal_id(row_id))
        } else {
            self.literal_code(self.row_reading_or_literal_id(row_id))
                .to_owned()
        }
    }

    fn literal_code(&self, literal_id: usize) -> &str {
        let start = self
            .layout
            .u32_at(self.bytes(), section::LITERAL_CODE_OFFSETS, literal_id)
            as usize;
        let end = self
            .layout
            .u32_at(self.bytes(), section::LITERAL_CODE_OFFSETS, literal_id + 1)
            as usize;
        std::str::from_utf8(
            &self
                .layout
                .section_bytes(self.bytes(), section::LITERAL_CODE_POOL)[start..end],
        )
        .expect("validated literal code")
    }

    pub(crate) fn reading_code(&self, reading_id: usize) -> String {
        self.reading_syllables(reading_id).collect()
    }

    pub(crate) fn reading_code_cmp(
        &self,
        left_reading: usize,
        right_reading: usize,
    ) -> std::cmp::Ordering {
        self.reading_syllables(left_reading)
            .flat_map(str::bytes)
            .cmp(self.reading_syllables(right_reading).flat_map(str::bytes))
    }

    fn reading_representative_row(&self, reading_id: usize) -> usize {
        self.layout.u32_at(
            self.bytes(),
            section::READING_REPRESENTATIVE_ROWS,
            reading_id,
        ) as usize
    }

    pub(crate) fn reading_max_weight(&self, reading_id: usize) -> i32 {
        self.row_weight(self.reading_representative_row(reading_id))
    }

    pub(crate) fn code_for_id(&self, code_id: usize) -> String {
        let row_id =
            self.layout
                .u32_at(self.bytes(), section::CODE_BUCKET_OFFSETS, code_id) as usize;
        self.row_code(row_id)
    }

    fn lower_bound_code(&self, prefix: &str) -> usize {
        let mut low = 0usize;
        let mut high = self.layout.code_count;
        while low < high {
            let middle = low + (high - low) / 2;
            if self.code_for_id(middle).as_str() < prefix {
                low = middle + 1;
            } else {
                high = middle;
            }
        }
        low
    }

    pub(crate) fn node(&self, spelling: bool, node_index: usize) -> TrieNodeView {
        let logical_section = if spelling {
            section::SPELLING_LOGICAL_IDS
        } else {
            section::CODE_LOGICAL_IDS
        };
        TrieNodeView {
            child_start: self
                .layout
                .node_child_start(self.bytes(), spelling, node_index),
            child_count: self
                .layout
                .node_child_count(self.bytes(), spelling, node_index),
            label_start: self
                .layout
                .node_label_start(self.bytes(), spelling, node_index),
            label_len: self
                .layout
                .node_label_len(self.bytes(), spelling, node_index),
            terminal_id: self
                .layout
                .node_terminal(self.bytes(), spelling, node_index),
            max_weight: self
                .layout
                .node_max_weight(self.bytes(), spelling, node_index),
            logical_id: self
                .layout
                .u24_at(self.bytes(), logical_section, node_index),
        }
    }

    pub(crate) fn trie_symbol(
        &self,
        spelling: bool,
        node_index: usize,
        label_offset: usize,
    ) -> u16 {
        let node = self.node(spelling, node_index);
        let symbol_index = node.label_start + label_offset;
        if spelling {
            self.layout
                .u16_at(self.bytes(), section::SPELLING_LABELS, symbol_index)
        } else {
            u16::from(
                self.layout
                    .section_bytes(self.bytes(), section::CODE_LABELS)[symbol_index],
            )
        }
    }

    pub(crate) fn trie_state_for_child(&self, spelling: bool, child_index: usize) -> TrieCursor {
        let child = self.node(spelling, child_index);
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

    pub(crate) fn trie_advance(
        &self,
        spelling: bool,
        state: TrieCursor,
        symbol: u16,
    ) -> Option<TrieCursor> {
        let node = self.node(spelling, state.node_index as usize);
        if state.step > 0 {
            if usize::from(state.step) >= node.label_len
                || self.trie_symbol(spelling, state.node_index as usize, usize::from(state.step))
                    != symbol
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
            let child_symbol = self.trie_symbol(spelling, middle, 0);
            match child_symbol.cmp(&symbol) {
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
                std::cmp::Ordering::Equal => {
                    return Some(self.trie_state_for_child(spelling, middle))
                }
            }
        }
        None
    }

    pub(crate) fn trie_children(&self, spelling: bool, state: TrieCursor) -> TrieChildIter<'_> {
        let node = self.node(spelling, state.node_index as usize);
        if state.step > 0 {
            TrieChildIter {
                dictionary: self,
                spelling,
                state,
                next_child: 0,
                end_child: 0,
                internal: true,
            }
        } else {
            TrieChildIter {
                dictionary: self,
                spelling,
                state,
                next_child: node.child_start,
                end_child: node.child_start + node.child_count,
                internal: false,
            }
        }
    }

    pub(crate) fn trie_logical_id(&self, spelling: bool, state: TrieCursor) -> u32 {
        let node = self.node(spelling, state.node_index as usize);
        if state.step == 0 {
            node.logical_id
        } else {
            node.logical_id - (node.label_len as u32) + u32::from(state.step)
        }
    }

    pub(crate) fn trie_max_weight(&self, spelling: bool, state: TrieCursor) -> i32 {
        self.node(spelling, state.node_index as usize).max_weight
    }

    pub(crate) fn trie_terminal(&self, spelling: bool, state: TrieCursor) -> Option<usize> {
        if state.step != 0 {
            return None;
        }
        let terminal = self.node(spelling, state.node_index as usize).terminal_id;
        (terminal != EMPTY_ID).then_some(terminal as usize)
    }

    fn find_code_id(&self, code: &str) -> Option<usize> {
        let mut state = TrieCursor {
            node_index: 0,
            step: 0,
        };
        for byte in code.bytes() {
            state = self.trie_advance(false, state, u16::from(byte))?;
        }
        self.trie_terminal(false, state)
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

fn syllables_equal<'a>(left: SyllableIter<'a>, right: &[String]) -> bool {
    left.eq(right.iter().map(String::as_str))
}
