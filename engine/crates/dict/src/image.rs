//! Compiled dictionary image: 16-section binary layout, O(1) header parsing,
//! and compiler.
//!
//! An image is the 20-byte header (`YVDI` magic, `total_weight: u64`,
//! `minimum_positive_weight: i32`, `zero_weight_count: u32`), a fixed-order
//! directory of 16 section lengths (`u32` each), zero padding up to an 8-byte
//! boundary, and the 8-byte aligned section payloads. Keys are sorted globally
//! by `(code, syllables)`, so lexical position and `key_id` coincide, and empty
//! `KEY_SYLLABLES` ranges distinguish literal shortcuts from multi-syllable
//! pinyin readings.

mod compile;

pub(crate) use compile::compile_image;
pub use compile::{DictionaryBuilder, DictionaryInsertOutcome};

use crate::prefix_index::{
    PREFIX_BLOCK_ROWS, PREFIX_NODE_SIZE, PrefixIndexSummary, PrefixNodeRecord,
};
use std::ops::Range;
use yivacy_types::{DictImageError, ErrorCode, ErrorDetail, YivacyError};

pub(crate) const MAGIC: &[u8; 4] = b"YVDI";
pub(crate) const HEADER_TOTAL_WEIGHT_OFFSET: usize = 4;
pub(crate) const HEADER_MIN_POS_WEIGHT_OFFSET: usize = 12;
pub(crate) const HEADER_ZERO_COUNT_OFFSET: usize = 16;
pub(crate) const HEADER_SIZE: usize = 20;
pub(crate) const SECTION_ENTRY_SIZE: usize = 4;
pub(crate) const SECTION_COUNT: usize = 16;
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
    pub const ANNOTATION_ROW_IDS: usize = 12;
    pub const ANNOTATION_OFFSETS: usize = 13;
    pub const ANNOTATION_POOL: usize = 14;
    pub const PREFIX_INDEX_NODES: usize = 15;
}

/// A `u32` offset table and the section whose items it partitions.
#[derive(Clone, Copy)]
pub(crate) struct Table {
    pub offsets: usize,
    pub items: usize,
    pub item_width: usize,
}

/// The six offset tables of an image.
pub(crate) mod table {
    use super::{Table, section};

