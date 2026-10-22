use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use crc32fast::hash;
use yivacy_types::{ErrorCode, YivacyError};

use crate::{
    flatten_code, is_erased_spelling, is_pinyin_syllable, DictionaryEntry, GroupedDictionaryRows,
};
use yivacy_pinyin::{for_each_abbreviation_prefix, PinyinGraph, SPELLING_ABBREVIATION_PENALTY_Q16};

pub trait DictionaryBacking: Send + Sync {
    fn as_bytes(&self) -> &[u8];
}

pub(crate) struct OwnedBacking(Arc<[u8]>);

impl OwnedBacking {
    pub(crate) fn new(bytes: Vec<u8>) -> Self {
        Self(bytes.into())
    }
}

impl DictionaryBacking for OwnedBacking {
    fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Section {
    pub offset: usize,
    pub length: usize,
    pub count: usize,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ImageLayout {
    pub candidate_count: usize,
    pub code_count: usize,
    pub reading_count: usize,
    pub syllable_count: usize,
    pub literal_code_count: usize,
    pub spelling_node_count: usize,
    pub code_node_count: usize,
    pub total_weight: u64,
    pub minimum_positive_weight: i32,
    pub zero_weight_count: usize,
    pub sections: [Section; SECTION_COUNT],
}

impl ImageLayout {
    pub(crate) fn parse(bytes: &[u8]) -> Result<Self, YivacyError> {
        if bytes.len() < HEADER_SIZE + SECTION_COUNT * SECTION_ENTRY_SIZE
            || bytes.get(..4) != Some(MAGIC.as_slice())
        {
            return Err(corrupt());
        }
        if read_u16(bytes, 4)? != VERSION || usize::from(read_u16(bytes, 6)?) != HEADER_SIZE {
            return Err(YivacyError::new(ErrorCode::UnsupportedPack));
        }
        if usize::from(read_u16(bytes, 8)?) != SECTION_COUNT || read_u16(bytes, 10)? != 0 {
            return Err(corrupt());
        }
        let candidate_count = read_u32(bytes, 12)? as usize;
        let code_count = read_u32(bytes, 16)? as usize;
        let reading_count = read_u32(bytes, 20)? as usize;
        let syllable_count = read_u32(bytes, 24)? as usize;
        let literal_code_count = read_u32(bytes, 28)? as usize;
        let spelling_node_count = read_u32(bytes, 32)? as usize;
        let code_node_count = read_u32(bytes, 36)? as usize;
        let total_weight = read_u64(bytes, 40)?;
        let minimum_positive_weight = read_i32(bytes, 48)?;
        let zero_weight_count = read_u32(bytes, 52)? as usize;
        if read_u32(bytes, 56)? as usize != bytes.len() || bytes.get(60..64) != Some(&[0u8; 4]) {
            return Err(corrupt());
        }
        if code_count > U24_MAX
            || reading_count > U24_MAX
            || spelling_node_count == 0
            || code_node_count == 0
            || spelling_node_count > U24_MAX
            || code_node_count > U24_MAX
        {
            return Err(corrupt());
        }
        let directory_end = HEADER_SIZE + SECTION_COUNT * SECTION_ENTRY_SIZE;
        let payload_start = align_to_eight(directory_end);
        let mut sections = [Section::default(); SECTION_COUNT];
        let mut expected_offset = payload_start;
        for index in 0..SECTION_COUNT {
            let at = HEADER_SIZE + index * SECTION_ENTRY_SIZE;
            if usize::from(read_u16(bytes, at)?) != index + 1 || read_u16(bytes, at + 2)? != 0 {
                return Err(corrupt());
            }
            let offset = read_u32(bytes, at + 4)? as usize;
            let length = read_u32(bytes, at + 8)? as usize;
            let count = read_u32(bytes, at + 12)? as usize;
            let checksum = read_u32(bytes, at + 16)?;
            if offset != expected_offset || offset % 8 != 0 {
                return Err(corrupt());
            }
            let end = offset.checked_add(length).ok_or_else(corrupt)?;
            let data = bytes.get(offset..end).ok_or_else(corrupt)?;
            if hash(data) != checksum {
                return Err(corrupt());
            }
            sections[index] = Section {
                offset,
                length,
                count,
            };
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
        let layout = Self {
            candidate_count,
            code_count,
            reading_count,
            syllable_count,
            literal_code_count,
            spelling_node_count,
            code_node_count,
            total_weight,
            minimum_positive_weight,
            zero_weight_count,
            sections,
        };
        layout.validate_section_shapes()?;
        layout.validate_offsets_and_rows(bytes)?;
        layout.validate_tries(bytes)?;
        Ok(layout)
    }

    fn validate_section_shapes(&self) -> Result<(), YivacyError> {
        self.expect_shape(section::ROW_TEXT_OFFSETS, self.candidate_count + 1, 4)?;
        self.expect_shape(section::ROW_WEIGHTS, self.candidate_count, 4)?;
        self.expect_shape(section::ROW_READING_IDS, self.candidate_count, 4)?;
        self.expect_shape(
            section::AUTHORITY_BITMAP,
            self.candidate_count.div_ceil(8),
            1,
        )?;
        self.expect_shape(section::READING_SYLLABLE_OFFSETS, self.reading_count + 1, 4)?;
        self.expect_shape(section::READING_REPRESENTATIVE_ROWS, self.reading_count, 4)?;
        self.expect_shape(section::SYLLABLE_OFFSETS, self.syllable_count + 1, 4)?;
        self.expect_shape(section::CODE_BUCKET_OFFSETS, self.code_count + 1, 4)?;
        self.expect_shape(
            section::LITERAL_CODE_OFFSETS,
            self.literal_code_count + 1,
            4,
        )?;
        self.expect_shape(section::SPELLING_NODES, self.spelling_node_count, NODE_SIZE)?;
        self.expect_shape(section::SPELLING_LOGICAL_IDS, self.spelling_node_count, 3)?;
        self.expect_shape(section::CODE_NODES, self.code_node_count, NODE_SIZE)?;
        self.expect_shape(section::CODE_LOGICAL_IDS, self.code_node_count, 3)?;
        self.expect_shape(section::SINGLE_SYLLABLE_OFFSETS, 27, 4)?;
        let sections = &self.sections;
        if sections[section::TEXT_POOL].count != sections[section::TEXT_POOL].length
            || sections[section::READING_SYLLABLE_IDS].length % 2 != 0
            || sections[section::READING_SYLLABLE_IDS].count * 2
                != sections[section::READING_SYLLABLE_IDS].length
            || sections[section::SYLLABLE_POOL].count != sections[section::SYLLABLE_POOL].length
            || sections[section::LITERAL_CODE_POOL].count
                != sections[section::LITERAL_CODE_POOL].length
            || sections[section::SPELLING_LABELS].length % 2 != 0
            || sections[section::SPELLING_LABELS].count * 2
                != sections[section::SPELLING_LABELS].length
            || sections[section::CODE_LABELS].count != sections[section::CODE_LABELS].length
            || sections[section::SINGLE_SYLLABLE_CODE_IDS].length % 4 != 0
            || sections[section::SINGLE_SYLLABLE_CODE_IDS].count * 4
                != sections[section::SINGLE_SYLLABLE_CODE_IDS].length
        {
            return Err(corrupt());
        }
        Ok(())
    }

    fn expect_shape(&self, index: usize, count: usize, width: usize) -> Result<(), YivacyError> {
        let section = self.sections[index];
        if section.count != count
            || section.length != count.checked_mul(width).ok_or_else(corrupt)?
        {
            return Err(corrupt());
        }
        Ok(())
    }

    fn validate_offsets_and_rows(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        self.validate_offsets(
            bytes,
            section::ROW_TEXT_OFFSETS,
            self.sections[section::TEXT_POOL].length,
        )?;
        self.validate_offsets(
            bytes,
            section::READING_SYLLABLE_OFFSETS,
            self.sections[section::READING_SYLLABLE_IDS].count,
        )?;
        self.validate_offsets(
            bytes,
            section::SYLLABLE_OFFSETS,
            self.sections[section::SYLLABLE_POOL].length,
        )?;
        self.validate_offsets(bytes, section::CODE_BUCKET_OFFSETS, self.candidate_count)?;
        self.validate_offsets(
            bytes,
            section::LITERAL_CODE_OFFSETS,
            self.sections[section::LITERAL_CODE_POOL].length,
        )?;
        self.validate_offsets(
            bytes,
            section::SINGLE_SYLLABLE_OFFSETS,
            self.sections[section::SINGLE_SYLLABLE_CODE_IDS].count,
        )?;

        let text_pool = self.section_bytes(bytes, section::TEXT_POOL);
        let syllable_pool = self.section_bytes(bytes, section::SYLLABLE_POOL);
        let literal_pool = self.section_bytes(bytes, section::LITERAL_CODE_POOL);
        let authority_bitmap = self.section_bytes(bytes, section::AUTHORITY_BITMAP);
        if self.candidate_count % 8 != 0
            && authority_bitmap
                .last()
                .is_some_and(|last| last & !((1u8 << (self.candidate_count % 8)) - 1) != 0)
        {
            return Err(corrupt());
        }
        for row in 0..self.candidate_count {
            let start = self.u32_at(bytes, section::ROW_TEXT_OFFSETS, row) as usize;
            let end = self.u32_at(bytes, section::ROW_TEXT_OFFSETS, row + 1) as usize;
            if start == end || std::str::from_utf8(&text_pool[start..end]).is_err() {
                return Err(corrupt());
            }
            let weight = self.i32_at(bytes, section::ROW_WEIGHTS, row);
            if weight < 0 {
                return Err(corrupt());
            }
            let reading_or_literal = self.u32_at(bytes, section::ROW_READING_IDS, row) as usize;
            if self.authority(bytes, row) {
                if reading_or_literal >= self.reading_count {
                    return Err(corrupt());
                }
            } else if reading_or_literal >= self.literal_code_count {
                return Err(corrupt());
            }
        }
        for syllable in 0..self.syllable_count {
            let start = self.u32_at(bytes, section::SYLLABLE_OFFSETS, syllable) as usize;
            let end = self.u32_at(bytes, section::SYLLABLE_OFFSETS, syllable + 1) as usize;
            let text = std::str::from_utf8(&syllable_pool[start..end]).map_err(|_| corrupt())?;
            if !is_pinyin_syllable(text) {
                return Err(corrupt());
            }
            if syllable > 0 {
                let prev_start =
                    self.u32_at(bytes, section::SYLLABLE_OFFSETS, syllable - 1) as usize;
                let prev_end = start;
                if syllable_pool[prev_start..prev_end] >= syllable_pool[start..end] {
                    return Err(corrupt());
                }
            }
        }
        for reading in 0..self.reading_count {
            let start = self.u32_at(bytes, section::READING_SYLLABLE_OFFSETS, reading) as usize;
            let end = self.u32_at(bytes, section::READING_SYLLABLE_OFFSETS, reading + 1) as usize;
            if start == end {
                return Err(corrupt());
            }
            for position in start..end {
                if self.u16_at(bytes, section::READING_SYLLABLE_IDS, position) as usize
                    >= self.syllable_count
                {
                    return Err(corrupt());
                }
            }
            let representative =
                self.u32_at(bytes, section::READING_REPRESENTATIVE_ROWS, reading) as usize;
            if representative >= self.candidate_count
                || !self.authority(bytes, representative)
                || self.u32_at(bytes, section::ROW_READING_IDS, representative) as usize != reading
            {
                return Err(corrupt());
            }
        }
        let mut previous_literal: Option<&[u8]> = None;
        for literal in 0..self.literal_code_count {
            let start = self.u32_at(bytes, section::LITERAL_CODE_OFFSETS, literal) as usize;
            let end = self.u32_at(bytes, section::LITERAL_CODE_OFFSETS, literal + 1) as usize;
            let code = &literal_pool[start..end];
            let text = std::str::from_utf8(code).map_err(|_| corrupt())?;
            if text.is_empty() || flatten_code(text) != text || is_erased_spelling(text) {
                return Err(corrupt());
            }
            if previous_literal.is_some_and(|previous| previous >= code) {
                return Err(corrupt());
            }
            previous_literal = Some(code);
        }
        let mut reading_seen = vec![false; self.reading_count];
        for row in 0..self.candidate_count {
            if !self.authority(bytes, row) {
                continue;
            }
            let reading = self.u32_at(bytes, section::ROW_READING_IDS, row) as usize;
            if !reading_seen[reading] {
                if self.u32_at(bytes, section::READING_REPRESENTATIVE_ROWS, reading) as usize != row
                {
                    return Err(corrupt());
                }
                reading_seen[reading] = true;
            }
        }
        if reading_seen.iter().any(|seen| !seen) {
            return Err(corrupt());
        }
        let mut calculated_total = 0u64;
        let mut calculated_zero = 0usize;
        let mut calculated_minimum = i32::MAX;
        for row in 0..self.candidate_count {
            let weight = self.i32_at(bytes, section::ROW_WEIGHTS, row);
            if weight > 0 {
                calculated_total = calculated_total.saturating_add(weight as u64);
                calculated_minimum = calculated_minimum.min(weight);
            } else {
                calculated_zero += 1;
            }
        }
        if calculated_total != self.total_weight
            || calculated_zero != self.zero_weight_count
            || (calculated_total > 0 && calculated_minimum != self.minimum_positive_weight)
            || (calculated_total == 0 && self.minimum_positive_weight != 0)
        {
            return Err(corrupt());
        }
        for code_id in 0..self.code_count {
            let start = self.u32_at(bytes, section::CODE_BUCKET_OFFSETS, code_id) as usize;
            let end = self.u32_at(bytes, section::CODE_BUCKET_OFFSETS, code_id + 1) as usize;
            if start == end {
                return Err(corrupt());
            }
            if end - start > 1 {
                let mut unique_rows = HashSet::with_capacity(end - start);
                let mut previous: Option<(i32, usize)> = None;
                for row in start..end {
                    let text_start = self.u32_at(bytes, section::ROW_TEXT_OFFSETS, row) as usize;
                    let text_end = self.u32_at(bytes, section::ROW_TEXT_OFFSETS, row + 1) as usize;
                    let text = &text_pool[text_start..text_end];
                    let syllables = if self.authority(bytes, row) {
                        let reading = self.u32_at(bytes, section::ROW_READING_IDS, row) as usize;
                        let sequence_start =
                            self.u32_at(bytes, section::READING_SYLLABLE_OFFSETS, reading) as usize;
                        let sequence_end =
                            self.u32_at(bytes, section::READING_SYLLABLE_OFFSETS, reading + 1)
                                as usize;
                        let section = self.sections[section::READING_SYLLABLE_IDS];
                        &bytes
                            [section.offset + sequence_start * 2..section.offset + sequence_end * 2]
                    } else {
                        &[]
                    };
                    if !unique_rows.insert((text, syllables)) {
                        return Err(corrupt());
                    }
                    let weight = self.i32_at(bytes, section::ROW_WEIGHTS, row);
                    if let Some((previous_weight, previous_row)) = previous {
                        let previous_text_start =
                            self.u32_at(bytes, section::ROW_TEXT_OFFSETS, previous_row) as usize;
                        let previous_text_end =
                            self.u32_at(bytes, section::ROW_TEXT_OFFSETS, previous_row + 1)
                                as usize;
                        let previous_text = &text_pool[previous_text_start..previous_text_end];
                        if previous_weight < weight
                            || (previous_weight == weight
                                && (previous_text > text
                                    || (previous_text == text
                                        && self.compare_row_syllables(bytes, previous_row, row)
                                            != std::cmp::Ordering::Less)))
                        {
                            return Err(corrupt());
                        }
                    }
                    previous = Some((weight, row));
                }
            }
        }
        let mut prior_single_offset = 0usize;
        for index in 0..27 {
            let offset = self.u32_at(bytes, section::SINGLE_SYLLABLE_OFFSETS, index) as usize;
            if offset < prior_single_offset {
                return Err(corrupt());
            }
            prior_single_offset = offset;
        }
        for index in 0..self.sections[section::SINGLE_SYLLABLE_CODE_IDS].count {
            if self.u32_at(bytes, section::SINGLE_SYLLABLE_CODE_IDS, index) as usize
                >= self.code_count
            {
                return Err(corrupt());
            }
        }
        Ok(())
    }

    fn compare_row_syllables(
        &self,
        bytes: &[u8],
        left_row: usize,
        right_row: usize,
    ) -> std::cmp::Ordering {
        let row_sequence = |row| {
            if self.authority(bytes, row) {
                let reading = self.u32_at(bytes, section::ROW_READING_IDS, row) as usize;
                let start = self.u32_at(bytes, section::READING_SYLLABLE_OFFSETS, reading) as usize;
                let end =
                    self.u32_at(bytes, section::READING_SYLLABLE_OFFSETS, reading + 1) as usize;
                start..end
            } else {
                0..0
            }
        };
        let left = row_sequence(left_row);
        let right = row_sequence(right_row);
        for offset in 0..left.len().min(right.len()) {
            match self
                .u16_at(bytes, section::READING_SYLLABLE_IDS, left.start + offset)
                .cmp(&self.u16_at(bytes, section::READING_SYLLABLE_IDS, right.start + offset))
            {
                std::cmp::Ordering::Equal => {}
                order => return order,
            }
        }
        left.len().cmp(&right.len())
    }

    fn validate_offsets(
        &self,
        bytes: &[u8],
        index: usize,
        limit: usize,
    ) -> Result<(), YivacyError> {
        let section = self.sections[index];
        if section.count == 0 || self.u32_at(bytes, index, 0) != 0 {
            return Err(corrupt());
        }
        let mut previous = 0usize;
        for item in 1..section.count {
            let current = self.u32_at(bytes, index, item) as usize;
            if current < previous || current > limit {
                return Err(corrupt());
            }
            previous = current;
        }
        if previous != limit {
            return Err(corrupt());
        }
        Ok(())
    }

    fn validate_tries(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        self.validate_trie(bytes, true)?;
        self.validate_trie(bytes, false)?;
        let mut code_terminals = vec![false; self.code_count];
        for node in 0..self.code_node_count {
            let terminal = self.node_terminal(bytes, false, node);
            if terminal != EMPTY_ID {
                let slot = code_terminals
                    .get_mut(terminal as usize)
                    .ok_or_else(corrupt)?;
                if *slot {
                    return Err(corrupt());
                }
                *slot = true;
            }
        }
        if code_terminals.iter().any(|seen| !seen) {
            return Err(corrupt());
        }
        let mut reading_terminals = vec![false; self.reading_count];
        for node in 0..self.spelling_node_count {
            let terminal = self.node_terminal(bytes, true, node);
            if terminal != EMPTY_ID {
                let slot = reading_terminals
                    .get_mut(terminal as usize)
                    .ok_or_else(corrupt)?;
                if *slot {
                    return Err(corrupt());
                }
                *slot = true;
            }
        }
        if reading_terminals.iter().any(|seen| !seen) {
            return Err(corrupt());
        }
        self.validate_code_trie_cross_references(bytes)?;
        self.validate_spelling_trie_cross_references(bytes)?;
        self.validate_single_syllable_index(bytes)?;
        self.validate_trie_max_weights(bytes, true)?;
        self.validate_trie_max_weights(bytes, false)?;
        Ok(())
    }

    fn validate_code_trie_cross_references(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        #[derive(Clone, Copy)]
        struct Frame {
            node: usize,
            next_child: usize,
            path_len: usize,
            logical_len: usize,
            entered: bool,
        }

        let labels = self.section_bytes(bytes, section::CODE_LABELS);
        let mut stack = vec![Frame {
            node: 0,
            next_child: 0,
            path_len: 0,
            logical_len: 0,
            entered: false,
        }];
        let mut path = Vec::<u8>::new();
        let mut logical_path = Vec::<u32>::new();
        let mut next_logical_id = 1u32;
        let mut next_code_id = 0usize;

        while !stack.is_empty() {
            let frame_index = stack.len() - 1;
            let node = stack[frame_index].node;
            if !stack[frame_index].entered {
                stack[frame_index].entered = true;
                let terminal = self.node_terminal(bytes, false, node);
                if terminal != EMPTY_ID {
                    let code_id = terminal as usize;
                    if code_id != next_code_id || path.is_empty() {
                        return Err(corrupt());
                    }
                    let row_start =
                        self.u32_at(bytes, section::CODE_BUCKET_OFFSETS, code_id) as usize;
                    let row_end =
                        self.u32_at(bytes, section::CODE_BUCKET_OFFSETS, code_id + 1) as usize;
                    for row in row_start..row_end {
                        if !self.row_code_matches_path(bytes, row, &path) {
                            return Err(corrupt());
                        }
                    }

                    let mut adding_nodes = false;
                    for &logical_id in &logical_path {
                        if !adding_nodes && logical_id < next_logical_id {
                            continue;
                        }
                        if logical_id != next_logical_id {
                            return Err(corrupt());
                        }
                        adding_nodes = true;
                        next_logical_id = next_logical_id.checked_add(1).ok_or_else(corrupt)?;
                    }
                    next_code_id += 1;
                }
            }

            let child_count = self.node_child_count(bytes, false, node);
            if stack[frame_index].next_child < child_count {
                let child_start = self.node_child_start(bytes, false, node);
                let child = child_start + stack[frame_index].next_child;
                stack[frame_index].next_child += 1;

                path.truncate(stack[frame_index].path_len);
                logical_path.truncate(stack[frame_index].logical_len);
                let label_start = self.node_label_start(bytes, false, child);
                let label_len = self.node_label_len(bytes, false, child);
                path.extend_from_slice(&labels[label_start..label_start + label_len]);
                let logical_end = self.u24_at(bytes, section::CODE_LOGICAL_IDS, child);
                let logical_start = logical_end + 1 - label_len as u32;
                logical_path.extend(logical_start..=logical_end);
                stack.push(Frame {
                    node: child,
                    next_child: 0,
                    path_len: path.len(),
                    logical_len: logical_path.len(),
                    entered: false,
                });
            } else {
                stack.pop();
                if let Some(parent) = stack.last() {
                    path.truncate(parent.path_len);
                    logical_path.truncate(parent.logical_len);
                }
            }
        }

        if next_code_id != self.code_count
            || next_logical_id != self.sections[section::CODE_LABELS].count as u32 + 1
        {
            return Err(corrupt());
        }
        Ok(())
    }

    fn row_code_matches_path(&self, bytes: &[u8], row: usize, path: &[u8]) -> bool {
        let row_value = self.u32_at(bytes, section::ROW_READING_IDS, row) as usize;
        if !self.authority(bytes, row) {
            let start = self.u32_at(bytes, section::LITERAL_CODE_OFFSETS, row_value) as usize;
            let end = self.u32_at(bytes, section::LITERAL_CODE_OFFSETS, row_value + 1) as usize;
            return self.section_bytes(bytes, section::LITERAL_CODE_POOL)[start..end] == *path;
        }

        let syllable_pool = self.section_bytes(bytes, section::SYLLABLE_POOL);
        let sequence_start =
            self.u32_at(bytes, section::READING_SYLLABLE_OFFSETS, row_value) as usize;
        let sequence_end =
            self.u32_at(bytes, section::READING_SYLLABLE_OFFSETS, row_value + 1) as usize;
        let mut path_offset = 0usize;
        for position in sequence_start..sequence_end {
            let syllable = self.u16_at(bytes, section::READING_SYLLABLE_IDS, position) as usize;
            let start = self.u32_at(bytes, section::SYLLABLE_OFFSETS, syllable) as usize;
            let end = self.u32_at(bytes, section::SYLLABLE_OFFSETS, syllable + 1) as usize;
            let next_offset = match path_offset.checked_add(end - start) {
                Some(next_offset) => next_offset,
                None => return false,
            };
            if path.get(path_offset..next_offset) != Some(&syllable_pool[start..end]) {
                return false;
            }
            path_offset = next_offset;
        }
        path_offset == path.len()
    }

    fn validate_spelling_trie_cross_references(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        let mut logical_path = Vec::<u32>::new();
        let mut next_logical_id = 1u32;

        for reading in 0..self.reading_count {
            let sequence_start =
                self.u32_at(bytes, section::READING_SYLLABLE_OFFSETS, reading) as usize;
            let sequence_end =
                self.u32_at(bytes, section::READING_SYLLABLE_OFFSETS, reading + 1) as usize;
            let sequence_len = sequence_end - sequence_start;
            let mut node = 0usize;
            let mut sequence_offset = 0usize;
            logical_path.clear();

            while sequence_offset < sequence_len {
                let wanted = self.u16_at(
                    bytes,
                    section::READING_SYLLABLE_IDS,
                    sequence_start + sequence_offset,
                );
                let child_start = self.node_child_start(bytes, true, node);
                let child_end = child_start + self.node_child_count(bytes, true, node);
                let mut low = child_start;
                let mut high = child_end;
                while low < high {
                    let middle = low + (high - low) / 2;
                    let label_start = self.node_label_start(bytes, true, middle);
                    let symbol = self.u16_at(bytes, section::SPELLING_LABELS, label_start);
                    if symbol < wanted {
                        low = middle + 1;
                    } else {
                        high = middle;
                    }
                }
                if low == child_end
                    || self.u16_at(
                        bytes,
                        section::SPELLING_LABELS,
                        self.node_label_start(bytes, true, low),
                    ) != wanted
                {
                    return Err(corrupt());
                }

                let child = low;
                let label_start = self.node_label_start(bytes, true, child);
                let label_len = self.node_label_len(bytes, true, child);
                if sequence_offset + label_len > sequence_len {
                    return Err(corrupt());
                }
                for offset in 0..label_len {
                    if self.u16_at(bytes, section::SPELLING_LABELS, label_start + offset)
                        != self.u16_at(
                            bytes,
                            section::READING_SYLLABLE_IDS,
                            sequence_start + sequence_offset + offset,
                        )
                    {
                        return Err(corrupt());
                    }
                }
                let logical_end = self.u24_at(bytes, section::SPELLING_LOGICAL_IDS, child);
                let logical_start = logical_end + 1 - label_len as u32;
                logical_path.extend(logical_start..=logical_end);
                sequence_offset += label_len;
                node = child;
            }
            if self.node_terminal(bytes, true, node) as usize != reading {
                return Err(corrupt());
            }

            let mut adding_nodes = false;
            for &logical_id in &logical_path {
                if !adding_nodes && logical_id < next_logical_id {
                    continue;
                }
                if logical_id != next_logical_id {
                    return Err(corrupt());
                }
                adding_nodes = true;
                next_logical_id = next_logical_id.checked_add(1).ok_or_else(corrupt)?;
            }
        }
        if next_logical_id != self.sections[section::SPELLING_LABELS].count as u32 + 1 {
            return Err(corrupt());
        }
        Ok(())
    }

    fn validate_single_syllable_index(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        let mut next_positions = [0usize; 26];
        let mut end_positions = [0usize; 26];
        for initial in 0..26 {
            next_positions[initial] =
                self.u32_at(bytes, section::SINGLE_SYLLABLE_OFFSETS, initial) as usize;
            end_positions[initial] =
                self.u32_at(bytes, section::SINGLE_SYLLABLE_OFFSETS, initial + 1) as usize;
        }

        for reading in 0..self.reading_count {
            let sequence_start =
                self.u32_at(bytes, section::READING_SYLLABLE_OFFSETS, reading) as usize;
            let sequence_end =
                self.u32_at(bytes, section::READING_SYLLABLE_OFFSETS, reading + 1) as usize;
            if sequence_end - sequence_start != 1 {
                continue;
            }
            let syllable =
                self.u16_at(bytes, section::READING_SYLLABLE_IDS, sequence_start) as usize;
            let syllable_start = self.u32_at(bytes, section::SYLLABLE_OFFSETS, syllable) as usize;
            let initial = self.section_bytes(bytes, section::SYLLABLE_POOL)[syllable_start];
            if !(b'a'..=b'z').contains(&initial) {
                continue;
            }
            let initial_index = usize::from(initial - b'a');
            let representative =
                self.u32_at(bytes, section::READING_REPRESENTATIVE_ROWS, reading) as usize;
            let code_id = self
                .code_id_for_row(bytes, representative)
                .ok_or_else(corrupt)?;
            let position = next_positions[initial_index];
            if position >= end_positions[initial_index]
                || self.u32_at(bytes, section::SINGLE_SYLLABLE_CODE_IDS, position) as usize
                    != code_id
            {
                return Err(corrupt());
            }
            next_positions[initial_index] += 1;
        }
        if next_positions != end_positions {
            return Err(corrupt());
        }
        Ok(())
    }

    fn validate_trie_max_weights(&self, bytes: &[u8], spelling: bool) -> Result<(), YivacyError> {
        let node_count = if spelling {
            self.spelling_node_count
        } else {
            self.code_node_count
        };
        for node in (0..node_count).rev() {
            let terminal = self.node_terminal(bytes, spelling, node);
            let terminal_weight = if terminal == EMPTY_ID {
                0
            } else if spelling {
                let row = self.u32_at(
                    bytes,
                    section::READING_REPRESENTATIVE_ROWS,
                    terminal as usize,
                ) as usize;
                let code_id = self.code_id_for_row(bytes, row).ok_or_else(corrupt)?;
                let bucket_start =
                    self.u32_at(bytes, section::CODE_BUCKET_OFFSETS, code_id) as usize;
                self.i32_at(bytes, section::ROW_WEIGHTS, bucket_start)
            } else {
                let bucket_start =
                    self.u32_at(bytes, section::CODE_BUCKET_OFFSETS, terminal as usize) as usize;
                self.i32_at(bytes, section::ROW_WEIGHTS, bucket_start)
            };
            let child_start = self.node_child_start(bytes, spelling, node);
            let child_end = child_start + self.node_child_count(bytes, spelling, node);
            let expected = (child_start..child_end).fold(terminal_weight, |weight, child| {
                weight.max(self.node_max_weight(bytes, spelling, child))
            });
            if self.node_max_weight(bytes, spelling, node) != expected {
                return Err(corrupt());
            }
        }
        Ok(())
    }

    fn code_id_for_row(&self, bytes: &[u8], row: usize) -> Option<usize> {
        if row >= self.candidate_count {
            return None;
        }
        let mut low = 0usize;
        let mut high = self.code_count;
        while low < high {
            let middle = low + (high - low) / 2;
            let end = self.u32_at(bytes, section::CODE_BUCKET_OFFSETS, middle + 1) as usize;
            if row < end {
                high = middle;
            } else {
                low = middle + 1;
            }
        }
        (low < self.code_count).then_some(low)
    }

    fn validate_trie(&self, bytes: &[u8], spelling: bool) -> Result<(), YivacyError> {
        let (labels_section, logical_section, node_count, label_count) = if spelling {
            (
                section::SPELLING_LABELS,
                section::SPELLING_LOGICAL_IDS,
                self.spelling_node_count,
                self.sections[section::SPELLING_LABELS].count,
            )
        } else {
            (
                section::CODE_LABELS,
                section::CODE_LOGICAL_IDS,
                self.code_node_count,
                self.sections[section::CODE_LABELS].count,
            )
        };
        let labels = self.section_bytes(bytes, labels_section);
        let mut expected_child_start = 1usize;
        let mut expected_label_start = 0usize;
        let logical_node_count = label_count.checked_add(1).ok_or_else(corrupt)?;
        if logical_node_count > U24_MAX {
            return Err(corrupt());
        }
        let mut coverage = vec![false; logical_node_count];
        coverage[0] = true;
        for node in 0..node_count {
            let child_start = self.node_child_start(bytes, spelling, node);
            let child_count = self.node_child_count(bytes, spelling, node);
            let label_start = self.node_label_start(bytes, spelling, node);
            let label_len = self.node_label_len(bytes, spelling, node);
            let logical_end = self.u24_at(bytes, logical_section, node) as usize;
            let terminal = self.node_terminal(bytes, spelling, node);
            let max_weight = self.node_max_weight(bytes, spelling, node);
            if child_start != expected_child_start
                || child_start
                    .checked_add(child_count)
                    .is_none_or(|end| end > node_count)
                || (child_count > 0 && child_start <= node)
                || max_weight < 0
            {
                return Err(corrupt());
            }
            expected_child_start += child_count;
            if node == 0 {
                if label_start != 0 || label_len != 0 || logical_end != 0 || terminal != EMPTY_ID {
                    return Err(corrupt());
                }
            } else {
                if label_len == 0
                    || label_start != expected_label_start
                    || label_start
                        .checked_add(label_len)
                        .is_none_or(|end| end > label_count)
                {
                    return Err(corrupt());
                }
                expected_label_start += label_len;
                let start = logical_end
                    .checked_add(1)
                    .and_then(|end| end.checked_sub(label_len))
                    .ok_or_else(corrupt)?;
                if start == 0
                    || logical_end >= U24_MAX
                    || logical_end >= coverage.len()
                    || coverage[start..=logical_end].iter().any(|&covered| covered)
                {
                    return Err(corrupt());
                }
                coverage[start..=logical_end].fill(true);
            }
            if terminal != EMPTY_ID {
                let max_terminal = if spelling {
                    self.reading_count
                } else {
                    self.code_count
                };
                if terminal as usize >= max_terminal {
                    return Err(corrupt());
                }
            }
        }
        if expected_child_start != node_count || expected_label_start != label_count {
            return Err(corrupt());
        }

        // Child labels are read only after every child label range has been
        // validated, so malformed but checksummed images cannot panic here.
        for node in 0..node_count {
            let child_start = self.node_child_start(bytes, spelling, node);
            let child_count = self.node_child_count(bytes, spelling, node);
            let mut previous_symbol = None;
            for child in child_start..child_start + child_count {
                let child_label = self.node_label_start(bytes, spelling, child);
                let symbol = if spelling {
                    self.u16_at(bytes, labels_section, child_label)
                } else {
                    u16::from(labels[child_label])
                };
                if spelling && usize::from(symbol) >= self.syllable_count {
                    return Err(corrupt());
                }
                if previous_symbol.is_some_and(|previous| previous >= symbol) {
                    return Err(corrupt());
                }
                previous_symbol = Some(symbol);
            }
        }
        if coverage.iter().any(|&covered| !covered) {
            return Err(corrupt());
        }
        Ok(())
    }

    pub(crate) fn section_bytes<'a>(&self, bytes: &'a [u8], index: usize) -> &'a [u8] {
        let section = self.sections[index];
        &bytes[section.offset..section.offset + section.length]
    }

    pub(crate) fn u32_at(&self, bytes: &[u8], section_index: usize, index: usize) -> u32 {
        let section = self.sections[section_index];
        let offset = section.offset + index * 4;
        u32::from_le_bytes(
            bytes[offset..offset + 4]
                .try_into()
                .expect("validated u32 section"),
        )
    }

    pub(crate) fn i32_at(&self, bytes: &[u8], section_index: usize, index: usize) -> i32 {
        let section = self.sections[section_index];
        let offset = section.offset + index * 4;
        i32::from_le_bytes(
            bytes[offset..offset + 4]
                .try_into()
                .expect("validated i32 section"),
        )
    }

    pub(crate) fn u16_at(&self, bytes: &[u8], section_index: usize, index: usize) -> u16 {
        let section = self.sections[section_index];
        let offset = section.offset + index * 2;
        u16::from_le_bytes(
            bytes[offset..offset + 2]
                .try_into()
                .expect("validated u16 section"),
        )
    }

    pub(crate) fn u24_at(&self, bytes: &[u8], section_index: usize, index: usize) -> u32 {
        let section = self.sections[section_index];
        let offset = section.offset + index * 3;
        u32::from(bytes[offset])
            | (u32::from(bytes[offset + 1]) << 8)
            | (u32::from(bytes[offset + 2]) << 16)
    }

    pub(crate) fn authority(&self, bytes: &[u8], row: usize) -> bool {
        let section = self.sections[section::AUTHORITY_BITMAP];
        bytes[section.offset + row / 8] & (1 << (row % 8)) != 0
    }

    pub(crate) fn node_child_start(&self, bytes: &[u8], spelling: bool, node: usize) -> usize {
        let section_index = if spelling {
            section::SPELLING_NODES
        } else {
            section::CODE_NODES
        };
        let at = self.sections[section_index].offset + node * NODE_SIZE;
        read_u24(bytes, at).expect("validated trie node") as usize
    }

    pub(crate) fn node_child_count(&self, bytes: &[u8], spelling: bool, node: usize) -> usize {
        let section_index = if spelling {
            section::SPELLING_NODES
        } else {
            section::CODE_NODES
        };
        let at = self.sections[section_index].offset + node * NODE_SIZE + 3;
        usize::from(u16::from_le_bytes(
            bytes[at..at + 2].try_into().expect("validated trie node"),
        ))
    }

    pub(crate) fn node_label_start(&self, bytes: &[u8], spelling: bool, node: usize) -> usize {
        let section_index = if spelling {
            section::SPELLING_NODES
        } else {
            section::CODE_NODES
        };
        let at = self.sections[section_index].offset + node * NODE_SIZE + 5;
        read_u24(bytes, at).expect("validated trie node") as usize
    }

    pub(crate) fn node_label_len(&self, bytes: &[u8], spelling: bool, node: usize) -> usize {
        let section_index = if spelling {
            section::SPELLING_NODES
        } else {
            section::CODE_NODES
        };
        let at = self.sections[section_index].offset + node * NODE_SIZE + 8;
        usize::from(bytes[at])
    }

    pub(crate) fn node_terminal(&self, bytes: &[u8], spelling: bool, node: usize) -> u32 {
        let section_index = if spelling {
            section::SPELLING_NODES
        } else {
            section::CODE_NODES
        };
        let at = self.sections[section_index].offset + node * NODE_SIZE + 9;
        read_u24(bytes, at).expect("validated trie node")
    }

    pub(crate) fn node_max_weight(&self, bytes: &[u8], spelling: bool, node: usize) -> i32 {
        let section_index = if spelling {
            section::SPELLING_NODES
        } else {
            section::CODE_NODES
        };
        let at = self.sections[section_index].offset + node * NODE_SIZE + 12;
        i32::from_le_bytes(bytes[at..at + 4].try_into().expect("validated trie node"))
    }
}

fn corrupt() -> YivacyError {
    YivacyError::new(ErrorCode::CorruptPack)
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, YivacyError> {
    let end = offset.checked_add(2).ok_or_else(corrupt)?;
    let raw: [u8; 2] = bytes
        .get(offset..end)
        .ok_or_else(corrupt)?
        .try_into()
        .map_err(|_| corrupt())?;
    Ok(u16::from_le_bytes(raw))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, YivacyError> {
    let end = offset.checked_add(4).ok_or_else(corrupt)?;
    let raw: [u8; 4] = bytes
        .get(offset..end)
        .ok_or_else(corrupt)?
        .try_into()
        .map_err(|_| corrupt())?;
    Ok(u32::from_le_bytes(raw))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, YivacyError> {
    let end = offset.checked_add(8).ok_or_else(corrupt)?;
    let raw: [u8; 8] = bytes
        .get(offset..end)
        .ok_or_else(corrupt)?
        .try_into()
        .map_err(|_| corrupt())?;
    Ok(u64::from_le_bytes(raw))
}

fn read_i32(bytes: &[u8], offset: usize) -> Result<i32, YivacyError> {
    let end = offset.checked_add(4).ok_or_else(corrupt)?;
    let raw: [u8; 4] = bytes
        .get(offset..end)
        .ok_or_else(corrupt)?
        .try_into()
        .map_err(|_| corrupt())?;
    Ok(i32::from_le_bytes(raw))
}

fn read_u24(bytes: &[u8], offset: usize) -> Result<u32, YivacyError> {
    let end = offset.checked_add(3).ok_or_else(corrupt)?;
    let raw = bytes.get(offset..end).ok_or_else(corrupt)?;
    Ok(u32::from(raw[0]) | (u32::from(raw[1]) << 8) | (u32::from(raw[2]) << 16))
}

static NEXT_ENTRY_OWNER_ID: AtomicU64 = AtomicU64::new(1);

pub fn new_entry_owner_id() -> u64 {
    NEXT_ENTRY_OWNER_ID.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct EntryIdentity {
    pub owner_id: u64,
    pub row_id: u32,
}

#[derive(Clone, Copy)]
enum EntryViewSource<'a> {
    Image {
        dictionary: &'a MemoryDictionary,
        row_id: u32,
    },
    Owned {
        entry: &'a DictionaryEntry,
        identity: EntryIdentity,
    },
}

#[derive(Clone, Copy)]
pub struct DictionaryEntryView<'a> {
    source: EntryViewSource<'a>,
}

impl DictionaryEntry {
    pub fn view(&self, identity: EntryIdentity) -> DictionaryEntryView<'_> {
        DictionaryEntryView {
            source: EntryViewSource::Owned {
                entry: self,
                identity,
            },
        }
    }
}

impl<'a> DictionaryEntryView<'a> {
    fn from_image(dictionary: &'a MemoryDictionary, row_id: u32) -> Self {
        Self {
            source: EntryViewSource::Image { dictionary, row_id },
        }
    }

    pub fn identity(self) -> EntryIdentity {
        match self.source {
            EntryViewSource::Image { dictionary, row_id } => EntryIdentity {
                owner_id: dictionary.owner_id,
                row_id,
            },
            EntryViewSource::Owned { identity, .. } => identity,
        }
    }

    pub fn text(self) -> &'a str {
        match self.source {
            EntryViewSource::Image { dictionary, row_id } => dictionary.row_text(row_id as usize),
            EntryViewSource::Owned { entry, .. } => entry.text.as_str(),
        }
    }

    pub fn code(self) -> String {
        match self.source {
            EntryViewSource::Image { dictionary, row_id } => dictionary.row_code(row_id as usize),
            EntryViewSource::Owned { entry, .. } => entry.code.clone(),
        }
    }

    pub fn syllables(self) -> SyllableIter<'a> {
        match self.source {
            EntryViewSource::Image { dictionary, row_id } => {
                dictionary.row_syllables(row_id as usize)
            }
            EntryViewSource::Owned { entry, .. } => SyllableIter {
                source: SyllableIterSource::Owned(entry.syllables.iter()),
                next: 0,
                end: entry.syllables.len(),
            },
        }
    }

