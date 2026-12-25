//! Compiled dictionary image: 17-section binary layout, O(1) header parsing,
//! full structural validation, and compiler.
//!
//! An image is the 20-byte header (`YVDI` magic, `total_weight: u64`,
//! `minimum_positive_weight: i32`, `zero_weight_count: u32`), a fixed-order
//! directory of 17 section lengths (`u32` each), zero padding up to an 8-byte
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
pub(crate) const SECTION_COUNT: usize = 17;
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
    pub const KEY_UNIFORM_UNIT_LEN: usize = 15;
    pub const PREFIX_INDEX_NODES: usize = 16;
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
    use super::{Table, section};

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
    pub const ANNOTATIONS: Table = Table {
        offsets: section::ANNOTATION_OFFSETS,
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
            if bytes
                .get(end..expected_offset)
                .is_none_or(|padding| padding.iter().any(|&b| b != 0))
            {
                return Err(corrupt(DictImageError::NonZeroPadding));
            }
        }
        if expected_offset != bytes.len() {
            return Err(corrupt(DictImageError::Truncated));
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

    /// Runs exhaustive structural and UTF-8 validation across every section.
    pub(crate) fn validate_full(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        self.validate_tables(bytes)?;
        self.validate_keys_rows_and_annotations(bytes)?;
        self.validate_trie(bytes)?;
        self.validate_prefix_index(bytes)?;
        Ok(())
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
        check_len(section::KEY_UNIFORM_UNIT_LEN, key_count.div_ceil(8), 1)?;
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

    /// Validates the small `SYLLABLES` table upfront so `syllable_str` can use
    /// unchecked UTF-8 conversion without re-validating on hot paths.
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

    fn validate_tables(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        let tables = [
            table::KEY_ROWS,
            table::KEY_SYLLABLES,
            table::KEY_CODES,
            table::ROW_TEXTS,
        ];
        for table in tables {
            self.validate_one_table(bytes, table)?;
        }
        if self.annotation_count > 0 {
            self.validate_one_table(bytes, table::ANNOTATIONS)?;
        }
        Ok(())
    }

    fn validate_one_table(&self, bytes: &[u8], table: Table) -> Result<(), YivacyError> {
        let entries = self.item_count(table.offsets, 4);
        let limit = self.item_count(table.items, table.item_width);
        if entries == 0 || self.u32_at(bytes, table.offsets, 0) != 0 {
            return Err(corrupt(DictImageError::InvalidOffsets {
                section: table.offsets as u8,
            }));
        }
        let pool_text = if table.is_text {
            Some(
                std::str::from_utf8(self.section_bytes(bytes, table.items)).map_err(|_| {
                    corrupt(DictImageError::InvalidUtf8 {
                        section: table.items as u8,
                    })
                })?,
            )
        } else {
            None
        };
        let mut previous = 0usize;
        for item in 1..entries {
            let current = self.u32_at(bytes, table.offsets, item) as usize;
            if current < previous || current > limit {
                return Err(corrupt(DictImageError::InvalidOffsets {
                    section: table.offsets as u8,
                }));
            }
            if let Some(pool) = pool_text
                && !pool.is_char_boundary(current)
            {
                return Err(corrupt(DictImageError::InvalidUtf8 {
                    section: table.items as u8,
                }));
            }
            previous = current;
        }
        if previous != limit {
            return Err(corrupt(DictImageError::InvalidOffsets {
                section: table.offsets as u8,
            }));
        }
        Ok(())
    }

    fn validate_keys_rows_and_annotations(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        let uniform_bytes = self.section_bytes(bytes, section::KEY_UNIFORM_UNIT_LEN);
        let mut weights = WeightStats::new();
        let mut prev_key: Option<(&str, Range<usize>)> = None;
        for key in 0..self.key_count {
            let rows = self.table_range(bytes, table::KEY_ROWS, key);
            let code = self.table_str(bytes, table::KEY_CODES, key);
            if rows.is_empty() || code.is_empty() || code.chars().count() > u16::MAX as usize {
                return Err(corrupt(DictImageError::InvalidRows));
            }
            let syl_range = self.table_range(bytes, table::KEY_SYLLABLES, key);
            if !syl_range.is_empty() {
                let mut rest = code.as_bytes();
                for pos in syl_range.clone() {
                    let syl_id = usize::from(self.u16_at(bytes, section::KEY_SYLLABLE_IDS, pos));
                    if syl_id >= self.syllable_count {
                        return Err(corrupt(DictImageError::InvalidRows));
                    }
                    let syl = self.table_bytes(bytes, table::SYLLABLES, syl_id);
                    let Some(tail) = rest.strip_prefix(syl) else {
                        return Err(corrupt(DictImageError::InvalidRows));
                    };
                    rest = tail;
                }
                if !rest.is_empty() {
                    return Err(corrupt(DictImageError::InvalidRows));
                }
            }
            if let Some((prev_code, prev_syl)) = prev_key {
                let order = prev_code.cmp(code).then_with(|| {
                    let left = prev_syl
                        .clone()
                        .map(|pos| self.u16_at(bytes, section::KEY_SYLLABLE_IDS, pos));
                    let right = syl_range
                        .clone()
                        .map(|pos| self.u16_at(bytes, section::KEY_SYLLABLE_IDS, pos));
                    left.cmp(right)
                });
                if order != std::cmp::Ordering::Less {
                    return Err(corrupt(DictImageError::InvalidRows));
                }
            }
            prev_key = Some((code, syl_range));

            let first_len =
                yivacy_types::text_unit_len(self.table_str(bytes, table::ROW_TEXTS, rows.start));
            let mut expected_uniform = true;
            let mut prev_row: Option<(i32, &[u8])> = None;
            for row in rows {
                let weight = self.i32_at(bytes, section::ROW_WEIGHTS, row);
                if weight < 0 {
                    return Err(corrupt(DictImageError::InvalidWeights));
                }
                let text = self.table_str(bytes, table::ROW_TEXTS, row);
                let text_len = text.chars().count();
                if !(1..=yivacy_types::MAX_ENTRY_CHARS).contains(&text_len) {
                    return Err(corrupt(DictImageError::InvalidRows));
                }
                weights.add(weight);
                expected_uniform &= yivacy_types::text_unit_len(text) == first_len;
                if let Some(prev) = prev_row
                    && row_order(prev, (weight, text.as_bytes())) != std::cmp::Ordering::Less
                {
                    return Err(corrupt(DictImageError::InvalidRows));
                }
                prev_row = Some((weight, text.as_bytes()));
            }
            if self.key_has_uniform_unit_len(bytes, key) != expected_uniform {
                return Err(corrupt(DictImageError::InvalidRows));
            }
        }
        let unused_bits = self.key_count % 8;
        if unused_bits != 0 {
            let last = *uniform_bytes
                .last()
                .ok_or_else(|| corrupt(DictImageError::InvalidRows))?;
            if (last >> unused_bits) != 0 {
                return Err(corrupt(DictImageError::NonZeroPadding));
            }
        }

        if weights.total() != self.total_weight
            || weights.minimum_positive() != self.minimum_positive_weight
            || weights.zero_count() != self.zero_weight_count
        {
            return Err(corrupt(DictImageError::InvalidWeights));
        }

        let mut prev_row_id: Option<u32> = None;
        for ann_idx in 0..self.annotation_count {
            let row_id = self.u32_at(bytes, section::ANNOTATION_ROW_IDS, ann_idx);
            if row_id as usize >= self.candidate_count
                || prev_row_id.is_some_and(|prev| row_id <= prev)
            {
                return Err(corrupt(DictImageError::InvalidAnnotations));
            }
            prev_row_id = Some(row_id);
            let annotation = self.table_str(bytes, table::ANNOTATIONS, ann_idx);
            if annotation.is_empty()
                || annotation
                    .chars()
                    .nth(yivacy_types::MAX_ENTRY_CHARS)
                    .is_some()
            {
                return Err(corrupt(DictImageError::InvalidAnnotations));
            }
        }
        Ok(())
    }

    fn validate_trie(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        let invalid = || corrupt(DictImageError::InvalidTrie);
        for pos in 0..self.label_count {
            if usize::from(self.u16_at(bytes, section::SPELLING_LABELS, pos)) >= self.syllable_count
            {
                return Err(invalid());
            }
        }

        let mut next_child = 1;
        for node_index in 0..self.spelling_node_count {
            let node = self.node_unchecked(bytes, node_index);
            let child_end = node
                .child_start
                .checked_add(node.child_count)
                .ok_or_else(invalid)?;
            if node_index >= next_child
                || node.child_start != next_child
                || child_end > self.spelling_node_count
            {
                return Err(invalid());
            }
            next_child = child_end;
            if node
                .label_start
                .checked_add(node.label_len)
                .is_none_or(|end| end > self.label_count)
            {
                return Err(invalid());
            }
            if node_index > 0 && node.label_len == 0 {
                return Err(invalid());
            }
            if node.terminal_id != EMPTY_ID {
                let key = node.terminal_id as usize;
                if key >= self.key_count
                    || self
                        .table_range(bytes, table::KEY_SYLLABLES, key)
                        .is_empty()
                {
                    return Err(invalid());
                }
            }
            let mut prev_child_symbol: Option<u16> = None;
            for child_idx in node.child_start..child_end {
                let child = self.node_unchecked(bytes, child_idx);
                if child.label_len == 0 || child.label_start >= self.label_count {
                    return Err(invalid());
                }
                let first_symbol = self.u16_at(bytes, section::SPELLING_LABELS, child.label_start);
                if prev_child_symbol.is_some_and(|prev| prev >= first_symbol) {
                    return Err(invalid());
                }
                prev_child_symbol = Some(first_symbol);
            }
        }
        if next_child != self.spelling_node_count {
            return Err(invalid());
        }
        Ok(())
    }

    fn validate_prefix_index(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        let invalid = || corrupt(DictImageError::InvalidPrefixIndex);
        if self.prefix_node_count == 0 {
            return Ok(());
        }
        let mut expected_row = 0usize;
        let mut expected_key_min = 0usize;
        for index in 0..self.prefix_node_count {
            let node = self.prefix_node_unchecked(bytes, index);
            if node.key_start > node.key_end || node.key_end as usize > self.key_count {
                return Err(invalid());
            }
            if node.is_branch {
                let left = node.payload_a as usize;
                let right = node.payload_b as usize;
                if left >= index || right >= index {
                    return Err(invalid());
                }
                let left_node = self.prefix_node_unchecked(bytes, left);
                let right_node = self.prefix_node_unchecked(bytes, right);
                if left_node.key_start != node.key_start
                    || right_node.key_end != node.key_end
                    || left_node.key_end < right_node.key_start
                    || left_node.key_end > right_node.key_start + 1
                    || left_node.summary.merge(right_node.summary) != node.summary
                {
                    return Err(invalid());
                }
            } else {
                let first_row = node.payload_a as usize;
                let last_row_end = node.payload_b as usize;
                if first_row != expected_row
                    || last_row_end <= first_row
                    || last_row_end > self.candidate_count
                    || last_row_end - first_row > PREFIX_BLOCK_ROWS
                    || (node.key_start as usize) < expected_key_min
                    || node.key_start == node.key_end
                {
                    return Err(invalid());
                }
                let mut summary = PrefixIndexSummary::default();
                for key_id in node.key_start as usize..node.key_end as usize {
                    let key_rows = self.table_range(bytes, table::KEY_ROWS, key_id);
                    let start = if key_id == node.key_start as usize {
                        first_row
                    } else {
                        key_rows.start
                    };
                    let end = if key_id + 1 == node.key_end as usize {
                        last_row_end
                    } else {
                        key_rows.end
                    };
                    if start < key_rows.start || end > key_rows.end || start >= end {
                        return Err(invalid());
                    }
                    let code_len = self
                        .table_str(bytes, table::KEY_CODES, key_id)
                        .chars()
                        .count();
                    for row_id in start..end {
                        let text = self.table_str(bytes, table::ROW_TEXTS, row_id);
                        summary.include_row(
                            yivacy_types::is_single_candidate_char(text),
                            yivacy_types::text_unit_len(text),
                            code_len,
                            self.i32_at(bytes, section::ROW_WEIGHTS, row_id),
                        );
                    }
                }
                if summary != node.summary {
                    return Err(invalid());
                }
                expected_row = last_row_end;
                let last_key_rows =
                    self.table_range(bytes, table::KEY_ROWS, node.key_end as usize - 1);
                expected_key_min = if last_row_end < last_key_rows.end {
                    node.key_end as usize - 1
                } else {
                    node.key_end as usize
                };
            }
        }
        if expected_row != self.candidate_count {
            return Err(invalid());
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
        // SAFETY: `parse_header` (`validate_syllable_table`) verifies every
        // `SYLLABLE_OFFSETS` entry is monotonic within `SYLLABLE_POOL` and every
        // byte in `SYLLABLE_POOL` is ASCII lowercase (`<= 0x7f`), so every slice
        // is guaranteed valid UTF-8.
        unsafe { std::str::from_utf8_unchecked(slice) }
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

    pub(crate) fn key_has_uniform_unit_len(&self, bytes: &[u8], key_id: usize) -> bool {
        let bitset = self.section_bytes(bytes, section::KEY_UNIFORM_UNIT_LEN);
        bitset
            .get(key_id >> 3)
            .is_some_and(|&byte| (byte & (1u8 << (key_id & 7))) != 0)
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
