//! Full-image validation of offsets, references, rows and the spelling trie.

use super::*;

impl ImageLayout {
    pub(crate) fn validate_section_shapes(&self) -> Result<(), YivacyError> {
        self.expect_shape(section::KEY_ROW_OFFSETS, self.key_count + 1, 4)?;
        self.expect_shape(section::KEY_SYLLABLE_OFFSETS, self.reading_count + 1, 4)?;
        self.expect_shape(section::SYLLABLE_OFFSETS, self.syllable_count + 1, 4)?;
        self.expect_shape(section::KEY_CODE_OFFSETS, self.key_count + 1, 4)?;
        self.expect_shape(section::KEY_IDS_BY_CODE, self.key_count, 4)?;
        self.expect_shape(section::ROW_TEXT_OFFSETS, self.candidate_count + 1, 4)?;
        self.expect_shape(section::ROW_WEIGHTS, self.candidate_count, 4)?;
        self.expect_shape(section::SPELLING_NODES, self.spelling_node_count, NODE_SIZE)?;
        self.expect_shape(section::SPELLING_LOGICAL_IDS, self.spelling_node_count, 3)?;
        let sections = &self.sections;
        if sections[section::KEY_SYLLABLE_IDS].count * 2
            != sections[section::KEY_SYLLABLE_IDS].length
            || sections[section::SYLLABLE_POOL].count != sections[section::SYLLABLE_POOL].length
            || sections[section::CODE_POOL].count != sections[section::CODE_POOL].length
            || sections[section::TEXT_POOL].count != sections[section::TEXT_POOL].length
            || sections[section::SPELLING_LABELS].count * 2
                != sections[section::SPELLING_LABELS].length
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

    pub(crate) fn validate_offsets_and_rows(
        &self,
        bytes: &[u8],
        row_lengths: Option<&mut Vec<u16>>,
    ) -> Result<(), YivacyError> {
        self.validate_offset_tables(bytes)?;
        self.validate_rows_and_syllables(bytes, row_lengths)?;
        self.validate_key_rows(bytes)?;
        self.validate_code_order(bytes)
    }

    fn validate_offset_tables(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        self.validate_offsets(bytes, section::KEY_ROW_OFFSETS, self.candidate_count)?;
        self.validate_offsets(
            bytes,
            section::KEY_SYLLABLE_OFFSETS,
            self.sections[section::KEY_SYLLABLE_IDS].count,
        )?;
        self.validate_offsets(
            bytes,
            section::SYLLABLE_OFFSETS,
            self.sections[section::SYLLABLE_POOL].length,
        )?;
        self.validate_offsets(
            bytes,
            section::KEY_CODE_OFFSETS,
            self.sections[section::CODE_POOL].length,
        )?;
        self.validate_offsets(
            bytes,
            section::ROW_TEXT_OFFSETS,
            self.sections[section::TEXT_POOL].length,
        )?;
        Ok(())
    }

    fn validate_rows_and_syllables(
        &self,
        bytes: &[u8],
        mut row_lengths: Option<&mut Vec<u16>>,
    ) -> Result<(), YivacyError> {
        let text_pool = self.section_bytes(bytes, section::TEXT_POOL);
        let syllable_pool = self.section_bytes(bytes, section::SYLLABLE_POOL);
        let mut weights = WeightStats::new();
        if let Some(lengths) = row_lengths.as_mut() {
            lengths.reserve_exact(self.candidate_count);
        }
        for row in 0..self.candidate_count {
            let start = self.u32_at(bytes, section::ROW_TEXT_OFFSETS, row) as usize;
            let end = self.u32_at(bytes, section::ROW_TEXT_OFFSETS, row + 1) as usize;
            let Ok(text) = std::str::from_utf8(&text_pool[start..end]) else {
                return Err(corrupt());
            };
            let text_len = text.chars().count();
            if !(1..=yivacy_types::MAX_ENTRY_CHARS).contains(&text_len) {
                return Err(corrupt());
            }
            if let Some(lengths) = row_lengths.as_mut() {
                lengths.push(u16::try_from(text_len).map_err(|_| corrupt())?);
            }
            let weight = self.i32_at(bytes, section::ROW_WEIGHTS, row);
            if weight < 0 {
                return Err(corrupt());
            }
            weights.add(weight);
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
                if syllable_pool[prev_start..start] >= syllable_pool[start..end] {
                    return Err(corrupt());
                }
            }
        }

        if weights.total() != self.total_weight
            || weights.zero_count() != self.zero_weight_count
            || weights.minimum_positive() != self.minimum_positive_weight
        {
            return Err(corrupt());
        }
        Ok(())
    }