    pub const KEY_ROWS: Table = Table {
        offsets: section::KEY_ROW_OFFSETS,
        items: section::ROW_WEIGHTS,
        item_width: 4,
    };
    pub const KEY_SYLLABLES: Table = Table {
        offsets: section::KEY_SYLLABLE_OFFSETS,
        items: section::KEY_SYLLABLE_IDS,
        item_width: 2,
    };
    pub const SYLLABLES: Table = Table {
        offsets: section::SYLLABLE_OFFSETS,
        items: section::SYLLABLE_POOL,
        item_width: 1,
    };
    pub const KEY_CODES: Table = Table {
        offsets: section::KEY_CODE_OFFSETS,
        items: section::CODE_POOL,
        item_width: 1,
    };
    pub const ROW_TEXTS: Table = Table {
        offsets: section::ROW_TEXT_OFFSETS,
        items: section::TEXT_POOL,
        item_width: 1,
    };
    pub const ANNOTATIONS: Table = Table {
        offsets: section::ANNOTATION_OFFSETS,
        items: section::ANNOTATION_POOL,
        item_width: 1,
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
pub(crate) struct ImageLayout {
    pub candidate_count: usize,
    pub key_count: usize,
    pub syllable_count: usize,
    pub spelling_node_count: usize,
    pub annotation_count: usize,
    pub prefix_node_count: usize,
    pub label_count: usize,
    pub total_weight: u64,
    pub minimum_positive_weight: i32,
    pub zero_weight_count: usize,
    pub sections: [Section; SECTION_COUNT],
}

impl ImageLayout {
    /// Parses the fixed header, section directory, boundary sentinels, and the
    /// `SYLLABLES` pool without paging in bulk candidate or key sections.
    pub(crate) fn parse_header(bytes: &[u8]) -> Result<Self, YivacyError> {
        if bytes.len() < DATA_START {
            return Err(corrupt(DictImageError::Truncated));
        }
        if bytes.get(..MAGIC.len()) != Some(MAGIC.as_slice()) {
            return Err(corrupt(DictImageError::BadMagic));
        }
        let total_weight = u64::from_le_bytes(read_bytes(bytes, HEADER_TOTAL_WEIGHT_OFFSET)?);
        let minimum_positive_weight =
            i32::from_le_bytes(read_bytes(bytes, HEADER_MIN_POS_WEIGHT_OFFSET)?);
        let zero_weight_count =
            u32::from_le_bytes(read_bytes(bytes, HEADER_ZERO_COUNT_OFFSET)?) as usize;
        if minimum_positive_weight < 0 || (total_weight == 0) != (minimum_positive_weight == 0) {
            return Err(corrupt(DictImageError::InvalidWeights));
        }

        let directory_end = HEADER_SIZE + SECTION_COUNT * SECTION_ENTRY_SIZE;
        if bytes[directory_end..DATA_START].iter().any(|&b| b != 0) {
            return Err(corrupt(DictImageError::NonZeroPadding));
        }

        let mut sections = [Section::default(); SECTION_COUNT];
        let mut expected_offset = DATA_START;
        for (index, section) in sections.iter_mut().enumerate() {
            let section_id = index as u8;
            let length =
                u32::from_le_bytes(read_bytes(bytes, HEADER_SIZE + index * SECTION_ENTRY_SIZE)?)
                    as usize;
            let offset = expected_offset;
            let end = offset.checked_add(length).ok_or_else(|| {
                corrupt(DictImageError::SectionOutOfBounds {
                    section: section_id,
                })
            })?;
            if end > bytes.len() {
                return Err(corrupt(DictImageError::SectionOutOfBounds {
                    section: section_id,
                }));
            }
            *section = Section { offset, length };
            expected_offset = if index + 1 == SECTION_COUNT {
                end
            } else {
                align_to_eight(end)
            };
            let Some(padding) = bytes.get(end..expected_offset) else {
                return Err(corrupt(DictImageError::Truncated));
            };
            if padding.iter().any(|&b| b != 0) {
                return Err(corrupt(DictImageError::NonZeroPadding));
            }
        }
        if expected_offset != bytes.len() {
            return Err(corrupt(DictImageError::TrailingBytes));
        }

        let layout = Self::from_sections(
            sections,
            total_weight,
            minimum_positive_weight,
            zero_weight_count,
        )?;
        layout.validate_header_sentinels(bytes)?;
        layout.validate_syllable_table(bytes)?;
        layout.validate_root_nodes(bytes)?;
        Ok(layout)
    }

    fn from_sections(
        sections: [Section; SECTION_COUNT],
        total_weight: u64,
        minimum_positive_weight: i32,
        zero_weight_count: usize,
    ) -> Result<Self, YivacyError> {
        let items = |index: usize, width: usize| -> Result<usize, YivacyError> {
            let length = sections[index].length;
            if !length.is_multiple_of(width) {
                return Err(corrupt(DictImageError::InvalidSectionLength {
                    section: index as u8,
                }));
            }
            Ok(length / width)
        };
        let candidate_count = items(section::ROW_WEIGHTS, 4)?;
        let key_count = items(section::KEY_ROW_OFFSETS, 4)?
            .checked_sub(1)
            .ok_or_else(|| {
                corrupt(DictImageError::InvalidSectionLength {
                    section: section::KEY_ROW_OFFSETS as u8,
                })
            })?;
        let syllable_count = items(section::SYLLABLE_OFFSETS, 4)?
            .checked_sub(1)
            .ok_or_else(|| {
                corrupt(DictImageError::InvalidSectionLength {
                    section: section::SYLLABLE_OFFSETS as u8,
                })
            })?;
        let spelling_node_count = items(section::SPELLING_NODES, NODE_SIZE)?;
        let annotation_count = items(section::ANNOTATION_ROW_IDS, 4)?;
        let prefix_node_count = items(section::PREFIX_INDEX_NODES, PREFIX_NODE_SIZE)?;
        let label_count = items(section::SPELLING_LABELS, 2)?;

        let expected_prefix_nodes = if candidate_count == 0 {
            0
        } else {
            candidate_count
                .div_ceil(PREFIX_BLOCK_ROWS)
                .checked_mul(2)
                .and_then(|n| n.checked_sub(1))
                .ok_or_else(|| corrupt(DictImageError::InvalidCounts))?
        };
        if candidate_count > u32::MAX as usize
            || (candidate_count == 0) != (key_count == 0)
            || key_count > U24_MAX
            || syllable_count > usize::from(u16::MAX) + 1
            || spelling_node_count == 0
            || spelling_node_count > U24_MAX
            || zero_weight_count > candidate_count
            || annotation_count > candidate_count
            || prefix_node_count != expected_prefix_nodes
        {
            return Err(corrupt(DictImageError::InvalidCounts));
        }

        let check_len = |index: usize, count: usize, width: usize| -> Result<(), YivacyError> {
            let err = || {
                corrupt(DictImageError::InvalidSectionLength {
                    section: index as u8,
                })
            };
            let expected = count.checked_mul(width).ok_or_else(err)?;
            (sections[index].length == expected)
                .then_some(())
                .ok_or_else(err)
        };
        check_len(section::KEY_SYLLABLE_OFFSETS, key_count + 1, 4)?;
        check_len(section::KEY_CODE_OFFSETS, key_count + 1, 4)?;
        check_len(section::ROW_TEXT_OFFSETS, candidate_count + 1, 4)?;
        if annotation_count == 0 {
            check_len(section::ANNOTATION_OFFSETS, 0, 4)?;
            check_len(section::ANNOTATION_POOL, 0, 1)?;
        } else {
            check_len(section::ANNOTATION_OFFSETS, annotation_count + 1, 4)?;
        }
        if !sections[section::KEY_SYLLABLE_IDS].length.is_multiple_of(2) {
            return Err(corrupt(DictImageError::InvalidSectionLength {
                section: section::KEY_SYLLABLE_IDS as u8,
            }));
        }

        Ok(Self {
            candidate_count,
            key_count,
            syllable_count,
            spelling_node_count,
            annotation_count,
            prefix_node_count,
            label_count,
            total_weight,
            minimum_positive_weight,
            zero_weight_count,
            sections,
        })
    }

    fn validate_header_sentinels(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        for table in [
            table::KEY_ROWS,
            table::KEY_SYLLABLES,
            table::KEY_CODES,
            table::ROW_TEXTS,
        ] {
            self.validate_table_sentinels(bytes, table)?;
        }
        if self.annotation_count > 0 {
            self.validate_table_sentinels(bytes, table::ANNOTATIONS)?;
        }
        Ok(())
    }

    fn validate_table_sentinels(&self, bytes: &[u8], table: Table) -> Result<(), YivacyError> {
        let entries = self.item_count(table.offsets, 4);
        let limit = self.item_count(table.items, table.item_width);
        if entries == 0
            || self.u32_at(bytes, table.offsets, 0) != 0
            || self.u32_at(bytes, table.offsets, entries - 1) as usize != limit
        {
            return Err(corrupt(DictImageError::InvalidSentinel {
                section: table.offsets as u8,
            }));
        }
        Ok(())
    }

    /// Validates the small `SYLLABLES` table upfront.
    fn validate_syllable_table(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        let entries = self.item_count(section::SYLLABLE_OFFSETS, 4);
        let pool = self.section_bytes(bytes, section::SYLLABLE_POOL);
        if entries == 0
            || self.u32_at(bytes, section::SYLLABLE_OFFSETS, 0) != 0
            || !pool.iter().all(u8::is_ascii_lowercase)
        {
            return Err(corrupt(DictImageError::InvalidSyllableTable));
        }
        let mut previous = 0usize;
        for item in 1..entries {
            let current = self.u32_at(bytes, section::SYLLABLE_OFFSETS, item) as usize;
            if current <= previous || current > pool.len() {
                return Err(corrupt(DictImageError::InvalidSyllableTable));
            }
            previous = current;
        }
        if previous != pool.len() {
            return Err(corrupt(DictImageError::InvalidSyllableTable));
        }
        Ok(())
    }

    fn validate_root_nodes(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        let root = self.node_unchecked(bytes, 0);
        let child_end = root
            .child_start
            .checked_add(root.child_count)
            .ok_or_else(|| corrupt(DictImageError::InvalidTrie))?;
        if root.child_start != 1
            || child_end > self.spelling_node_count
            || (self.spelling_node_count > 1 && root.child_count == 0)
            || root
                .label_start
                .checked_add(root.label_len)
                .is_none_or(|end| end > self.label_count)
            || (root.terminal_id != EMPTY_ID && (root.terminal_id as usize) >= self.key_count)
        {
            return Err(corrupt(DictImageError::InvalidTrie));
        }
        if let Some(root_idx) = self.prefix_node_count.checked_sub(1) {
            let prefix_root = self.prefix_node_unchecked(bytes, root_idx);
            if prefix_root.key_start != 0 || prefix_root.key_end as usize != self.key_count {
                return Err(corrupt(DictImageError::InvalidPrefixIndex));
            }
            if prefix_root.is_branch {
                if prefix_root.payload_a as usize >= root_idx
                    || prefix_root.payload_b as usize >= root_idx
                {
                    return Err(corrupt(DictImageError::InvalidPrefixIndex));
                }
            } else if prefix_root.payload_a != 0
                || prefix_root.payload_b as usize != self.candidate_count
            {
                return Err(corrupt(DictImageError::InvalidPrefixIndex));
            }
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
        let entry_count = self.item_count(table.offsets, 4);
        if index >= entry_count.saturating_sub(1) {
            return 0..0;
        }
        let start = self.u32_at(bytes, table.offsets, index) as usize;
        let end = self.u32_at(bytes, table.offsets, index + 1) as usize;
        let limit = self.item_count(table.items, table.item_width);
        if start <= end && end <= limit {
            start..end
        } else {
            0..0
        }
    }

    pub(crate) fn table_bytes<'a>(&self, bytes: &'a [u8], table: Table, index: usize) -> &'a [u8] {
        &self.section_bytes(bytes, table.items)[self.table_range(bytes, table, index)]
    }

    pub(crate) fn table_str<'a>(&self, bytes: &'a [u8], table: Table, index: usize) -> &'a str {
        std::str::from_utf8(self.table_bytes(bytes, table, index)).unwrap_or("")
    }

    /// Returns a validated canonical ASCII syllable slice.
    pub(crate) fn syllable_str<'a>(&self, bytes: &'a [u8], index: usize) -> &'a str {
        if index >= self.syllable_count {
            return "";
        }
        let slice = self.table_bytes(bytes, table::SYLLABLES, index);
        std::str::from_utf8(slice).unwrap_or("")
    }

    pub(crate) fn row_annotation<'a>(&self, bytes: &'a [u8], row_id: usize) -> &'a str {
        if self.annotation_count == 0 || row_id >= self.candidate_count {
            return "";
        }
        let target = row_id as u32;
        let found = partition_point(self.annotation_count, |idx| {
            self.u32_at(bytes, section::ANNOTATION_ROW_IDS, idx) < target
        });
        if found < self.annotation_count
            && self.u32_at(bytes, section::ANNOTATION_ROW_IDS, found) == target
        {
            self.table_str(bytes, table::ANNOTATIONS, found)
        } else {
            ""
        }
    }

    pub(crate) fn key_max_weight(&self, bytes: &[u8], key_id: usize) -> i32 {
        let rows = self.table_range(bytes, table::KEY_ROWS, key_id);
        if rows.is_empty() {
            return 0;
        }
        self.i32_at(bytes, section::ROW_WEIGHTS, rows.start)
    }

    pub(crate) fn node(&self, bytes: &[u8], node: usize) -> TrieNodeView {
        if node >= self.spelling_node_count {
            return TrieNodeView {
                child_start: 0,
                child_count: 0,
                label_start: 0,
                label_len: 0,
                terminal_id: EMPTY_ID,
                max_weight: 0,
            };
        }
        self.node_unchecked(bytes, node)
    }

    fn node_unchecked(&self, bytes: &[u8], node: usize) -> TrieNodeView {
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

    pub(crate) fn prefix_node(&self, bytes: &[u8], index: usize) -> PrefixNodeRecord {
        if index >= self.prefix_node_count {
            return PrefixNodeRecord {
                key_start: 0,
                key_end: 0,
                payload_a: 0,
                payload_b: 0,
                summary: PrefixIndexSummary::default(),
                is_branch: false,
            };
        }
        self.prefix_node_unchecked(bytes, index)
    }

    fn prefix_node_unchecked(&self, bytes: &[u8], index: usize) -> PrefixNodeRecord {
        let at = self.sections[section::PREFIX_INDEX_NODES].offset + index * PREFIX_NODE_SIZE;
        PrefixNodeRecord::decode(&bytes[at..at + PREFIX_NODE_SIZE])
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

pub(crate) fn corrupt(detail: DictImageError) -> YivacyError {
    YivacyError::with_detail(ErrorCode::CorruptPack, ErrorDetail::DictImage(detail))
}

fn read_bytes<const N: usize>(bytes: &[u8], offset: usize) -> Result<[u8; N], YivacyError> {
    let end = offset
        .checked_add(N)
        .ok_or_else(|| corrupt(DictImageError::Truncated))?;
    bytes
        .get(offset..end)
        .ok_or_else(|| corrupt(DictImageError::Truncated))?
        .try_into()
        .map_err(|_| corrupt(DictImageError::Truncated))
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
