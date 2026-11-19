//! Compiled dictionary image: 14-section binary layout, structural validation, and compiler.
//!
//! An image is the 4-byte magic (`YVDI`), a fixed-order directory of 14 section
//! lengths (`u32` each), zero padding up to an 8-byte boundary, and the 8-byte
//! aligned section payloads. Keys are sorted globally by `(code, syllables)`,
//! so lexical position and `key_id` coincide, and empty `KEY_SYLLABLES` ranges
//! distinguish literal shortcuts from multi-syllable pinyin readings.

mod compile;

pub(crate) use compile::compile_image;

use std::ops::Range;
use yivacy_types::{ErrorCode, YivacyError};

pub(crate) const MAGIC: &[u8; 4] = b"YVDI";
pub(crate) const HEADER_SIZE: usize = MAGIC.len();
pub(crate) const SECTION_ENTRY_SIZE: usize = 4;
pub(crate) const SECTION_COUNT: usize = 14;
pub(crate) const DATA_START: usize =
    align_to_eight(HEADER_SIZE + SECTION_COUNT * SECTION_ENTRY_SIZE);

pub(crate) const NODE_SIZE: usize = 16;
pub(crate) const NODE_CHILD_START_OFFSET: usize = 0;
pub(crate) const NODE_CHILD_COUNT_OFFSET: usize = 3;
pub(crate) const NODE_LABEL_OFFSET: usize = 5;
pub(crate) const NODE_LABEL_LENGTH_OFFSET: usize = 8;
pub(crate) const NODE_TERMINAL_OFFSET: usize = 9;
pub(crate) const NODE_MAX_WEIGHT_OFFSET: usize = 12;
pub(crate) const U24_MAX: usize = 0x00ff_ffff;
pub(crate) const EMPTY_ID: u32 = 0x00ff_ffff;

/// Section positions inside the directory, in write and read order.
pub(crate) mod section {
    pub const KEY_ROW_OFFSETS: usize = 0;
    pub const KEY_SYLLABLE_OFFSETS: usize = 1;
    pub const KEY_SYLLABLE_IDS: usize = 2;
    pub const SYLLABLE_OFFSETS: usize = 3;
    pub const SYLLABLE_POOL: usize = 4;
    pub const KEY_CODE_OFFSETS: usize = 5;
    pub const CODE_POOL: usize = 6;
    pub const ROW_TEXT_OFFSETS: usize = 7;
    pub const TEXT_POOL: usize = 8;
    pub const ROW_WEIGHTS: usize = 9;
    pub const SPELLING_NODES: usize = 10;
    pub const SPELLING_LABELS: usize = 11;
    pub const ROW_ANNOTATION_OFFSETS: usize = 12;
    pub const ANNOTATION_POOL: usize = 13;
}

/// A `u32` offset table and the section whose items it partitions.
#[derive(Clone, Copy)]
pub(crate) struct Table {
    pub offsets: usize,
    pub items: usize,
    pub item_width: usize,
    pub is_text: bool,
}

/// The six offset tables of an image.
pub(crate) mod table {
    use super::{section, Table};

    pub const KEY_ROWS: Table = Table {
        offsets: section::KEY_ROW_OFFSETS,
        items: section::ROW_WEIGHTS,
        item_width: 4,
        is_text: false,
    };
    pub const KEY_SYLLABLES: Table = Table {
        offsets: section::KEY_SYLLABLE_OFFSETS,
        items: section::KEY_SYLLABLE_IDS,
        item_width: 2,
        is_text: false,
    };
    pub const SYLLABLES: Table = Table {
        offsets: section::SYLLABLE_OFFSETS,
        items: section::SYLLABLE_POOL,
        item_width: 1,
        is_text: true,
    };
    pub const KEY_CODES: Table = Table {
        offsets: section::KEY_CODE_OFFSETS,
        items: section::CODE_POOL,
        item_width: 1,
        is_text: true,
    };
    pub const ROW_TEXTS: Table = Table {
        offsets: section::ROW_TEXT_OFFSETS,
        items: section::TEXT_POOL,
        item_width: 1,
        is_text: true,
    };
    pub const ROW_ANNOTATIONS: Table = Table {
        offsets: section::ROW_ANNOTATION_OFFSETS,
        items: section::ANNOTATION_POOL,
        item_width: 1,
        is_text: true,
    };
}

