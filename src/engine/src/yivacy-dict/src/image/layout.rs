//! Image header, section table and the typed reads validated queries use.

use super::*;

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
}

impl ImageLayout {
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