    pub fn weight(self) -> i32 {
        match self.source {
            EntryViewSource::Image { dictionary, row_id } => dictionary.row_weight(row_id as usize),
            EntryViewSource::Owned { entry, .. } => entry.weight,
        }
    }

    pub fn reading_is_authoritative(self) -> bool {
        match self.source {
            EntryViewSource::Image { dictionary, row_id } => {
                dictionary.row_is_authoritative(row_id as usize)
            }
            EntryViewSource::Owned { entry, .. } => entry.reading_is_authoritative,
        }
    }

    pub fn to_owned(self) -> DictionaryEntry {
        let syllables: Vec<String> = self.syllables().map(str::to_owned).collect();
        DictionaryEntry {
            text: self.text().to_owned(),
            code: self.code(),
            syllables,
            reading_is_authoritative: self.reading_is_authoritative(),
            weight: self.weight(),
        }
    }
}

pub struct SyllableIter<'a> {
    source: SyllableIterSource<'a>,
    next: usize,
    end: usize,
}

enum SyllableIterSource<'a> {
    Image(&'a MemoryDictionary),
    Owned(std::slice::Iter<'a, String>),
}

impl<'a> Iterator for SyllableIter<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<Self::Item> {
        if self.next == self.end {
            return None;
        }
        match self.source {
            SyllableIterSource::Image(dictionary) => {
                let syllable_id = dictionary.reading_syllable_id(self.next);
                self.next += 1;
                Some(dictionary.syllable_text(syllable_id as usize))
            }
            SyllableIterSource::Owned(ref mut iterator) => {
                let syllable = iterator.next()?;
                self.next += 1;
                Some(syllable.as_str())
            }
        }
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.end - self.next;
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for SyllableIter<'_> {}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpellingCodeMatch {
    pub code: String,
    pub syllables: Vec<String>,
    pub omitted_letters: usize,
    pub match_penalty: i32,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinyinCodeMatch {
    pub start: usize,
    pub end: usize,
    pub code: String,
    pub syllables: Vec<String>,
    pub correction_edits: u8,
    pub correction_syllables: u8,
    pub match_penalty: i32,
    pub is_partial: bool,
}

#[doc(hidden)]
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PinyinGraphMatchCache {
    input: String,
    dictionary_identity: u64,
    graph_correction_edits: u8,
    max_edits: u8,
    max_states_per_start: usize,
    result_limit: usize,
    starts: Vec<CachedPinyinStartMatches>,
}

impl PinyinGraphMatchCache {
    #[cfg(test)]
    pub(crate) fn shares_start_with(&self, other: &Self, start: usize) -> bool {
        self.starts
            .get(start)
            .zip(other.starts.get(start))
            .is_some_and(|(left, right)| Arc::ptr_eq(&left.matches, &right.matches))
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct CachedPinyinStartMatches {
    matches: Arc<[CompactPinyinMatch]>,
    max_dependency_position: usize,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct CompactPinyinMatch {
    end: usize,
    reading_index: usize,
    correction_edits: u8,
    correction_syllables: u8,
    match_penalty: i32,
    is_partial: bool,
}

#[derive(Default)]
struct PinyinGraphSearchScratch {
    pending: BinaryHeap<Reverse<(Reverse<i32>, i32, u8, u8, usize, u32, TrieCursor)>>,
    best_seen: HashMap<(usize, TrieCursor, u8), (i32, u8)>,
    matches: HashMap<(usize, usize, bool), (i32, u8, u8)>,
    graph_edge_offsets: Vec<usize>,
    graph_edges: Vec<IndexedGraphEdge>,
}

#[derive(Clone, Copy)]
struct IndexedGraphEdge {
    end: usize,
    correction_edits: u8,
    correction_syllables: u8,
    match_penalty: i32,
    is_partial: bool,
    syllable: IndexedGraphSyllable,
}

#[derive(Clone, Copy)]
enum IndexedGraphSyllable {
    Boundary,
    Unknown,
    Id(u16),
}

fn is_cancelled(cancellation: Option<&AtomicBool>) -> bool {
    cancellation.is_some_and(|token| token.load(Ordering::Acquire))
}

impl PinyinGraphSearchScratch {
    fn decode_graph_edges(
        &mut self,
        graph: &PinyinGraph,
        dictionary: &MemoryDictionary,
        cancellation: Option<&AtomicBool>,
    ) -> Option<()> {
        self.graph_edge_offsets.clear();
        self.graph_edges.clear();
        for position in 0..=graph.input_len() {
            if is_cancelled(cancellation) {
                return None;
            }
            self.graph_edge_offsets.push(self.graph_edges.len());
            if position == graph.input_len() {
                break;
            }
            for edge in graph.matching_edges_from(position) {
                if is_cancelled(cancellation) {
                    return None;
                }
                let syllable = match edge.syllable.as_deref() {
                    None => IndexedGraphSyllable::Boundary,
                    Some(syllable) => dictionary
                        .syllable_id(syllable)
                        .map_or(IndexedGraphSyllable::Unknown, IndexedGraphSyllable::Id),
                };
                self.graph_edges.push(IndexedGraphEdge {
                    end: edge.end,
                    correction_edits: edge.correction_edits,
                    correction_syllables: edge.correction_syllables,
                    match_penalty: edge.match_penalty,
                    is_partial: edge.is_partial,
                    syllable,
                });
            }
        }
        self.graph_edge_offsets.push(self.graph_edges.len());
        Some(())
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
struct TrieCursor {
    node_index: u32,
    step: u8,
}

#[derive(Clone, Copy)]
struct TrieNodeView {
    child_start: usize,
    child_count: usize,
    label_start: usize,
    label_len: usize,
    terminal_id: u32,
    max_weight: i32,
    logical_id: u32,
}

pub struct MemoryDictionary {
    backing: Arc<dyn DictionaryBacking>,
    layout: ImageLayout,
    owner_id: u64,
}

struct RankedMatchHead<'a> {
    dictionary: &'a MemoryDictionary,
    item: &'a CompactPinyinMatch,
    start_index: usize,
    match_index: usize,
}

impl PartialEq for RankedMatchHead<'_> {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == std::cmp::Ordering::Equal
    }
}

impl Eq for RankedMatchHead<'_> {}

impl PartialOrd for RankedMatchHead<'_> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for RankedMatchHead<'_> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        compact_pinyin_match_order(
            self.dictionary,
            other.item,
            other.start_index,
            self.item,
            self.start_index,
        )
        .then_with(|| other.start_index.cmp(&self.start_index))
        .then_with(|| other.match_index.cmp(&self.match_index))
    }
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

type SpellingPending = BinaryHeap<Reverse<(Reverse<i32>, i32, usize, u32, usize, TrieCursor)>>;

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

    pub fn codes_matching_spelling(
        &self,
        spelling: &str,
        max_states: usize,
        limit: usize,
    ) -> Vec<SpellingCodeMatch> {
        self.codes_matching_spelling_inner(spelling, max_states, limit, None)
            .unwrap_or_default()
    }

    pub fn codes_matching_spelling_cancellable(
        &self,
        spelling: &str,
        max_states: usize,
        limit: usize,
        cancellation: &AtomicBool,
    ) -> Option<Vec<SpellingCodeMatch>> {
        self.codes_matching_spelling_inner(spelling, max_states, limit, Some(cancellation))
    }

    fn codes_matching_spelling_inner(
        &self,
        spelling: &str,
        max_states: usize,
        limit: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<SpellingCodeMatch>> {
        if spelling.is_empty()
            || max_states == 0
            || limit == 0
            || self.layout.reading_count == 0
            || !spelling
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'\'')
        {
            return Some(Vec::new());
        }
        if is_cancelled(cancellation) {
            return None;
        }

        let root = TrieCursor {
            node_index: 0,
            step: 0,
        };
        let mut pending = SpellingPending::new();
        pending.push(Reverse((
            Reverse(self.trie_max_weight(true, root)),
            0,
            0,
            self.trie_logical_id(true, root),
            0,
            root,
        )));
        let mut best_seen = HashMap::from([((root, 0usize), (0i32, 0usize))]);
        let mut matches = HashMap::<usize, (i32, usize)>::new();
        let mut visited_states = 0usize;
        let mut scheduled_states = 1usize;
        let bytes = spelling.as_bytes();

        while let Some(Reverse((_, match_penalty, omitted_letters, _, input_offset, cursor))) =
            pending.pop()
        {
            if is_cancelled(cancellation) {
                return None;
            }
            if best_seen
                .get(&(cursor, input_offset))
                .is_some_and(|best| *best < (match_penalty, omitted_letters))
            {
                continue;
            }
            if visited_states >= max_states {
                break;
            }
            visited_states += 1;

            let mut syllable_offset = input_offset;
            if syllable_offset > 0 && bytes.get(syllable_offset) == Some(&b'\'') {
                syllable_offset += 1;
            }
            if syllable_offset == bytes.len() {
                if omitted_letters > 0 {
                    if let Some(reading_id) = self.trie_terminal(true, cursor) {
                        matches
                            .entry(reading_id)
                            .and_modify(|best| {
                                *best = (*best).min((match_penalty, omitted_letters))
                            })
                            .or_insert((match_penalty, omitted_letters));
                    }
                }
                continue;
            }

            for (syllable_id, next_cursor) in self.trie_children(true, cursor) {
                if is_cancelled(cancellation) {
                    return None;
                }
                let syllable = self.syllable_text(usize::from(syllable_id));
                let syllable_bytes = syllable.as_bytes();
                let mut queue_match = |consumed: usize, is_abbreviation: bool| {
                    let next_offset = syllable_offset + consumed;
                    let next_omitted = omitted_letters
                        .saturating_add(syllable_bytes.len().saturating_sub(consumed));
                    let next_penalty = match_penalty.saturating_add(if is_abbreviation {
                        SPELLING_ABBREVIATION_PENALTY_Q16
                    } else {
                        0
                    });
                    let next_score = (next_penalty, next_omitted);
                    let state_key = (next_cursor, next_offset);
                    if best_seen
                        .get(&state_key)
                        .is_some_and(|best| *best <= next_score)
                    {
                        return;
                    }
                    if scheduled_states >= max_states {
                        return;
                    }
                    best_seen.insert(state_key, next_score);
                    pending.push(Reverse((
                        Reverse(self.trie_max_weight(true, next_cursor)),
                        next_penalty,
                        next_omitted,
                        self.trie_logical_id(true, next_cursor),
                        next_offset,
                        next_cursor,
                    )));
                    scheduled_states += 1;
                };

                if bytes[syllable_offset..].starts_with(syllable_bytes) {
                    queue_match(syllable_bytes.len(), false);
                }
                for_each_abbreviation_prefix(syllable, |consumed| {
                    if bytes[syllable_offset..].starts_with(&syllable_bytes[..consumed]) {
                        queue_match(consumed, true);
                    }
                });
            }
        }

        let mut ranked: Vec<_> = matches
            .into_iter()
            .map(|(reading_id, (match_penalty, omitted_letters))| {
                (
                    SpellingCodeMatch {
                        code: self.reading_code(reading_id),
                        syllables: self
                            .reading_syllables(reading_id)
                            .map(str::to_owned)
                            .collect(),
                        omitted_letters,
                        match_penalty,
                    },
                    self.reading_max_weight(reading_id),
                )
            })
            .collect();
        let order = |(left, left_weight): &(SpellingCodeMatch, i32),
                     (right, right_weight): &(SpellingCodeMatch, i32)| {
            right_weight
                .cmp(left_weight)
                .then_with(|| left.match_penalty.cmp(&right.match_penalty))
                .then_with(|| left.omitted_letters.cmp(&right.omitted_letters))
                .then_with(|| left.code.cmp(&right.code))
                .then_with(|| left.syllables.cmp(&right.syllables))
        };
        if ranked.len() > limit {
            ranked.select_nth_unstable_by(limit, order);
            ranked.truncate(limit);
        }
        ranked.sort_unstable_by(order);
        Some(ranked.into_iter().map(|(matched, _)| matched).collect())
    }

    pub fn codes_matching_pinyin_graph(
        &self,
        graph: &PinyinGraph,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
    ) -> Vec<PinyinCodeMatch> {
        self.codes_matching_pinyin_graph_incremental_inner(
            graph,
            max_edits,
            max_states_per_start,
            limit,
            None,
            None,
        )
        .map(|(matches, _)| matches)
        .unwrap_or_default()
    }

    pub fn codes_matching_pinyin_graph_cancellable(
        &self,
        graph: &PinyinGraph,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
        cancellation: &AtomicBool,
    ) -> Option<Vec<PinyinCodeMatch>> {
        self.codes_matching_pinyin_graph_incremental_inner(
            graph,
            max_edits,
            max_states_per_start,
            limit,
            Some(cancellation),
            None,
        )
        .map(|(matches, _)| matches)
    }

    #[doc(hidden)]
    pub fn codes_matching_pinyin_graph_incremental(
        &self,
        graph: &PinyinGraph,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
        previous: Option<&PinyinGraphMatchCache>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<(Vec<PinyinCodeMatch>, PinyinGraphMatchCache)> {
        self.codes_matching_pinyin_graph_incremental_inner(
            graph,
            max_edits,
            max_states_per_start,
            limit,
            cancellation,
            previous,
        )
    }

    fn codes_matching_pinyin_graph_incremental_inner(
        &self,
        graph: &PinyinGraph,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
        cancellation: Option<&AtomicBool>,
        previous: Option<&PinyinGraphMatchCache>,
    ) -> Option<(Vec<PinyinCodeMatch>, PinyinGraphMatchCache)> {
        if self.layout.reading_count == 0
            || graph.input_len() == 0
            || max_edits > 2
            || max_states_per_start == 0
            || limit == 0
        {
            return Some((
                Vec::new(),
                PinyinGraphMatchCache {
                    input: graph.input().to_owned(),
                    dictionary_identity: self.owner_id,
                    graph_correction_edits: graph.max_correction_edits(),
                    max_edits,
                    max_states_per_start,
                    result_limit: limit,
                    starts: Vec::new(),
                },
            ));
        }
        if is_cancelled(cancellation) {
            return None;
        }

        let previous_is_compatible = previous.is_some_and(|cache| {
            cache.dictionary_identity == self.owner_id
                && cache.graph_correction_edits == graph.max_correction_edits()
                && cache.max_edits == max_edits
                && cache.max_states_per_start == max_states_per_start
                && cache.result_limit >= limit
        });
        let common_prefix = previous
            .filter(|_| previous_is_compatible)
            .map_or(0, |cache| {
                cache
                    .input
                    .chars()
                    .zip(graph.input().chars())
                    .take_while(|(left, right)| left == right)
                    .count()
            });
        let same_input = previous
            .filter(|_| previous_is_compatible)
            .is_some_and(|cache| cache.input == graph.input());
        let reusable_position = if same_input {
            usize::MAX
        } else {
            common_prefix.saturating_sub(yivacy_pinyin::MAX_PINYIN_SYLLABLE_LENGTH)
        };
        let mut cached_starts = Vec::with_capacity(graph.input_len());
        let mut search_scratch = PinyinGraphSearchScratch::default();
        let mut graph_edges_decoded = false;
        for start in 0..graph.input_len() {
            if is_cancelled(cancellation) {
                return None;
            }
            let reusable = previous
                .filter(|_| previous_is_compatible)
                .and_then(|cache| cache.starts.get(start))
                .filter(|cached| {
                    same_input
                        || (start < reusable_position
                            && cached.max_dependency_position < reusable_position)
                });
            if let Some(cached) = reusable {
                cached_starts.push(CachedPinyinStartMatches {
                    matches: Arc::clone(&cached.matches),
                    max_dependency_position: cached.max_dependency_position,
                });
            } else {
                if !graph_edges_decoded {
                    search_scratch.decode_graph_edges(graph, self, cancellation)?;
                    graph_edges_decoded = true;
                }
                cached_starts.push(self.search_pinyin_graph_start(
                    start,
                    max_edits,
                    max_states_per_start,
                    limit,
                    cancellation,
                    &mut search_scratch,
                )?);
            }
        }

        let mut pending = BinaryHeap::with_capacity(cached_starts.len());
        let mut available = 0usize;
        for (start_index, cached) in cached_starts.iter().enumerate() {
            if is_cancelled(cancellation) {
                return None;
            }
            available += cached.matches.len();
            if let Some(item) = cached.matches.first() {
                pending.push(RankedMatchHead {
                    dictionary: self,
                    item,
                    start_index,
                    match_index: 0,
                });
            }
        }
        let mut result = Vec::with_capacity(limit.min(available));
        while result.len() < limit {
            if is_cancelled(cancellation) {
                return None;
            }
            let Some(head) = pending.pop() else {
                break;
            };
            let reading_id = head.item.reading_index;
            result.push(PinyinCodeMatch {
                start: head.start_index,
                end: head.item.end,
                code: self.reading_code(reading_id),
                syllables: self
                    .reading_syllables(reading_id)
                    .map(str::to_owned)
                    .collect(),
                correction_edits: head.item.correction_edits,
                correction_syllables: head.item.correction_syllables,
                match_penalty: head.item.match_penalty,
                is_partial: head.item.is_partial,
            });
            let next_index = head.match_index + 1;
            if let Some(item) = cached_starts[head.start_index].matches.get(next_index) {
                pending.push(RankedMatchHead {
                    dictionary: self,
                    item,
                    start_index: head.start_index,
                    match_index: next_index,
                });
            }
        }
        Some((
            result,
            PinyinGraphMatchCache {
                input: graph.input().to_owned(),
                dictionary_identity: self.owner_id,
                graph_correction_edits: graph.max_correction_edits(),
                max_edits,
                max_states_per_start,
                result_limit: limit,
                starts: cached_starts,
            },
        ))
    }

    fn search_pinyin_graph_start(
        &self,
        start: usize,
        max_edits: u8,
        max_states_per_start: usize,
        limit: usize,
        cancellation: Option<&AtomicBool>,
        scratch: &mut PinyinGraphSearchScratch,
    ) -> Option<CachedPinyinStartMatches> {
        let root = TrieCursor {
            node_index: 0,
            step: 0,
        };
        scratch.pending.clear();
        scratch.pending.push(Reverse((
            Reverse(self.trie_max_weight(true, root)),
            0,
            0,
            0,
            start,
            self.trie_logical_id(true, root),
            root,
        )));
        scratch.best_seen.clear();
        scratch.best_seen.insert((start, root, 0), (0, 0));
        let mut scheduled_states = 1usize;
        let mut visited = 0usize;
        let mut max_dependency_position = start;
        scratch.matches.clear();

        while let Some(Reverse((_, penalty, edits, corrected_syllables, position, _, cursor))) =
            scratch.pending.pop()
        {
            if is_cancelled(cancellation) {
                return None;
            }
            if scratch
                .best_seen
                .get(&(position, cursor, corrected_syllables))
                .is_some_and(|best| *best < (penalty, edits))
            {
                continue;
            }
            if visited >= max_states_per_start {
                break;
            }
            visited += 1;
            max_dependency_position = max_dependency_position.max(position);

            if let Some(reading_id) = self.trie_terminal(true, cursor) {
                retain_graph_match(
                    &mut scratch.matches,
                    position,
                    reading_id,
                    false,
                    penalty,
                    edits,
                    corrected_syllables,
                );
            }
            let edge_start = scratch.graph_edge_offsets[position];
            let edge_end = scratch.graph_edge_offsets[position + 1];
            for edge in &scratch.graph_edges[edge_start..edge_end] {
                if is_cancelled(cancellation) {
                    return None;
                }
                let next_edits = edits.saturating_add(edge.correction_edits);
                let next_corrected_syllables =
                    corrected_syllables.saturating_add(edge.correction_syllables);
                if next_edits > max_edits {
                    continue;
                }
                let next_penalty = penalty.saturating_add(edge.match_penalty);
                let next_cursor = match edge.syllable {
                    IndexedGraphSyllable::Boundary => {
                        if let Some(reading_id) = self.trie_terminal(true, cursor) {
                            retain_graph_match(
                                &mut scratch.matches,
                                edge.end,
                                reading_id,
                                false,
                                next_penalty,
                                next_edits,
                                next_corrected_syllables,
                            );
                        }
                        schedule_graph_state(
                            &mut scratch.pending,
                            &mut scratch.best_seen,
                            &mut scheduled_states,
                            (edge.end, cursor, next_corrected_syllables),
                            next_penalty,
                            next_edits,
                            next_corrected_syllables,
                            self.trie_max_weight(true, cursor),
                            self.trie_logical_id(true, cursor),
                            max_states_per_start,
                        );
                        continue;
                    }
                    IndexedGraphSyllable::Unknown => continue,
                    IndexedGraphSyllable::Id(syllable_id) => {
                        let Some(cursor) = self.trie_advance(true, cursor, syllable_id) else {
                            continue;
                        };
                        cursor
                    }
                };

                if edge.is_partial {
                    if let Some(reading_id) = self.trie_terminal(true, next_cursor) {
                        retain_graph_match(
                            &mut scratch.matches,
                            edge.end,
                            reading_id,
                            true,
                            next_penalty,
                            next_edits,
                            next_corrected_syllables,
                        );
                    }
                    continue;
                }
                schedule_graph_state(
                    &mut scratch.pending,
                    &mut scratch.best_seen,
                    &mut scheduled_states,
                    (edge.end, next_cursor, next_corrected_syllables),
                    next_penalty,
                    next_edits,
                    next_corrected_syllables,
                    self.trie_max_weight(true, next_cursor),
                    self.trie_logical_id(true, next_cursor),
                    max_states_per_start,
                );
            }
        }

        let mut ranked: Vec<_> = scratch
            .matches
            .drain()
            .map(
                |(
                    (end, reading_index, is_partial),
                    (match_penalty, correction_edits, correction_syllables),
                )| CompactPinyinMatch {
                    end,
                    reading_index,
                    correction_edits,
                    correction_syllables,
                    match_penalty,
                    is_partial,
                },
            )
            .collect();
        let order = |left: &CompactPinyinMatch, right: &CompactPinyinMatch| {
            compact_pinyin_match_order(self, left, start, right, start)
        };
        if ranked.len() > limit {
            ranked.select_nth_unstable_by(limit, order);
            ranked.truncate(limit);
        }
        ranked.sort_unstable_by(order);
        Some(CachedPinyinStartMatches {
            matches: Arc::from(ranked),
            max_dependency_position,
        })
    }

    pub fn ranked_codes_with_prefix(
        &self,
        prefix: &str,
        max_states: usize,
        limit: usize,
    ) -> Vec<String> {
        self.ranked_codes_with_prefix_inner(prefix, max_states, limit, None)
            .unwrap_or_default()
    }

    pub fn ranked_codes_with_prefix_cancellable(
        &self,
        prefix: &str,
        max_states: usize,
        limit: usize,
        cancellation: &AtomicBool,
    ) -> Option<Vec<String>> {
        self.ranked_codes_with_prefix_inner(prefix, max_states, limit, Some(cancellation))
    }

    fn ranked_codes_with_prefix_inner(
        &self,
        prefix: &str,
        max_states: usize,
        limit: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<String>> {
        if is_cancelled(cancellation) {
            return None;
        }
        if prefix.is_empty() || max_states == 0 || limit == 0 || self.layout.code_count == 0 {
            return Some(Vec::new());
        }
        let mut root = TrieCursor {
            node_index: 0,
            step: 0,
        };
        for byte in prefix.bytes() {
            root = match self.trie_advance(false, root, u16::from(byte)) {
                Some(next) => next,
                None => return Some(Vec::new()),
            };
        }

        let mut pending = BinaryHeap::from([(
            self.trie_max_weight(false, root),
            Reverse(self.trie_logical_id(false, root)),
            root,
        )]);
        let mut result = BinaryHeap::<Reverse<(i32, Reverse<String>)>>::new();
        for _ in 0..max_states {
            if is_cancelled(cancellation) {
                return None;
            }
            let Some((_, Reverse(_logical_id), cursor)) = pending.pop() else {
                break;
            };
            if let Some(code_id) = self.trie_terminal(false, cursor) {
                let code = self.code_for_id(code_id);
                let weight = self.row_weight(self.layout.u32_at(
                    self.bytes(),
                    section::CODE_BUCKET_OFFSETS,
                    code_id,
                ) as usize);
                if result.len() < limit {
                    result.push(Reverse((weight, Reverse(code))));
                } else if let Some(Reverse((worst_weight, Reverse(worst_code)))) = result.peek() {
                    if weight > *worst_weight
                        || (weight == *worst_weight && code.as_str() < worst_code.as_str())
                    {
                        result.pop();
                        result.push(Reverse((weight, Reverse(code))));
                    }
                }
            }
            for (_, child) in self.trie_children(false, cursor) {
                pending.push((
                    self.trie_max_weight(false, child),
                    Reverse(self.trie_logical_id(false, child)),
                    child,
                ));
            }
            if result.len() == limit {
                let Reverse((worst_weight, _)) = result.peek().expect("full result heap");
                if pending
                    .peek()
                    .is_none_or(|(weight, _, _)| *weight < *worst_weight)
                {
                    break;
                }
            }
        }
        let mut result = result
            .into_iter()
            .map(|Reverse((weight, Reverse(code)))| (weight, code))
            .collect::<Vec<_>>();
        result.sort_by(|(left_weight, left), (right_weight, right)| {
            right_weight.cmp(left_weight).then_with(|| left.cmp(right))
        });
        Some(result.into_iter().map(|(_, code)| code).collect())
    }

    fn bytes(&self) -> &[u8] {
        self.backing.as_bytes()
    }

    fn row_text(&self, row_id: usize) -> &str {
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

    fn row_weight(&self, row_id: usize) -> i32 {
        self.layout
            .i32_at(self.bytes(), section::ROW_WEIGHTS, row_id)
    }

    fn row_is_authoritative(&self, row_id: usize) -> bool {
        self.layout.authority(self.bytes(), row_id)
    }

    fn row_reading_or_literal_id(&self, row_id: usize) -> usize {
        self.layout
            .u32_at(self.bytes(), section::ROW_READING_IDS, row_id) as usize
    }

    fn row_syllables(&self, row_id: usize) -> SyllableIter<'_> {
        if !self.row_is_authoritative(row_id) {
            return SyllableIter {
                source: SyllableIterSource::Image(self),
                next: 0,
                end: 0,
            };
        }
        self.reading_syllables(self.row_reading_or_literal_id(row_id))
    }

    fn reading_syllables(&self, reading_id: usize) -> SyllableIter<'_> {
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

    fn reading_syllable_id(&self, position: usize) -> u16 {
        self.layout
            .u16_at(self.bytes(), section::READING_SYLLABLE_IDS, position)
    }

    fn syllable_text(&self, syllable_id: usize) -> &str {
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

    fn row_code(&self, row_id: usize) -> String {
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

    fn reading_code(&self, reading_id: usize) -> String {
        self.reading_syllables(reading_id).collect()
    }

    fn reading_code_cmp(&self, left_reading: usize, right_reading: usize) -> std::cmp::Ordering {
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

    fn reading_max_weight(&self, reading_id: usize) -> i32 {
        self.row_weight(self.reading_representative_row(reading_id))
    }

    fn code_for_id(&self, code_id: usize) -> String {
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

    fn node(&self, spelling: bool, node_index: usize) -> TrieNodeView {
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

    fn trie_symbol(&self, spelling: bool, node_index: usize, label_offset: usize) -> u16 {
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

    fn trie_state_for_child(&self, spelling: bool, child_index: usize) -> TrieCursor {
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

    fn trie_advance(&self, spelling: bool, state: TrieCursor, symbol: u16) -> Option<TrieCursor> {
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

    fn trie_children(&self, spelling: bool, state: TrieCursor) -> TrieChildIter<'_> {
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

    fn trie_logical_id(&self, spelling: bool, state: TrieCursor) -> u32 {
        let node = self.node(spelling, state.node_index as usize);
        if state.step == 0 {
            node.logical_id
        } else {
            node.logical_id - (node.label_len as u32) + u32::from(state.step)
        }
    }

    fn trie_max_weight(&self, spelling: bool, state: TrieCursor) -> i32 {
        self.node(spelling, state.node_index as usize).max_weight
    }

    fn trie_terminal(&self, spelling: bool, state: TrieCursor) -> Option<usize> {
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

    fn syllable_id(&self, syllable: &str) -> Option<u16> {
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

impl<'a> DictionaryEntryIter<'a> {
    fn new(dictionary: &'a MemoryDictionary, start: usize, end: usize) -> Self {
        Self {
            dictionary,
            next: start,
            end,
        }
    }

    pub fn len(&self) -> usize {
        self.end - self.next
    }

    pub fn is_empty(&self) -> bool {
        self.next == self.end
    }
}

pub struct DictionaryEntryIter<'a> {
    dictionary: &'a MemoryDictionary,
    next: usize,
    end: usize,
}

impl<'a> Iterator for DictionaryEntryIter<'a> {
    type Item = DictionaryEntryView<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.next == self.end {
            return None;
        }
        let row_id = u32::try_from(self.next).expect("validated row count fits u32");
        self.next += 1;
        Some(DictionaryEntryView::from_image(self.dictionary, row_id))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let remaining = self.end - self.next;
        (remaining, Some(remaining))
    }
}

impl ExactSizeIterator for DictionaryEntryIter<'_> {}

struct TrieChildIter<'a> {
    dictionary: &'a MemoryDictionary,
    spelling: bool,
    state: TrieCursor,
    next_child: usize,
    end_child: usize,
    internal: bool,
}

impl Iterator for TrieChildIter<'_> {
    type Item = (u16, TrieCursor);

    fn next(&mut self) -> Option<Self::Item> {
        if self.internal {
            self.internal = false;
            let node_index = self.state.node_index as usize;
            let node = self.dictionary.node(self.spelling, node_index);
            let step = usize::from(self.state.step);
            if step >= node.label_len {
                return None;
            }
            let symbol = self.dictionary.trie_symbol(self.spelling, node_index, step);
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
        let symbol = self.dictionary.trie_symbol(self.spelling, child, 0);
        Some((
            symbol,
            self.dictionary.trie_state_for_child(self.spelling, child),
        ))
    }
}

fn syllables_equal<'a>(left: SyllableIter<'a>, right: &[String]) -> bool {
    left.eq(right.iter().map(String::as_str))
}

fn retain_graph_match(
    matches: &mut HashMap<(usize, usize, bool), (i32, u8, u8)>,
    end: usize,
    reading_id: usize,
    is_partial: bool,
    match_penalty: i32,
    correction_edits: u8,
    correction_syllables: u8,
) {
    matches
        .entry((end, reading_id, is_partial))
        .and_modify(|best| {
            *best = (*best).min((match_penalty, correction_edits, correction_syllables))
        })
        .or_insert((match_penalty, correction_edits, correction_syllables));
}

fn schedule_graph_state(
    pending: &mut BinaryHeap<Reverse<(Reverse<i32>, i32, u8, u8, usize, u32, TrieCursor)>>,
    best_seen: &mut HashMap<(usize, TrieCursor, u8), (i32, u8)>,
    scheduled_states: &mut usize,
    state: (usize, TrieCursor, u8),
    match_penalty: i32,
    edits: u8,
    corrected_syllables: u8,
    max_weight: i32,
    logical_id: u32,
    max_states: usize,
) {
    let score = (match_penalty, edits);
    if let Some(best) = best_seen.get_mut(&state) {
        if *best <= score {
            return;
        }
        *best = score;
    } else {
        if *scheduled_states >= max_states {
            return;
        }
        best_seen.insert(state, score);
        *scheduled_states += 1;
    }
    pending.push(Reverse((
        Reverse(max_weight),
        match_penalty,
        edits,
        corrected_syllables,
        state.0,
        logical_id,
        state.1,
    )));
}

fn compact_pinyin_match_order(
    dictionary: &MemoryDictionary,
    left: &CompactPinyinMatch,
    left_start: usize,
    right: &CompactPinyinMatch,
    right_start: usize,
) -> std::cmp::Ordering {
    dictionary
        .reading_max_weight(right.reading_index)
        .cmp(&dictionary.reading_max_weight(left.reading_index))
        .then_with(|| left.match_penalty.cmp(&right.match_penalty))
        .then_with(|| left.correction_edits.cmp(&right.correction_edits))
        .then_with(|| right.end.cmp(&left.end))
        .then_with(|| left_start.cmp(&right_start))
        .then_with(|| dictionary.reading_code_cmp(left.reading_index, right.reading_index))
        .then_with(|| {
            dictionary
                .reading_syllables(left.reading_index)
                .cmp(dictionary.reading_syllables(right.reading_index))
        })
        .then_with(|| left.is_partial.cmp(&right.is_partial))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CodePrefixMatch {
    pub code: String,
    pub byte_len: usize,
}

pub struct CodePrefixMatches<'a> {
    dictionary: &'a MemoryDictionary,
    input: &'a str,
    cursor: Option<TrieCursor>,
    byte_offset: usize,
}

impl Iterator for CodePrefixMatches<'_> {
    type Item = CodePrefixMatch;

    fn next(&mut self) -> Option<Self::Item> {
        while self.byte_offset < self.input.len() {
            let byte = self.input.as_bytes()[self.byte_offset];
            let state = self.cursor?;
            let next_state = self
                .dictionary
                .trie_advance(false, state, u16::from(byte))?;
            self.byte_offset += 1;
            self.cursor = Some(next_state);
            if let Some(code_id) = self.dictionary.trie_terminal(false, next_state) {
                return Some(CodePrefixMatch {
                    code: self.dictionary.code_for_id(code_id),
                    byte_len: self.byte_offset,
                });
            }
        }
        None
    }
}

impl CodePrefixMatches<'_> {
    pub fn is_input_prefix(&self) -> bool {
        self.byte_offset == self.input.len() && self.cursor.is_some()
    }
}

pub(crate) const MAGIC: &[u8; 4] = b"YDI1";
pub(crate) const VERSION: u16 = 1;
pub(crate) const HEADER_SIZE: usize = 64;
const SECTION_ENTRY_SIZE: usize = 20;
pub(crate) const NODE_SIZE: usize = 16;
const U24_MAX: usize = 0x00ff_ffff;
const EMPTY_ID: u32 = 0x00ff_ffff;
const SECTION_COUNT: usize = 21;

pub(crate) mod section {
    pub const ROW_TEXT_OFFSETS: usize = 0;
    pub const TEXT_POOL: usize = 1;
    pub const ROW_WEIGHTS: usize = 2;
    pub const ROW_READING_IDS: usize = 3;
    pub const AUTHORITY_BITMAP: usize = 4;
    pub const READING_SYLLABLE_OFFSETS: usize = 5;
    pub const READING_SYLLABLE_IDS: usize = 6;
    pub const READING_REPRESENTATIVE_ROWS: usize = 7;
    pub const SYLLABLE_OFFSETS: usize = 8;
    pub const SYLLABLE_POOL: usize = 9;
    pub const CODE_BUCKET_OFFSETS: usize = 10;
    pub const LITERAL_CODE_OFFSETS: usize = 11;
    pub const LITERAL_CODE_POOL: usize = 12;
    pub const SPELLING_NODES: usize = 13;
    pub const SPELLING_LABELS: usize = 14;
    pub const SPELLING_LOGICAL_IDS: usize = 15;
    pub const CODE_NODES: usize = 16;
    pub const CODE_LABELS: usize = 17;
    pub const CODE_LOGICAL_IDS: usize = 18;
    pub const SINGLE_SYLLABLE_OFFSETS: usize = 19;
    pub const SINGLE_SYLLABLE_CODE_IDS: usize = 20;
}

const SECTION_NAMES: [&str; SECTION_COUNT] = [
    "row_text_offsets",
    "text_pool",
    "row_weights",
    "row_reading_ids",
    "authority_bitmap",
    "reading_syllable_offsets",
    "reading_syllable_ids",
    "reading_representative_rows",
    "syllable_offsets",
    "syllable_pool",
    "code_bucket_offsets",
    "literal_code_offsets",
    "literal_code_pool",
    "spelling_nodes",
    "spelling_labels",
    "spelling_logical_ids",
    "code_nodes",
    "code_labels",
    "code_logical_ids",
    "single_syllable_offsets",
    "single_syllable_code_ids",
];

pub(crate) fn compile_image(
    entries: impl IntoIterator<Item = DictionaryEntry>,
) -> Result<Vec<u8>, YivacyError> {
    let grouped = canonicalize(entries);
    let syllables: Vec<String> = grouped
        .values()
        .flatten()
        .filter(|entry| entry.reading_is_authoritative)
        .flat_map(|entry| entry.syllables.iter().cloned())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let syllable_ids: HashMap<&str, u16> = syllables
        .iter()
        .enumerate()
        .map(|(index, syllable)| {
            u16::try_from(index)
                .map(|id| (syllable.as_str(), id))
                .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))
        })
        .collect::<Result<_, _>>()?;

    let mut row_text_offsets = vec![0u32];
    let mut text_pool = Vec::new();
    let mut row_weights = Vec::new();
    let mut row_reading_ids = Vec::new();
    let mut authority_bitmap = Vec::new();
    let mut reading_syllable_offsets = vec![0u32];
    let mut reading_syllable_ids = Vec::new();
    let mut reading_representative_rows = Vec::new();
    let mut code_bucket_offsets = vec![0u32];
    let mut literal_code_offsets = vec![0u32];
    let mut literal_code_pool = Vec::new();
    let mut literal_id_by_code = HashMap::<String, u32>::new();
    let mut reading_id_by_sequence = HashMap::<Vec<u16>, u32>::new();
    let mut single_syllable_ids = BTreeMap::<char, Vec<u32>>::new();
    let mut spelling_builder = SyllableTrieBuilder::new();
    let mut code_builder = ByteTrieBuilder::new();
    let mut total_weight = 0u64;
    let mut minimum_positive_weight = i32::MAX;
    let mut zero_weight_count = 0usize;
    let mut row_count = 0usize;
    let mut code_count = 0usize;

    for (code, rows) in &grouped {
        let code_id = checked_u24(code_count)?;
        let code_max_weight = rows.first().map_or(0, |entry| entry.weight);
        code_builder.insert(code, code_id, code_max_weight)?;
        for entry in rows {
            let row_id =
                u32::try_from(row_count).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
            let text_end = text_pool
                .len()
                .checked_add(entry.text.len())
                .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
            text_pool.extend_from_slice(entry.text.as_bytes());
            row_text_offsets.push(
                u32::try_from(text_end).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?,
            );
            row_weights.push(entry.weight);
            if entry.weight > 0 {
                total_weight = total_weight.saturating_add(entry.weight as u64);
                minimum_positive_weight = minimum_positive_weight.min(entry.weight);
            } else {
                zero_weight_count += 1;
            }

            if entry.reading_is_authoritative {
                let ids: Vec<u16> = entry
                    .syllables
                    .iter()
                    .map(|syllable| syllable_ids[syllable.as_str()])
                    .collect();
                let reading_id = if let Some(&reading_id) = reading_id_by_sequence.get(&ids) {
                    reading_id
                } else {
                    let reading_id = checked_u24(reading_id_by_sequence.len())?;
                    for &id in &ids {
                        reading_syllable_ids.push(id);
                    }
                    let next = reading_syllable_ids.len();
                    reading_syllable_offsets.push(
                        u32::try_from(next)
                            .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?,
                    );
                    reading_representative_rows.push(row_id);
                    spelling_builder.insert(&ids, reading_id, code_max_weight)?;
                    if ids.len() == 1 {
                        let initial = syllables[usize::from(ids[0])]
                            .chars()
                            .next()
                            .expect("validated pinyin syllables are nonempty");
                        single_syllable_ids
                            .entry(initial)
                            .or_default()
                            .push(code_id);
                    }
                    reading_id_by_sequence.insert(ids, reading_id);
                    reading_id
                };
                row_reading_ids.push(reading_id);
                set_bitmap(&mut authority_bitmap, row_count);
            } else {
                let literal_id = if let Some(&literal_id) = literal_id_by_code.get(&entry.code) {
                    literal_id
                } else {
                    let literal_id = u32::try_from(literal_id_by_code.len())
                        .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
                    let end = literal_code_pool
                        .len()
                        .checked_add(entry.code.len())
                        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
                    literal_code_pool.extend_from_slice(entry.code.as_bytes());
                    literal_code_offsets.push(
                        u32::try_from(end).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?,
                    );
                    literal_id_by_code.insert(entry.code.clone(), literal_id);
                    literal_id
                };
                row_reading_ids.push(literal_id);
            }
            row_count += 1;
        }
        code_bucket_offsets
            .push(u32::try_from(row_count).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?);
        code_count += 1;
    }

    authority_bitmap.resize(row_count.div_ceil(8), 0);

    let spelling_trie = spelling_builder.finish()?;
    let code_trie = code_builder.finish()?;
    let mut syllable_offsets = vec![0u32];
    let mut syllable_pool = Vec::new();
    for syllable in &syllables {
        let end = syllable_pool
            .len()
            .checked_add(syllable.len())
            .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
        syllable_pool.extend_from_slice(syllable.as_bytes());
        syllable_offsets
            .push(u32::try_from(end).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?);
    }
    let mut single_syllable_offsets = vec![0u32; 27];
    let mut single_syllable_code_ids = Vec::new();
    for (index, initial) in ('a'..='z').enumerate() {
        if let Some(ids) = single_syllable_ids.get(&initial) {
            single_syllable_code_ids.extend_from_slice(ids);
        }
        single_syllable_offsets[index + 1] = u32::try_from(single_syllable_code_ids.len())
            .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
    }

    let sections = vec![
        fixed_u32_section(&row_text_offsets),
        byte_section(text_pool),
        fixed_i32_section(&row_weights),
        fixed_u32_section(&row_reading_ids),
        byte_section(authority_bitmap),
        fixed_u32_section(&reading_syllable_offsets),
        fixed_u16_section(&reading_syllable_ids),
        fixed_u32_section(&reading_representative_rows),
        fixed_u32_section(&syllable_offsets),
        byte_section(syllable_pool),
        fixed_u32_section(&code_bucket_offsets),
        fixed_u32_section(&literal_code_offsets),
        byte_section(literal_code_pool),
        node_section(&spelling_trie.nodes),
        fixed_u16_section(&spelling_trie.labels),
        u24_section(&spelling_trie.logical_ids)?,
        node_section(&code_trie.nodes),
        byte_section(code_trie.labels),
        u24_section(&code_trie.logical_ids)?,
        fixed_u32_section(&single_syllable_offsets),
        fixed_u32_section(&single_syllable_code_ids),
    ];
    let mut output = vec![0u8; align_to_eight(HEADER_SIZE + SECTION_COUNT * SECTION_ENTRY_SIZE)];
    let mut section_records = Vec::with_capacity(SECTION_COUNT);
    for (index, (data, count)) in sections.into_iter().enumerate() {
        pad_to_eight(&mut output);
        let offset = output.len();
        let end = offset
            .checked_add(data.len())
            .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
        if end > u32::MAX as usize {
            return Err(YivacyError::new(ErrorCode::CorruptPack));
        }
        let checksum = hash(&data);
        output.extend_from_slice(&data);
        section_records.push((offset, data.len(), count, checksum));
        if index + 1 != SECTION_COUNT {
            pad_to_eight(&mut output);
        }
    }
    if output.len() > u32::MAX as usize {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    write_header(
        &mut output,
        row_count,
        code_count,
        reading_syllable_offsets.len() - 1,
        syllables.len(),
        literal_code_offsets.len() - 1,
        spelling_trie.nodes.len(),
        code_trie.nodes.len(),
        total_weight,
        if total_weight == 0 {
            0
        } else {
            minimum_positive_weight
        },
        zero_weight_count,
        &section_records,
    )?;
    Ok(output)
}

fn canonicalize(
    entries: impl IntoIterator<Item = DictionaryEntry>,
) -> BTreeMap<String, Vec<DictionaryEntry>> {
    let mut grouped = GroupedDictionaryRows::new();
    for mut entry in entries {
        if entry.text.is_empty() {
            continue;
        }
        entry.syllables = entry
            .syllables
            .iter()
            .map(|syllable| flatten_code(syllable))
            .collect();
        if (entry.syllables.is_empty() && entry.reading_is_authoritative)
            || entry.syllables.iter().any(String::is_empty)
            || (entry.reading_is_authoritative
                && entry
                    .syllables
                    .iter()
                    .any(|syllable| !is_pinyin_syllable(syllable)))
        {
            continue;
        }
        entry.code = if entry.reading_is_authoritative {
            entry.syllables.concat()
        } else {
            flatten_code(&entry.code)
        };
        if !entry.syllables.is_empty() && entry.syllables.concat() != entry.code {
            continue;
        }
        if entry.code.is_empty() || is_erased_spelling(&entry.code) {
            continue;
        }
        let key = (entry.syllables, entry.text);
        grouped
            .entry(entry.code)
            .or_default()
            .entry(key)
            .and_modify(|(weight, authoritative)| {
                *weight = (*weight).max(entry.weight);
                *authoritative |= entry.reading_is_authoritative;
            })
            .or_insert((entry.weight.max(0), entry.reading_is_authoritative));
    }
    grouped
        .into_iter()
        .map(|(code, candidates)| {
            let mut values: Vec<_> = candidates
                .into_iter()
                .map(
                    |((syllables, text), (weight, reading_is_authoritative))| DictionaryEntry {
                        text,
                        code: code.clone(),
                        syllables,
                        reading_is_authoritative,
                        weight,
                    },
                )
                .collect();
            values.sort_by(|left, right| {
                right
                    .weight
                    .cmp(&left.weight)
                    .then_with(|| left.text.cmp(&right.text))
                    .then_with(|| left.syllables.cmp(&right.syllables))
            });
            (code, values)
        })
        .collect()
}

struct RawNode {
    child_count: usize,
    terminal_id: Option<u32>,
    max_weight: i32,
}

struct RawTrie {
    nodes: Vec<RawNode>,
    parent_symbols: Vec<(u32, u16)>,
}

struct BuiltTrie<L> {
    nodes: Vec<[u8; NODE_SIZE]>,
    labels: Vec<L>,
    logical_ids: Vec<u32>,
}

struct ByteTrieBuilder {
    nodes: Vec<RawNode>,
    parent_symbols: Vec<(u32, u16)>,
    code_path: Vec<u32>,
    previous_code: String,
}

impl ByteTrieBuilder {
    fn new() -> Self {
        Self {
            nodes: vec![RawNode {
                child_count: 0,
                terminal_id: None,
                max_weight: 0,
            }],
            parent_symbols: Vec::new(),
            code_path: vec![0],
            previous_code: String::new(),
        }
    }

    fn insert(&mut self, code: &str, code_id: u32, max_weight: i32) -> Result<(), YivacyError> {
        let common_prefix = self
            .previous_code
            .bytes()
            .zip(code.bytes())
            .take_while(|(left, right)| left == right)
            .count();
        self.code_path.truncate(common_prefix + 1);
        for &node_id in &self.code_path {
            self.nodes[node_id as usize].max_weight =
                self.nodes[node_id as usize].max_weight.max(max_weight);
        }
        for byte in code.bytes().skip(common_prefix) {
            let parent = *self.code_path.last().expect("trie root remains in path");
            let child = u32::try_from(self.nodes.len())
                .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
            self.nodes[parent as usize].child_count += 1;
            self.nodes.push(RawNode {
                child_count: 0,
                terminal_id: None,
                max_weight,
            });
            self.parent_symbols.push((parent, u16::from(byte)));
            self.code_path.push(child);
        }
        let terminal = *self.code_path.last().expect("trie root remains in path");
        self.nodes[terminal as usize].terminal_id = Some(code_id);
        self.previous_code.clear();
        self.previous_code.push_str(code);
        Ok(())
    }

    fn finish(self) -> Result<BuiltTrie<u8>, YivacyError> {
        compress_trie(
            RawTrie {
                nodes: self.nodes,
                parent_symbols: self.parent_symbols,
            },
            |symbol| symbol as u8,
        )
    }
}

struct SyllableTrieBuilder {
    nodes: Vec<RawNode>,
    parent_symbols: Vec<(u32, u16)>,
    child_by_parent_and_symbol: HashMap<(u32, u16), u32>,
}

impl SyllableTrieBuilder {
    fn new() -> Self {
        Self {
            nodes: vec![RawNode {
                child_count: 0,
                terminal_id: None,
                max_weight: 0,
            }],
            parent_symbols: Vec::new(),
            child_by_parent_and_symbol: HashMap::new(),
        }
    }

    fn insert(
        &mut self,
        syllables: &[u16],
        reading_id: u32,
        code_max_weight: i32,
    ) -> Result<(), YivacyError> {
        let mut node_id = 0u32;
        self.nodes[0].max_weight = self.nodes[0].max_weight.max(code_max_weight);
        for &syllable_id in syllables {
            let child = if let Some(&child) =
                self.child_by_parent_and_symbol.get(&(node_id, syllable_id))
            {
                child
            } else {
                let child = u32::try_from(self.nodes.len())
                    .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
                self.nodes[node_id as usize].child_count += 1;
                self.nodes.push(RawNode {
                    child_count: 0,
                    terminal_id: None,
                    max_weight: 0,
                });
                self.parent_symbols.push((node_id, syllable_id));
                self.child_by_parent_and_symbol
                    .insert((node_id, syllable_id), child);
                child
            };
            node_id = child;
            self.nodes[node_id as usize].max_weight =
                self.nodes[node_id as usize].max_weight.max(code_max_weight);
        }
        self.nodes[node_id as usize].terminal_id = Some(reading_id);
        Ok(())
    }

    fn finish(self) -> Result<BuiltTrie<u16>, YivacyError> {
        compress_trie(
            RawTrie {
                nodes: self.nodes,
                parent_symbols: self.parent_symbols,
            },
            |symbol| symbol,
        )
    }
}

fn compress_trie<L: Copy>(
    raw: RawTrie,
    decode_symbol: impl Fn(u16) -> L,
) -> Result<BuiltTrie<L>, YivacyError> {
    let raw_count = raw.nodes.len();
    let mut child_offsets = Vec::with_capacity(raw_count + 1);
    child_offsets.push(0usize);
    for node in &raw.nodes {
        let next = child_offsets
            .last()
            .copied()
            .unwrap_or(0)
            .checked_add(node.child_count)
            .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
        child_offsets.push(next);
    }
    if child_offsets.last().copied() != Some(raw_count.saturating_sub(1)) {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let mut child_cursors = child_offsets[..raw_count].to_vec();
    let mut children = vec![(0u16, 0u32); raw_count.saturating_sub(1)];
    for (index, &(parent, symbol)) in raw.parent_symbols.iter().enumerate() {
        let slot = child_cursors[parent as usize];
        children[slot] = (
            symbol,
            u32::try_from(index + 1).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?,
        );
        child_cursors[parent as usize] += 1;
    }
    for parent in 0..raw_count {
        let start = child_offsets[parent];
        let end = child_offsets[parent + 1];
        children[start..end].sort_unstable_by_key(|(symbol, _)| *symbol);
    }

    let mut raw_to_compact = vec![u32::MAX; raw_count];
    raw_to_compact[0] = 0;
    let mut queue = vec![0usize];
    let mut node_labels = vec![Vec::<L>::new()];
    let mut logical_ids = vec![0u32];
    let mut compact_nodes = vec![[0u8; NODE_SIZE]];
    let mut parent_cursor = 0usize;
    while parent_cursor < queue.len() {
        let raw_parent = queue[parent_cursor];
        let compact_parent = raw_to_compact[raw_parent] as usize;
        let children_start = queue.len();
        let mut direct = Vec::new();
        for slot in child_offsets[raw_parent]..child_offsets[raw_parent + 1] {
            let first_child = children[slot].1 as usize;
            let mut run = vec![first_child];
            let mut endpoint = first_child;
            while run.len() < u8::MAX as usize
                && raw.nodes[endpoint].terminal_id.is_none()
                && raw.nodes[endpoint].child_count == 1
            {
                let next_slot = child_offsets[endpoint];
                endpoint = children[next_slot].1 as usize;
                run.push(endpoint);
            }
            direct.push((endpoint, run));
        }
        for (endpoint, run) in direct {
            let compact_child =
                u32::try_from(queue.len()).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
            raw_to_compact[endpoint] = compact_child;
            queue.push(endpoint);
            let mut label = Vec::with_capacity(run.len());
            for raw_node in &run {
                let symbol = if *raw_node == run[0] {
                    children[child_offsets[raw_parent]..child_offsets[raw_parent + 1]]
                        .iter()
                        .find_map(|&(symbol, child)| {
                            (child as usize == *raw_node).then_some(symbol)
                        })
                        .expect("raw child edge exists")
                } else {
                    let previous = run[label.len() - 1];
                    children[child_offsets[previous]].0
                };
                label.push(decode_symbol(symbol));
            }
            node_labels.push(label);
            logical_ids.push(
                u32::try_from(endpoint).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?,
            );
            compact_nodes.push(encode_node_header(
                0,
                0,
                EMPTY_ID,
                raw.nodes[endpoint].max_weight,
            )?);
        }
        let children_count = queue.len() - children_start;
        encode_child_range(
            &mut compact_nodes[compact_parent],
            children_start,
            children_count,
        )?;
        parent_cursor += 1;
    }
    let mut labels = Vec::new();
    for (index, label) in node_labels.into_iter().enumerate() {
        let label_start = labels.len();
        let label_len = label.len();
        labels.extend(label);
        set_node_label(&mut compact_nodes[index], label_start, label_len)?;
        let terminal = raw.nodes[queue[index]].terminal_id.unwrap_or(EMPTY_ID);
        set_node_terminal(&mut compact_nodes[index], terminal)?;
        set_node_weight(
            &mut compact_nodes[index],
            raw.nodes[queue[index]].max_weight,
        );
    }
    Ok(BuiltTrie {
        nodes: compact_nodes,
        labels,
        logical_ids,
    })
}

fn encode_node_header(
    child_start: usize,
    child_count: usize,
    terminal: u32,
    max_weight: i32,
) -> Result<[u8; NODE_SIZE], YivacyError> {
    let mut node = [0u8; NODE_SIZE];
    encode_child_range(&mut node, child_start, child_count)?;
    set_node_terminal(&mut node, terminal)?;
    set_node_weight(&mut node, max_weight);
    Ok(node)
}

fn encode_child_range(
    node: &mut [u8; NODE_SIZE],
    start: usize,
    count: usize,
) -> Result<(), YivacyError> {
    if start > U24_MAX || count > u16::MAX as usize {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    write_u24(node, 0, start as u32);
    node[3..5].copy_from_slice(&(count as u16).to_le_bytes());
    Ok(())
}

fn set_node_label(
    node: &mut [u8; NODE_SIZE],
    start: usize,
    length: usize,
) -> Result<(), YivacyError> {
    if start > U24_MAX || length > u8::MAX as usize {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    write_u24(node, 5, start as u32);
    node[8] = length as u8;
    Ok(())
}

fn set_node_terminal(node: &mut [u8; NODE_SIZE], terminal: u32) -> Result<(), YivacyError> {
    if terminal != EMPTY_ID && terminal as usize > U24_MAX {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    write_u24(node, 9, terminal);
    Ok(())
}

fn set_node_weight(node: &mut [u8; NODE_SIZE], weight: i32) {
    node[12..16].copy_from_slice(&weight.to_le_bytes());
}

fn canonical_header_number(count: usize) -> Result<u32, YivacyError> {
    u32::try_from(count).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))
}

fn write_header(
    output: &mut [u8],
    row_count: usize,
    code_count: usize,
    reading_count: usize,
    syllable_count: usize,
    literal_code_count: usize,
    spelling_node_count: usize,
    code_node_count: usize,
    total_weight: u64,
    minimum_positive_weight: i32,
    zero_weight_count: usize,
    records: &[(usize, usize, usize, u32)],
) -> Result<(), YivacyError> {
    output[0..4].copy_from_slice(MAGIC);
    output[4..6].copy_from_slice(&VERSION.to_le_bytes());
    output[6..8].copy_from_slice(&(HEADER_SIZE as u16).to_le_bytes());
    output[8..10].copy_from_slice(&(SECTION_COUNT as u16).to_le_bytes());
    output[10..12].copy_from_slice(&0u16.to_le_bytes());
    write_header_u32(output, 12, row_count)?;
    write_header_u32(output, 16, code_count)?;
    write_header_u32(output, 20, reading_count)?;
    write_header_u32(output, 24, syllable_count)?;
    write_header_u32(output, 28, literal_code_count)?;
    write_header_u32(output, 32, spelling_node_count)?;
    write_header_u32(output, 36, code_node_count)?;
    output[40..48].copy_from_slice(&total_weight.to_le_bytes());
    output[48..52].copy_from_slice(&minimum_positive_weight.to_le_bytes());
    write_header_u32(output, 52, zero_weight_count)?;
    let image_length = output.len();
    write_header_u32(output, 56, image_length)?;
    output[60..64].fill(0);
    let directory_offset = HEADER_SIZE;
    for (index, &(offset, length, count, checksum)) in records.iter().enumerate() {
        let at = directory_offset + index * SECTION_ENTRY_SIZE;
        output[at..at + 2].copy_from_slice(&((index + 1) as u16).to_le_bytes());
        output[at + 2..at + 4].copy_from_slice(&0u16.to_le_bytes());
        write_u32(output, at + 4, canonical_header_number(offset)?);
        write_u32(output, at + 8, canonical_header_number(length)?);
        write_u32(output, at + 12, canonical_header_number(count)?);
        write_u32(output, at + 16, checksum);
    }
    Ok(())
}

fn write_header_u32(output: &mut [u8], offset: usize, value: usize) -> Result<(), YivacyError> {
    write_u32(output, offset, canonical_header_number(value)?);
    Ok(())
}

fn write_u24(output: &mut [u8], offset: usize, value: u32) {
    output[offset] = value as u8;
    output[offset + 1] = (value >> 8) as u8;
    output[offset + 2] = (value >> 16) as u8;
}

fn write_u32(output: &mut [u8], offset: usize, value: u32) {
    output[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn fixed_u32_section(values: &[u32]) -> (Vec<u8>, usize) {
    let mut output = Vec::with_capacity(values.len() * 4);
    for value in values {
        output.extend_from_slice(&value.to_le_bytes());
    }
    (output, values.len())
}

fn fixed_i32_section(values: &[i32]) -> (Vec<u8>, usize) {
    let mut output = Vec::with_capacity(values.len() * 4);
    for value in values {
        output.extend_from_slice(&value.to_le_bytes());
    }
    (output, values.len())
}

fn fixed_u16_section(values: &[u16]) -> (Vec<u8>, usize) {
    let mut output = Vec::with_capacity(values.len() * 2);
    for value in values {
        output.extend_from_slice(&value.to_le_bytes());
    }
    (output, values.len())
}

fn u24_section(values: &[u32]) -> Result<(Vec<u8>, usize), YivacyError> {
    let mut output = Vec::with_capacity(values.len() * 3);
    for &value in values {
        if value as usize > U24_MAX {
            return Err(YivacyError::new(ErrorCode::CorruptPack));
        }
        output.push(value as u8);
        output.push((value >> 8) as u8);
        output.push((value >> 16) as u8);
    }
    Ok((output, values.len()))
}

fn node_section(values: &[[u8; NODE_SIZE]]) -> (Vec<u8>, usize) {
    let mut output = Vec::with_capacity(values.len() * NODE_SIZE);
    for node in values {
        output.extend_from_slice(node);
    }
    (output, values.len())
}

fn byte_section(values: Vec<u8>) -> (Vec<u8>, usize) {
    let count = values.len();
    (values, count)
}

fn set_bitmap(bitmap: &mut Vec<u8>, bit: usize) {
    let byte = bit / 8;
    if bitmap.len() <= byte {
        bitmap.resize(byte + 1, 0);
    }
    bitmap[byte] |= 1 << (bit % 8);
}

fn checked_u24(value: usize) -> Result<u32, YivacyError> {
    if value >= U24_MAX {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    Ok(value as u32)
}

fn pad_to_eight(output: &mut Vec<u8>) {
    output.resize(align_to_eight(output.len()), 0);
}

fn align_to_eight(value: usize) -> usize {
    value.saturating_add(7) & !7
}