#[derive(Clone, Copy)]
pub(crate) struct TrieNodeView {
    pub(crate) child_start: usize,
    pub(crate) child_count: usize,
    pub(crate) label_start: usize,
    pub(crate) label_len: usize,
    pub(crate) terminal_id: u32,
    pub(crate) max_weight: i32,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Section {
    pub offset: usize,
    pub length: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct PrefixRowMetric {
    pub(crate) unit_len: u16,
    pub(crate) is_single_char: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ImageLayout {
    pub candidate_count: usize,
    pub key_count: usize,
    pub syllable_count: usize,
    pub spelling_node_count: usize,
    pub total_weight: u64,
    pub minimum_positive_weight: i32,
    pub zero_weight_count: usize,
    pub sections: [Section; SECTION_COUNT],
}

impl ImageLayout {
    /// Parses and structurally validates an image.
    ///
    /// Returns the layout together with per-row scoring metrics, which
    /// structural validation measures once and the prefix index reuses.
    pub(crate) fn parse(bytes: &[u8]) -> Result<(Self, Vec<PrefixRowMetric>), YivacyError> {
        if bytes.len() < DATA_START || bytes.get(..HEADER_SIZE) != Some(MAGIC.as_slice()) {
            return Err(corrupt());
        }
        let directory_end = HEADER_SIZE + SECTION_COUNT * SECTION_ENTRY_SIZE;
        if bytes[directory_end..DATA_START].iter().any(|&b| b != 0) {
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
                .is_none_or(|padding| padding.iter().any(|&b| b != 0))
            {
                return Err(corrupt());
            }
        }
        if expected_offset != bytes.len() {
            return Err(corrupt());
        }

        let mut layout = Self::from_sections(sections)?;
        layout.validate_tables(bytes)?;
        let row_lengths = layout.validate_keys_and_rows(bytes)?;
        layout.validate_trie(bytes)?;
        Ok((layout, row_lengths))
    }

    fn from_sections(sections: [Section; SECTION_COUNT]) -> Result<Self, YivacyError> {
        let items = |index: usize, width: usize| -> Result<usize, YivacyError> {
            let length = sections[index].length;
            if !length.is_multiple_of(width) {
                return Err(corrupt());
            }
            Ok(length / width)
        };
        let candidate_count = items(section::ROW_WEIGHTS, 4)?;
        let key_count = items(section::KEY_ROW_OFFSETS, 4)?
            .checked_sub(1)
            .ok_or_else(corrupt)?;
        let syllable_count = items(section::SYLLABLE_OFFSETS, 4)?
            .checked_sub(1)
            .ok_or_else(corrupt)?;
        let spelling_node_count = items(section::SPELLING_NODES, NODE_SIZE)?;

        if candidate_count > u32::MAX as usize
            || key_count > U24_MAX
            || syllable_count > usize::from(u16::MAX) + 1
            || spelling_node_count == 0
            || spelling_node_count > U24_MAX
        {
            return Err(corrupt());
        }

        let check_len = |index: usize, count: usize, width: usize| -> Result<(), YivacyError> {
            let expected = count.checked_mul(width).ok_or_else(corrupt)?;
            (sections[index].length == expected)
                .then_some(())
                .ok_or_else(corrupt)
        };
        check_len(section::KEY_SYLLABLE_OFFSETS, key_count + 1, 4)?;
        check_len(section::KEY_CODE_OFFSETS, key_count + 1, 4)?;
        check_len(section::ROW_TEXT_OFFSETS, candidate_count + 1, 4)?;
        check_len(section::ROW_ANNOTATION_OFFSETS, candidate_count + 1, 4)?;
        if !sections[section::KEY_SYLLABLE_IDS].length.is_multiple_of(2)
            || !sections[section::SPELLING_LABELS].length.is_multiple_of(2)
        {
            return Err(corrupt());
        }

        Ok(Self {
            candidate_count,
            key_count,
            syllable_count,
            spelling_node_count,
            total_weight: 0,
            minimum_positive_weight: 0,
            zero_weight_count: 0,
            sections,
        })
    }

    fn validate_tables(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        for table in [
            table::KEY_ROWS,
            table::KEY_SYLLABLES,
            table::SYLLABLES,
            table::KEY_CODES,
            table::ROW_TEXTS,
            table::ROW_ANNOTATIONS,
        ] {
            let entries = self.item_count(table.offsets, 4);
            let limit = self.item_count(table.items, table.item_width);
            if entries == 0 || self.u32_at(bytes, table.offsets, 0) != 0 {
                return Err(corrupt());
            }
            let pool_text = if table.is_text {
                Some(
                    std::str::from_utf8(self.section_bytes(bytes, table.items))
                        .map_err(|_| corrupt())?,
                )
            } else {
                None
            };
            let mut previous = 0usize;
            for item in 1..entries {
                let current = self.u32_at(bytes, table.offsets, item) as usize;
                if current < previous || current > limit {
                    return Err(corrupt());
                }
                if let Some(pool) = pool_text {
                    if !pool.is_char_boundary(current) {
                        return Err(corrupt());
                    }
                }
                previous = current;
            }
            if previous != limit {
                return Err(corrupt());
            }
        }
        Ok(())
    }

    fn validate_keys_and_rows(
        &mut self,
        bytes: &[u8],
    ) -> Result<Vec<PrefixRowMetric>, YivacyError> {
        for key in 0..self.key_count {
            if self.table_range(bytes, table::KEY_ROWS, key).is_empty()
                || self.table_bytes(bytes, table::KEY_CODES, key).is_empty()
            {
                return Err(corrupt());
            }
        }

        let key_syllable_count = self.item_count(section::KEY_SYLLABLE_IDS, 2);
        for pos in 0..key_syllable_count {
            if usize::from(self.u16_at(bytes, section::KEY_SYLLABLE_IDS, pos))
                >= self.syllable_count
            {
                return Err(corrupt());
            }
        }

        let mut weights = WeightStats::new();
        let mut row_metrics = Vec::with_capacity(self.candidate_count);
        for row in 0..self.candidate_count {
            let text = self.table_str(bytes, table::ROW_TEXTS, row);
            let text_len = text.chars().count();
            if !(1..=yivacy_types::MAX_ENTRY_CHARS).contains(&text_len) {
                return Err(corrupt());
            }
            if self
                .table_str(bytes, table::ROW_ANNOTATIONS, row)
                .chars()
                .nth(yivacy_types::MAX_ENTRY_CHARS)
                .is_some()
            {
                return Err(corrupt());
            }
            row_metrics.push(PrefixRowMetric {
                unit_len: u16::try_from(yivacy_types::text_unit_len(text))
                    .map_err(|_| corrupt())?,
                is_single_char: yivacy_types::is_single_candidate_char(text),
            });
            let weight = self.i32_at(bytes, section::ROW_WEIGHTS, row);
            if weight < 0 {
                return Err(corrupt());
            }
            weights.add(weight);
        }
        self.total_weight = weights.total();
        self.minimum_positive_weight = weights.minimum_positive();
        self.zero_weight_count = weights.zero_count();
        Ok(row_metrics)
    }

    fn validate_trie(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        let label_count = self.item_count(section::SPELLING_LABELS, 2);
        for pos in 0..label_count {
            if usize::from(self.u16_at(bytes, section::SPELLING_LABELS, pos)) >= self.syllable_count
            {
                return Err(corrupt());
            }
        }

        let mut next_child = 1;
        for node_index in 0..self.spelling_node_count {
            let node = self.node(bytes, node_index);
            let child_end = node
                .child_start
                .checked_add(node.child_count)
                .ok_or_else(corrupt)?;
            if node_index >= next_child
                || node.child_start != next_child
                || child_end > self.spelling_node_count
            {
                return Err(corrupt());
            }
            next_child = child_end;
            if node
                .label_start
                .checked_add(node.label_len)
                .is_none_or(|end| end > label_count)
            {
                return Err(corrupt());
            }
            if node_index > 0 && node.label_len == 0 {
                return Err(corrupt());
            }
            if node.terminal_id != EMPTY_ID {
                let key = node.terminal_id as usize;
                if key >= self.key_count
                    || self
                        .table_range(bytes, table::KEY_SYLLABLES, key)
                        .is_empty()
                {
                    return Err(corrupt());
                }
            }
        }
        if next_child != self.spelling_node_count {
            return Err(corrupt());
        }
        Ok(())
    }

    pub(crate) fn has_readings(&self) -> bool {
        self.sections[section::KEY_SYLLABLE_IDS].length > 0
    }

    pub(crate) fn section_bytes<'a>(&self, bytes: &'a [u8], index: usize) -> &'a [u8] {
        let section = self.sections[index];
        &bytes[section.offset..section.offset + section.length]
    }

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

    pub(crate) fn table_range(&self, bytes: &[u8], table: Table, index: usize) -> Range<usize> {
        self.u32_at(bytes, table.offsets, index) as usize
            ..self.u32_at(bytes, table.offsets, index + 1) as usize
    }

    pub(crate) fn table_bytes<'a>(&self, bytes: &'a [u8], table: Table, index: usize) -> &'a [u8] {
        &self.section_bytes(bytes, table.items)[self.table_range(bytes, table, index)]
    }

    pub(crate) fn table_str<'a>(&self, bytes: &'a [u8], table: Table, index: usize) -> &'a str {
        std::str::from_utf8(self.table_bytes(bytes, table, index)).expect("validated table text")
    }

    pub(crate) fn key_max_weight(&self, bytes: &[u8], key_id: usize) -> i32 {
        let row = self.table_range(bytes, table::KEY_ROWS, key_id).start;
        self.i32_at(bytes, section::ROW_WEIGHTS, row)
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
        }
    }
}

