//! Full-image validation of offsets, references, rows and the spelling trie.

use super::*;

impl ImageLayout {
    pub(crate) fn validate_section_shapes(&self) -> Result<(), YivacyError> {
        self.expect_shape(section::KEY_ROW_OFFSETS, self.key_count + 1, 4)?;
        self.expect_shape(section::KEY_MAX_WEIGHTS, self.key_count, 4)?;
        self.expect_shape(section::KEY_SYLLABLE_OFFSETS, self.reading_count + 1, 4)?;
        self.expect_shape(section::SYLLABLE_OFFSETS, self.syllable_count + 1, 4)?;
        self.expect_shape(section::KEY_CODE_OFFSETS, self.key_count + 1, 4)?;
        self.expect_shape(section::KEY_IDS_BY_CODE, self.key_count, 4)?;
        self.expect_shape(section::ROW_TEXT_OFFSETS, self.candidate_count + 1, 4)?;
        self.expect_shape(section::ROW_WEIGHTS, self.candidate_count, 4)?;
        self.expect_shape(section::SPELLING_NODES, self.spelling_node_count, NODE_SIZE)?;
        self.expect_shape(section::SPELLING_LOGICAL_IDS, self.spelling_node_count, 3)?;
        let sections = &self.sections;
        if sections[section::KEY_SYLLABLE_IDS].length % 2 != 0
            || sections[section::KEY_SYLLABLE_IDS].count * 2
                != sections[section::KEY_SYLLABLE_IDS].length
            || sections[section::SYLLABLE_POOL].count != sections[section::SYLLABLE_POOL].length
            || sections[section::CODE_POOL].count != sections[section::CODE_POOL].length
            || sections[section::CODE_POOL].length != self.code_pool_len
            || sections[section::TEXT_POOL].count != sections[section::TEXT_POOL].length
            || sections[section::SPELLING_LABELS].length % 2 != 0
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

    pub(crate) fn validate_offsets_and_rows(&self, bytes: &[u8]) -> Result<(), YivacyError> {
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

        let text_pool = self.section_bytes(bytes, section::TEXT_POOL);
        let syllable_pool = self.section_bytes(bytes, section::SYLLABLE_POOL);
        for row in 0..self.candidate_count {
            let start = self.u32_at(bytes, section::ROW_TEXT_OFFSETS, row) as usize;
            let end = self.u32_at(bytes, section::ROW_TEXT_OFFSETS, row + 1) as usize;
            if start == end || std::str::from_utf8(&text_pool[start..end]).is_err() {
                return Err(corrupt());
            }
            if self.i32_at(bytes, section::ROW_WEIGHTS, row) < 0 {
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
                if syllable_pool[prev_start..start] >= syllable_pool[start..end] {
                    return Err(corrupt());
                }
            }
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

        for key in 0..self.key_count {
            let start = self.u32_at(bytes, section::KEY_ROW_OFFSETS, key) as usize;
            let end = self.u32_at(bytes, section::KEY_ROW_OFFSETS, key + 1) as usize;
            if start == end {
                return Err(corrupt());
            }
            let max_weight = self.i32_at(bytes, section::KEY_MAX_WEIGHTS, key);
            if max_weight != self.i32_at(bytes, section::ROW_WEIGHTS, start) {
                return Err(corrupt());
            }
            let mut previous_text: Option<&[u8]> = None;
            let mut previous_weight = i32::MAX;
            for row in start..end {
                let text_start = self.u32_at(bytes, section::ROW_TEXT_OFFSETS, row) as usize;
                let text_end = self.u32_at(bytes, section::ROW_TEXT_OFFSETS, row + 1) as usize;
                let text = &text_pool[text_start..text_end];
                let weight = self.i32_at(bytes, section::ROW_WEIGHTS, row);
                if weight > previous_weight
                    || (weight == previous_weight
                        && previous_text.is_some_and(|previous| previous >= text))
                {
                    return Err(corrupt());
                }
                previous_text = Some(text);
                previous_weight = weight;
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

        self.validate_code_order(bytes)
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
        for node in 0..self.spelling_node_count {
            let child_start = self.node_child_start(bytes, node);
            let child_count = self.node_child_count(bytes, node);
            if child_start
                .checked_add(child_count)
                .is_none_or(|end| end > self.spelling_node_count)
            {
                return Err(corrupt());
            }
            let label_start = self.node_label_start(bytes, node);
            let label_len = self.node_label_len(bytes, node);
            if label_start
                .checked_add(label_len)
                .is_none_or(|end| end > label_count)
            {
                return Err(corrupt());
            }
            for offset in 0..label_len {
                if self.u16_at(bytes, section::SPELLING_LABELS, label_start + offset) as usize
                    >= self.syllable_count
                {
                    return Err(corrupt());
                }
            }
            let terminal = self.node_terminal(bytes, node);
            if terminal != EMPTY_ID {
                let slot = reading_terminals
                    .get_mut(terminal as usize)
                    .ok_or_else(corrupt)?;
                if *slot {
                    return Err(corrupt());
                }
                *slot = true;
            }
            if (self.node_logical_id(bytes, node) as usize) < label_len.saturating_sub(1) {
                return Err(corrupt());
            }
            let mut previous_symbol = None;
            for child in child_start..child_start + child_count {
                if self.node_label_len(bytes, child) == 0 {
                    return Err(corrupt());
                }
                let symbol = self.trie_symbol(bytes, child, 0);
                if symbol as usize >= self.syllable_count
                    || previous_symbol.is_some_and(|previous| previous >= symbol)
                {
                    return Err(corrupt());
                }
                previous_symbol = Some(symbol);
            }
        }
        if reading_terminals.iter().any(|seen| !seen) {
            return Err(corrupt());
        }
        self.validate_trie_weights(bytes)
    }

    fn validate_trie_weights(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        let mut maximum = 0i32;
        for key in 0..self.reading_count {
            maximum = maximum.max(self.i32_at(bytes, section::KEY_MAX_WEIGHTS, key));
        }
        if self.node_max_weight(bytes, 0) != maximum {
            return Err(corrupt());
        }
        for node in 0..self.spelling_node_count {
            let weight = self.node_max_weight(bytes, node);
            let terminal = self.node_terminal(bytes, node);
            if terminal != EMPTY_ID
                && weight < self.i32_at(bytes, section::KEY_MAX_WEIGHTS, terminal as usize)
            {
                return Err(corrupt());
            }
            let child_start = self.node_child_start(bytes, node);
            let child_count = self.node_child_count(bytes, node);
            for child in child_start..child_start + child_count {
                if weight < self.node_max_weight(bytes, child) {
                    return Err(corrupt());
                }
            }
        }
        Ok(())
    }

    fn trie_symbol(&self, bytes: &[u8], node: usize, label_offset: usize) -> u16 {
        let label_start = self.node_label_start(bytes, node);
        self.u16_at(bytes, section::SPELLING_LABELS, label_start + label_offset)
    }
}