    fn validate_key_rows(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        let text_pool = self.section_bytes(bytes, section::TEXT_POOL);
        let syllable_pool = self.section_bytes(bytes, section::SYLLABLE_POOL);
        for key in 0..self.key_count {
            let start = self.u32_at(bytes, section::KEY_ROW_OFFSETS, key) as usize;
            let end = self.u32_at(bytes, section::KEY_ROW_OFFSETS, key + 1) as usize;
            if start == end {
                return Err(corrupt());
            }
            let mut previous: Option<(i32, &[u8])> = None;
            for row in start..end {
                let text_start = self.u32_at(bytes, section::ROW_TEXT_OFFSETS, row) as usize;
                let text_end = self.u32_at(bytes, section::ROW_TEXT_OFFSETS, row + 1) as usize;
                let text = &text_pool[text_start..text_end];
                let weight = self.i32_at(bytes, section::ROW_WEIGHTS, row);
                if previous.is_some_and(|previous| row_order((weight, text), previous).is_le()) {
                    return Err(corrupt());
                }
                previous = Some((weight, text));
            }

            let code_start = self.u32_at(bytes, section::KEY_CODE_OFFSETS, key) as usize;
            let code_end = self.u32_at(bytes, section::KEY_CODE_OFFSETS, key + 1) as usize;
            let code = std::str::from_utf8(
                &self.section_bytes(bytes, section::CODE_POOL)[code_start..code_end],
            )
            .map_err(|_| corrupt())?;
            if code.is_empty() {
                return Err(corrupt());
            }
            if key < self.reading_count {
                let syllable_start =
                    self.u32_at(bytes, section::KEY_SYLLABLE_OFFSETS, key) as usize;
                let syllable_end =
                    self.u32_at(bytes, section::KEY_SYLLABLE_OFFSETS, key + 1) as usize;
                if syllable_start == syllable_end {
                    return Err(corrupt());
                }
                let mut remaining = code;
                for position in syllable_start..syllable_end {
                    let syllable_id =
                        self.u16_at(bytes, section::KEY_SYLLABLE_IDS, position) as usize;
                    if syllable_id >= self.syllable_count {
                        return Err(corrupt());
                    }
                    let start = self.u32_at(bytes, section::SYLLABLE_OFFSETS, syllable_id) as usize;
                    let end =
                        self.u32_at(bytes, section::SYLLABLE_OFFSETS, syllable_id + 1) as usize;
                    let syllable = &syllable_pool[start..end];
                    let Some(rest) = remaining.as_bytes().strip_prefix(syllable) else {
                        return Err(corrupt());
                    };
                    remaining = std::str::from_utf8(rest).map_err(|_| corrupt())?;
                }
                if !remaining.is_empty() {
                    return Err(corrupt());
                }
            } else {
                if flatten_code(code) != code || is_erased_spelling(code) {
                    return Err(corrupt());
                }
                if self.u32_at(bytes, section::KEY_SYLLABLE_OFFSETS, self.reading_count) as usize
                    != self.sections[section::KEY_SYLLABLE_IDS].count
                {
                    return Err(corrupt());
                }
            }
        }
        Ok(())
    }

    fn validate_code_order(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        let mut seen = vec![false; self.key_count];
        let code = |key: u32| {
            let start = self.u32_at(bytes, section::KEY_CODE_OFFSETS, key as usize) as usize;
            let end = self.u32_at(bytes, section::KEY_CODE_OFFSETS, key as usize + 1) as usize;
            &self.section_bytes(bytes, section::CODE_POOL)[start..end]
        };
        let mut previous: Option<(u32, &[u8])> = None;
        for position in 0..self.key_count {
            let key = self.u32_at(bytes, section::KEY_IDS_BY_CODE, position);
            if key as usize >= self.key_count || seen[key as usize] {
                return Err(corrupt());
            }
            seen[key as usize] = true;
            let current_code = code(key);
            if let Some((previous_key, previous_code)) = previous {
                if previous_code > current_code
                    || (previous_code == current_code && previous_key > key)
                {
                    return Err(corrupt());
                }
            }
            previous = Some((key, current_code));
        }
        if seen.iter().any(|seen| !seen) {
            return Err(corrupt());
        }
        Ok(())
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

    pub(crate) fn validate_trie(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        if self.spelling_node_count == 0 {
            return Err(corrupt());
        }
        let label_count = self.sections[section::SPELLING_LABELS].count;
        let mut reading_terminals = vec![false; self.reading_count];
        // The compiler appends each parent's children in breadth-first order.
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
            for offset in 0..node.label_len {
                if self.u16_at(bytes, section::SPELLING_LABELS, node.label_start + offset) as usize
                    >= self.syllable_count
                {
                    return Err(corrupt());
                }
            }
            if node.terminal_id != EMPTY_ID {
                let slot = reading_terminals
                    .get_mut(node.terminal_id as usize)
                    .ok_or_else(corrupt)?;
                if *slot {
                    return Err(corrupt());
                }
                *slot = true;
            }
            if (node.logical_id as usize) < node.label_len.saturating_sub(1) {
                return Err(corrupt());
            }
        }
        if next_child != self.spelling_node_count || reading_terminals.iter().any(|seen| !seen) {
            return Err(corrupt());
        }
        self.validate_trie_children_and_weights(bytes)
    }

    fn validate_trie_children_and_weights(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        let mut maximum = 0i32;
        for key in 0..self.reading_count {
            maximum = maximum.max(self.key_max_weight(bytes, key));
        }
        if self.node(bytes, 0).max_weight != maximum {
            return Err(corrupt());
        }
        for node_index in 0..self.spelling_node_count {
            let node = self.node(bytes, node_index);
            let weight = node.max_weight;
            if node.terminal_id != EMPTY_ID
                && weight < self.key_max_weight(bytes, node.terminal_id as usize)
            {
                return Err(corrupt());
            }
            let child_start = node.child_start;
            let child_end = child_start + node.child_count;
            let mut previous_symbol = None;
            for child in child_start..child_end {
                let child_node = self.node(bytes, child);
                if child_node.label_len == 0 || weight < child_node.max_weight {
                    return Err(corrupt());
                }
                let symbol = self.u16_at(bytes, section::SPELLING_LABELS, child_node.label_start);
                if previous_symbol.is_some_and(|previous| previous >= symbol) {
                    return Err(corrupt());
                }
                previous_symbol = Some(symbol);
            }
        }
        Ok(())
    }
}
