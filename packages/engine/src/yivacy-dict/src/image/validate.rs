//! Full-image validation of offsets, references, rows and the spelling trie.

use super::*;

impl ImageLayout {
    /// Checks the section lengths that are not definitional.
    ///
    /// Counts derive from section lengths, so only the sections tied to a
    /// count derived from another section can disagree.
    pub(crate) fn validate_section_shapes(&self) -> Result<(), YivacyError> {
        self.expect_length(section::KEY_ROW_OFFSETS, self.key_count + 1, 4)?;
        self.expect_length(section::KEY_CODE_OFFSETS, self.key_count + 1, 4)?;
        self.expect_length(section::ROW_TEXT_OFFSETS, self.candidate_count + 1, 4)?;
        self.expect_length(section::SPELLING_LOGICAL_IDS, self.spelling_node_count, 3)?;
        if self.sections[section::KEY_SYLLABLE_IDS].length % 2 != 0
            || self.sections[section::SPELLING_LABELS].length % 2 != 0
        {
            return Err(corrupt());
        }
        Ok(())
    }

    fn expect_length(&self, index: usize, count: usize, width: usize) -> Result<(), YivacyError> {
        if self.sections[index].length != count.checked_mul(width).ok_or_else(corrupt)? {
            return Err(corrupt());
        }
        Ok(())
    }

    /// Validates offsets, rows, keys and code order, and records the weight
    /// aggregate. Returns the character length of every row.
    pub(crate) fn validate_offsets_and_rows(
        &mut self,
        bytes: &[u8],
    ) -> Result<Vec<u16>, YivacyError> {
        for table in [
            table::KEY_ROWS,
            table::KEY_SYLLABLES,
            table::SYLLABLES,
            table::KEY_CODES,
            table::ROW_TEXTS,
        ] {
            self.validate_table(bytes, table)?;
        }
        let row_lengths = self.validate_rows_and_syllables(bytes)?;
        self.validate_key_rows(bytes)?;
        self.validate_code_order(bytes)?;
        Ok(row_lengths)
    }

    /// Checks that an offset table starts at zero, never decreases, and ends
    /// exactly at the item count of the section it partitions.
    fn validate_table(&self, bytes: &[u8], table: Table) -> Result<(), YivacyError> {
        let entries = self.item_count(table.offsets, 4);
        let limit = self.item_count(table.items, table.item_width);
        if entries == 0 || self.u32_at(bytes, table.offsets, 0) != 0 {
            return Err(corrupt());
        }
        let mut previous = 0usize;
        for item in 1..entries {
            let current = self.u32_at(bytes, table.offsets, item) as usize;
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

    fn validate_rows_and_syllables(&mut self, bytes: &[u8]) -> Result<Vec<u16>, YivacyError> {
        let mut weights = WeightStats::new();
        let mut row_lengths = Vec::with_capacity(self.candidate_count);
        for row in 0..self.candidate_count {
            let Ok(text) = std::str::from_utf8(self.table_bytes(bytes, table::ROW_TEXTS, row))
            else {
                return Err(corrupt());
            };
            let text_len = text.chars().count();
            if !(1..=yivacy_types::MAX_ENTRY_CHARS).contains(&text_len) {
                return Err(corrupt());
            }
            row_lengths.push(u16::try_from(text_len).map_err(|_| corrupt())?);
            let weight = self.i32_at(bytes, section::ROW_WEIGHTS, row);
            if weight < 0 {
                return Err(corrupt());
            }
            weights.add(weight);
        }
        for syllable in 0..self.syllable_count {
            let current = self.table_bytes(bytes, table::SYLLABLES, syllable);
            let text = std::str::from_utf8(current).map_err(|_| corrupt())?;
            if !is_pinyin_syllable(text) {
                return Err(corrupt());
            }
            if syllable > 0 && self.table_bytes(bytes, table::SYLLABLES, syllable - 1) >= current {
                return Err(corrupt());
            }
        }
        self.total_weight = weights.total();
        self.minimum_positive_weight = weights.minimum_positive();
        self.zero_weight_count = weights.zero_count();
        Ok(row_lengths)
    }

    fn validate_key_rows(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        for key in 0..self.key_count {
            let rows = self.table_range(bytes, table::KEY_ROWS, key);
            if rows.is_empty() {
                return Err(corrupt());
            }
            let mut previous: Option<(i32, &[u8])> = None;
            for row in rows {
                let text = self.table_bytes(bytes, table::ROW_TEXTS, row);
                let weight = self.i32_at(bytes, section::ROW_WEIGHTS, row);
                if previous.is_some_and(|previous| row_order((weight, text), previous).is_le()) {
                    return Err(corrupt());
                }
                previous = Some((weight, text));
            }

            let code = std::str::from_utf8(self.table_bytes(bytes, table::KEY_CODES, key))
                .map_err(|_| corrupt())?;
            if code.is_empty() {
                return Err(corrupt());
            }
            if key < self.reading_count {
                let syllables = self.table_range(bytes, table::KEY_SYLLABLES, key);
                if syllables.is_empty() {
                    return Err(corrupt());
                }
                let mut remaining = code;
                for position in syllables {
                    let syllable_id =
                        self.u16_at(bytes, section::KEY_SYLLABLE_IDS, position) as usize;
                    if syllable_id >= self.syllable_count {
                        return Err(corrupt());
                    }
                    let syllable = self.table_bytes(bytes, table::SYLLABLES, syllable_id);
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
                    != self.item_count(section::KEY_SYLLABLE_IDS, 2)
                {
                    return Err(corrupt());
                }
            }
        }
        Ok(())
    }

    fn validate_code_order(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        let mut seen = vec![false; self.key_count];
        let mut previous: Option<(u32, &[u8])> = None;
        for position in 0..self.key_count {
            let key = self.key_id_by_code(bytes, position);
            if key as usize >= self.key_count || seen[key as usize] {
                return Err(corrupt());
            }
            seen[key as usize] = true;
            let current_code = self.table_bytes(bytes, table::KEY_CODES, key as usize);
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

    pub(crate) fn validate_trie(&self, bytes: &[u8]) -> Result<(), YivacyError> {
        if self.spelling_node_count == 0 {
            return Err(corrupt());
        }
        let label_count = self.item_count(section::SPELLING_LABELS, 2);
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
