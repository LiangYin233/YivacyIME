//! Full-image validation of offsets, references, tries and indexes.

use super::*;

impl ImageLayout {
    pub(crate) fn validate_section_shapes(&self) -> Result<(), YivacyError> {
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

    pub(crate) fn validate_offsets_and_rows(&self, bytes: &[u8]) -> Result<(), YivacyError> {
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

    pub(crate) fn validate_tries(&self, bytes: &[u8]) -> Result<(), YivacyError> {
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
}