struct WeightStats {
    total: u64,
    minimum_positive: i32,
    zero_count: usize,
}

impl WeightStats {
    fn new() -> Self {
        Self {
            total: 0,
            minimum_positive: i32::MAX,
            zero_count: 0,
        }
    }

    fn add(&mut self, weight: i32) {
        if weight > 0 {
            self.total = self.total.saturating_add(weight as u64);
            self.minimum_positive = self.minimum_positive.min(weight);
        } else {
            self.zero_count += 1;
        }
    }

    fn total(&self) -> u64 {
        self.total
    }

    fn minimum_positive(&self) -> i32 {
        if self.total == 0 {
            0
        } else {
            self.minimum_positive
        }
    }

    fn zero_count(&self) -> usize {
        self.zero_count
    }
}

/// Total order of the rows inside one key: weight descending, then text ascending.
pub(crate) fn row_order(left: (i32, &[u8]), right: (i32, &[u8])) -> std::cmp::Ordering {
    right.0.cmp(&left.0).then_with(|| left.1.cmp(right.1))
}

pub(crate) fn corrupt() -> YivacyError {
    YivacyError::new(ErrorCode::CorruptPack)
}

pub(crate) fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, YivacyError> {
    let end = offset.checked_add(4).ok_or_else(corrupt)?;
    let raw: [u8; 4] = bytes
        .get(offset..end)
        .ok_or_else(corrupt)?
        .try_into()
        .map_err(|_| corrupt())?;
    Ok(u32::from_le_bytes(raw))
}

pub(crate) fn le_u24(bytes: &[u8], offset: usize) -> u32 {
    u32::from(bytes[offset])
        | (u32::from(bytes[offset + 1]) << 8)
        | (u32::from(bytes[offset + 2]) << 16)
}

pub(crate) const fn align_to_eight(value: usize) -> usize {
    value.saturating_add(7) & !7
}

pub(crate) fn partition_point(len: usize, before: impl Fn(usize) -> bool) -> usize {
    let mut low = 0;
    let mut high = len;
    while low < high {
        let middle = low + (high - low) / 2;
        if before(middle) {
            low = middle + 1;
        } else {
            high = middle;
        }
    }
    low
}
