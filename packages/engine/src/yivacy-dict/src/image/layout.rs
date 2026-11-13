//! Image section directory and the typed reads validated queries use.

use super::*;
use std::ops::Range;

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Section {
    pub offset: usize,
    pub length: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ImageLayout {
    pub candidate_count: usize,
    pub key_count: usize,
    pub reading_count: usize,
    pub syllable_count: usize,
    pub spelling_node_count: usize,
    pub total_weight: u64,
    pub minimum_positive_weight: i32,
    pub zero_weight_count: usize,
    pub sections: [Section; SECTION_COUNT],
}

impl ImageLayout {
    /// Parses and fully validates an image.
    ///
    /// Returns the layout together with the character length of every row,
    /// which validation measures anyway and the prefix index needs.
    pub(crate) fn parse(bytes: &[u8]) -> Result<(Self, Vec<u16>), YivacyError> {
        if bytes.len() < DATA_START || bytes.get(..HEADER_SIZE) != Some(MAGIC.as_slice()) {
            return Err(corrupt());
        }
        let directory_end = HEADER_SIZE + SECTION_COUNT * SECTION_ENTRY_SIZE;
        if bytes[directory_end..DATA_START]
            .iter()
            .any(|&byte| byte != 0)
        {
            return Err(corrupt());
        }
        let mut sections = [Section::default(); SECTION_COUNT];
        let mut expected_offset = DATA_START;
        for (index, section) in sections.iter_mut().enumerate() {
            let length = read_u32(bytes, HEADER_SIZE + index * SECTION_ENTRY_SIZE)? as usize;
            let offset = expected_offset;
            let end = offset.checked_add(length).ok_or_else(corrupt)?;
            bytes.get(offset..end).ok_or_else(corrupt)?;
            *section = Section { offset, length };
            expected_offset = if index + 1 == SECTION_COUNT {
                end
            } else {
                align_to_eight(end)
            };
            if bytes
                .get(end..expected_offset)
                .is_none_or(|padding| padding.iter().any(|&byte| byte != 0))
            {
                return Err(corrupt());
            }
        }
        if expected_offset != bytes.len() {
            return Err(corrupt());
        }
        let mut layout = Self::from_sections(sections)?;
        layout.validate_section_shapes()?;
        let row_lengths = layout.validate_offsets_and_rows(bytes)?;
        layout.validate_trie(bytes)?;
        Ok((layout, row_lengths))
    }

    /// Derives every count from the section lengths.
    fn from_sections(sections: [Section; SECTION_COUNT]) -> Result<Self, YivacyError> {
        let items = |index: usize, width: usize| -> Result<usize, YivacyError> {
            let length = sections[index].length;
            if length % width != 0 {
                return Err(corrupt());
            }
            Ok(length / width)
        };
        let candidate_count = items(section::ROW_WEIGHTS, 4)?;
        let key_count = items(section::KEY_IDS_BY_CODE, 4)?;
        let spelling_node_count = items(section::SPELLING_NODES, NODE_SIZE)?;
        let reading_count = items(section::KEY_SYLLABLE_OFFSETS, 4)?
            .checked_sub(1)
            .ok_or_else(corrupt)?;
        let syllable_count = items(section::SYLLABLE_OFFSETS, 4)?
            .checked_sub(1)
            .ok_or_else(corrupt)?;
        if reading_count > key_count
            || key_count > U24_MAX
            || reading_count > U24_MAX
            || spelling_node_count == 0
            || spelling_node_count > U24_MAX
        {
            return Err(corrupt());
        }
        Ok(Self {
            candidate_count,
            key_count,
            reading_count,
            syllable_count,
            spelling_node_count,
            total_weight: 0,
            minimum_positive_weight: 0,
            zero_weight_count: 0,
            sections,
        })
    }
}

impl ImageLayout {
    pub(crate) fn section_bytes<'a>(&self, bytes: &'a [u8], index: usize) -> &'a [u8] {
        let section = self.sections[index];
        &bytes[section.offset..section.offset + section.length]
    }

    /// Number of `width`-byte items in a validated section.
    pub(crate) fn item_count(&self, index: usize, width: usize) -> usize {
        self.sections[index].length / width
    }

    fn field<const N: usize>(&self, bytes: &[u8], section_index: usize, index: usize) -> [u8; N] {
        let offset = self.sections[section_index].offset + index * N;
        bytes[offset..offset + N]
            .try_into()
            .expect("validated section")
    }

    pub(crate) fn u32_at(&self, bytes: &[u8], section_index: usize, index: usize) -> u32 {
        u32::from_le_bytes(self.field(bytes, section_index, index))
    }

    pub(crate) fn i32_at(&self, bytes: &[u8], section_index: usize, index: usize) -> i32 {
        i32::from_le_bytes(self.field(bytes, section_index, index))
    }

    pub(crate) fn u16_at(&self, bytes: &[u8], section_index: usize, index: usize) -> u16 {
        u16::from_le_bytes(self.field(bytes, section_index, index))
    }

    pub(crate) fn u24_at(&self, bytes: &[u8], section_index: usize, index: usize) -> u32 {
        le_u24(bytes, self.sections[section_index].offset + index * 3)
    }

    /// Item range of group `index` in a validated offset table.
    pub(crate) fn table_range(&self, bytes: &[u8], table: Table, index: usize) -> Range<usize> {
        self.u32_at(bytes, table.offsets, index) as usize
            ..self.u32_at(bytes, table.offsets, index + 1) as usize
    }

    /// Bytes of group `index` in a validated table over a byte pool.
    pub(crate) fn table_bytes<'a>(&self, bytes: &'a [u8], table: Table, index: usize) -> &'a [u8] {
        &self.section_bytes(bytes, table.items)[self.table_range(bytes, table, index)]
    }

    /// Text of group `index` in a validated table over a validated text pool.
    pub(crate) fn table_str<'a>(&self, bytes: &'a [u8], table: Table, index: usize) -> &'a str {
        std::str::from_utf8(self.table_bytes(bytes, table, index)).expect("validated table text")
    }

    pub(crate) fn key_max_weight(&self, bytes: &[u8], key_id: usize) -> i32 {
        let row = self.table_range(bytes, table::KEY_ROWS, key_id).start;
        self.i32_at(bytes, section::ROW_WEIGHTS, row)
    }

    pub(crate) fn key_id_by_code(&self, bytes: &[u8], position: usize) -> u32 {
        self.u32_at(bytes, section::KEY_IDS_BY_CODE, position)
    }

    pub(crate) fn node(&self, bytes: &[u8], node: usize) -> TrieNodeView {
        let at = self.sections[section::SPELLING_NODES].offset + node * NODE_SIZE;
        TrieNodeView {
            child_start: le_u24(bytes, at + NODE_CHILD_START_OFFSET) as usize,
            child_count: usize::from(u16::from_le_bytes([
                bytes[at + NODE_CHILD_COUNT_OFFSET],
                bytes[at + NODE_CHILD_COUNT_OFFSET + 1],
            ])),
            label_start: le_u24(bytes, at + NODE_LABEL_OFFSET) as usize,
            label_len: usize::from(bytes[at + NODE_LABEL_LENGTH_OFFSET]),
            terminal_id: le_u24(bytes, at + NODE_TERMINAL_OFFSET),
            max_weight: i32::from_le_bytes(
                bytes[at + NODE_MAX_WEIGHT_OFFSET..at + NODE_SIZE]
                    .try_into()
                    .expect("validated trie node"),
            ),
            logical_id: self.u24_at(bytes, section::SPELLING_LOGICAL_IDS, node),
        }
    }
}
