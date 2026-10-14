//! Read-only support for Rime Octagram `.gram` files.
//!
//! Octagram scores are collocation ranking values. They are not conditional
//! probabilities and should only be used as a bounded candidate reranker.

use std::fs::File;
use std::path::Path;

use memmap2::{Mmap, MmapOptions};
use yivacy_types::{ErrorCode, YivacyError};

const FORMAT: &[u8] = b"Rime::Grammar/1.0";
const FORMAT_FIELD_SIZE: usize = 32;
const METADATA_SIZE: usize = FORMAT_FIELD_SIZE + 4 + 4 + 4;
const ARRAY_SIZE_OFFSET: usize = FORMAT_FIELD_SIZE + 4;
const ARRAY_POINTER_OFFSET: usize = FORMAT_FIELD_SIZE + 4 + 4;
const DARTS_UNIT_SIZE: usize = 4;
const DARTS_MAX_RESULTS: usize = 8;
const MAX_ENCODED_UNICODE: usize = 8;
const COLLOCATION_MAX_LENGTH: usize = 4;
const MAX_CONTEXT_CHARS: usize = if MAX_ENCODED_UNICODE < COLLOCATION_MAX_LENGTH - 1 {
    MAX_ENCODED_UNICODE
} else {
    COLLOCATION_MAX_LENGTH - 1
};
const COLLOCATION_MIN_LENGTH: usize = 3;
const COLLOCATION_PENALTY: f64 = -12.0;
const NON_COLLOCATION_PENALTY: f64 = -12.0;
const WEAK_COLLOCATION_PENALTY: f64 = -24.0;
const REAR_PENALTY: f64 = -18.0;
const STORED_VALUE_SCALE: f64 = 10_000.0;

/// A validated Rime `Rime::Grammar/1.0` image backed by a read-only mmap.
///
/// The mapping remains alive for the lifetime of this value. Every Darts unit
/// access is range checked so malformed offsets cannot escape the mapped array.
pub struct OctagramModel {
    mapping: Mmap,
    array_offset: usize,
    array_units: usize,
}

impl std::fmt::Debug for OctagramModel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OctagramModel")
            .field("array_units", &self.array_units)
            .finish_non_exhaustive()
    }
}

impl OctagramModel {
    /// Opens and validates an Octagram grammar file using a read-only mapping.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, YivacyError> {
        let file = File::open(path).map_err(|_| YivacyError::new(ErrorCode::Io))?;
        let mapping = unsafe { MmapOptions::new().map(&file) }
            .map_err(|_| YivacyError::new(ErrorCode::Io))?;
        let (array_offset, array_units) = parse_metadata(&mapping)?;
        Ok(Self {
            mapping,
            array_offset,
            array_units,
        })
    }

    /// Returns the Octagram collocation score for a context and candidate word.
    ///
    /// Scores use upstream Octagram units: stored values are divided by 10000,
    /// then the collocation, weak-collocation, non-collocation, or rear penalty
    /// is added. The highest applicable score is returned.
    pub fn score(&self, context: &str, word: &str, is_rear: bool) -> f64 {
        if context.is_empty() {
            return NON_COLLOCATION_PENALTY;
        }

        let context_suffix: String = context
            .chars()
            .rev()
            .take(MAX_CONTEXT_CHARS)
            .collect::<String>()
            .chars()
            .rev()
            .collect();
        let context_query = encode_unicode(&context_suffix);
        let context_boundaries = encoded_boundaries(&context_query).unwrap_or_default();
        let context_length = context_boundaries.len().saturating_sub(1);

        let word_length = word.chars().count();
        let word_prefix: String = word.chars().take(MAX_CONTEXT_CHARS).collect();
        let word_query = encode_unicode(&word_prefix);
        let word_query_length = word_prefix.chars().count();

        let mut result = NON_COLLOCATION_PENALTY;
        if context_length > 0 {
            for (start_index, &context_start) in
                context_boundaries.iter().take(context_length).enumerate()
            {
                let suffix_length = context_length - start_index;
                let context_bytes = &context_query[context_start..];
                let matches =
                    self.common_prefix_search(context_bytes, &word_query, DARTS_MAX_RESULTS);
                for (value, matched_bytes) in matches {
                    let Some(matched_length) = encoded_unicode_length(&word_query[..matched_bytes])
                    else {
                        continue;
                    };
                    let matches_whole_query = start_index == 0 && matched_bytes == word_query.len();
                    let penalty = if suffix_length.saturating_add(matched_length)
                        >= COLLOCATION_MIN_LENGTH
                        || matches_whole_query
                    {
                        COLLOCATION_PENALTY
                    } else {
                        WEAK_COLLOCATION_PENALTY
                    };
                    result = result.max(value as f64 / STORED_VALUE_SCALE + penalty);
                }
            }
        }

        if is_rear && word_query_length == word_length {
            if let Some((value, _)) = self
                .common_prefix_search(&word_query, b"$", 1)
                .first()
                .copied()
            {
                // Darts common-prefix results are ordered from shortest to longest.
                // The rear query is one encoded character (`$`), so its first
                // result is the exact word-plus-sentence-marker entry.
                result = result.max(value as f64 / STORED_VALUE_SCALE + REAR_PENALTY);
            }
        }
        result
    }

    fn unit(&self, index: u32) -> Option<u32> {
        let index = usize::try_from(index).ok()?;
        if index >= self.array_units {
            return None;
        }
        let start = self
            .array_offset
            .checked_add(index.checked_mul(DARTS_UNIT_SIZE)?)?;
        let end = start.checked_add(DARTS_UNIT_SIZE)?;
        let raw: [u8; DARTS_UNIT_SIZE] = self.mapping.get(start..end)?.try_into().ok()?;
        Some(u32::from_le_bytes(raw))
    }

    fn common_prefix_search(
        &self,
        prefix: &[u8],
        query: &[u8],
        max_results: usize,
    ) -> Vec<(u32, usize)> {
        let mut node = 0u32;
        for &byte in prefix {
            let Some(unit) = self.unit(node) else {
                return Vec::new();
            };
            let next = node ^ darts_offset(unit) ^ u32::from(byte);
            let Some(next_unit) = self.unit(next) else {
                return Vec::new();
            };
            if darts_label(next_unit) != u32::from(byte) {
                return Vec::new();
            }
            node = next;
        }

        let Some(unit) = self.unit(node) else {
            return Vec::new();
        };
        let mut node = node ^ darts_offset(unit);
        let mut results = Vec::new();
        for (index, &byte) in query.iter().enumerate() {
            let target = node ^ u32::from(byte);
            let Some(unit) = self.unit(target) else {
                break;
            };
            if darts_label(unit) != u32::from(byte) {
                break;
            }
            node = target ^ darts_offset(unit);
            if darts_has_leaf(unit) {
                if let Some(leaf) = self.unit(node) {
                    if results.len() < max_results {
                        results.push((darts_value(leaf), index + 1));
                    }
                }
            }
        }
        results
    }
}

/// Validates an Octagram grammar file without retaining its mapping.
pub fn validate_octagram_file(path: impl AsRef<Path>) -> Result<(), YivacyError> {
    OctagramModel::open(path).map(|_| ())
}

fn parse_metadata(bytes: &[u8]) -> Result<(usize, usize), YivacyError> {
    if bytes.len() < METADATA_SIZE {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }

    let format_field = bytes
        .get(..FORMAT_FIELD_SIZE)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    let nul = format_field
        .iter()
        .position(|byte| *byte == 0)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    let format = &format_field[..nul];
    if format != FORMAT {
        return Err(YivacyError::new(ErrorCode::UnsupportedPack));
    }
    if format_field[nul + 1..].iter().any(|byte| *byte != 0) {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }

    let array_units = read_u32(bytes, ARRAY_SIZE_OFFSET)? as usize;
    if array_units == 0 {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let relative_offset = i32::from_le_bytes(
        bytes
            .get(ARRAY_POINTER_OFFSET..ARRAY_POINTER_OFFSET + 4)
            .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?
            .try_into()
            .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?,
    );
    if relative_offset == 0 {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let target = i64::try_from(ARRAY_POINTER_OFFSET)
        .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?
        .checked_add(i64::from(relative_offset))
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    let array_offset =
        usize::try_from(target).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
    let array_bytes = array_units
        .checked_mul(DARTS_UNIT_SIZE)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    let array_end = array_offset
        .checked_add(array_bytes)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    if array_offset < METADATA_SIZE
        || array_offset % DARTS_UNIT_SIZE != 0
        || array_end > bytes.len()
    {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    validate_darts_root(bytes, array_offset, array_units)?;
    Ok((array_offset, array_units))
}

fn validate_darts_root(
    bytes: &[u8],
    array_offset: usize,
    array_units: usize,
) -> Result<(), YivacyError> {
    let root = read_array_unit(bytes, array_offset, 0, array_units)?;
    if darts_label(root) != 0 || darts_has_leaf(root) {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }

    let offset = darts_offset(root);
    let has_child = (1u32..=u32::from(u8::MAX)).any(|label| {
        let index = offset ^ label;
        let Ok(index) = usize::try_from(index) else {
            return false;
        };
        read_array_unit(bytes, array_offset, index, array_units)
            .is_ok_and(|unit| darts_label(unit) == label)
    });
    if !has_child {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    Ok(())
}

fn read_array_unit(
    bytes: &[u8],
    array_offset: usize,
    index: usize,
    array_units: usize,
) -> Result<u32, YivacyError> {
    if index >= array_units {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let start = array_offset
        .checked_add(
            index
                .checked_mul(DARTS_UNIT_SIZE)
                .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?,
        )
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    read_u32(bytes, start)
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, YivacyError> {
    let value: [u8; 4] = bytes
        .get(
            offset
                ..offset
                    .checked_add(4)
                    .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?,
        )
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?
        .try_into()
        .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
    Ok(u32::from_le_bytes(value))
}

fn darts_offset(unit: u32) -> u32 {
    let offset = unit >> 10;
    if unit & (1 << 9) != 0 {
        offset << 8
    } else {
        offset
    }
}

fn darts_label(unit: u32) -> u32 {
    unit & ((1 << 31) | 0xff)
}

fn darts_has_leaf(unit: u32) -> bool {
    unit & (1 << 8) != 0
}

fn darts_value(unit: u32) -> u32 {
    unit & ((1 << 31) - 1)
}

fn encoded_boundaries(encoded: &[u8]) -> Option<Vec<usize>> {
    let mut boundaries = Vec::with_capacity(encoded.len().saturating_add(1));
    let mut position = 0;
    while position < encoded.len() {
        boundaries.push(position);
        let length = encoded_character_bytes(encoded[position]);
        let next = position.checked_add(length)?;
        if next > encoded.len() {
            return None;
        }
        position = next;
    }
    boundaries.push(encoded.len());
    Some(boundaries)
}

fn encoded_unicode_length(encoded: &[u8]) -> Option<usize> {
    let boundaries = encoded_boundaries(encoded)?;
    Some(boundaries.len().saturating_sub(1))
}

fn encoded_character_bytes(first: u8) -> usize {
    if first & 0x80 == 0 {
        1
    } else if first & 0xf0 == 0xe0 {
        usize::from(first & 0x0f) + 1
    } else {
        2
    }
}

pub(super) fn encode_unicode(text: &str) -> Vec<u8> {
    let mut encoded = Vec::with_capacity(text.len().saturating_mul(2));
    for character in text.chars() {
        let mut codepoint = character as u32;
        if codepoint < 0x80 {
            encoded.push(if codepoint == 0 {
                0xe0
            } else {
                codepoint as u8
            });
        } else if (0x4000..0xa000).contains(&codepoint) {
            if codepoint & 0xff == 0 {
                encoded.push(0xe1);
                encoded.push(((codepoint >> 8) + 0x40) as u8);
            } else {
                encoded.push(((codepoint >> 8) + 0x40) as u8);
                encoded.push((codepoint & 0xff) as u8);
            }
        } else {
            let mut bits = 32i32;
            while bits > 0 && codepoint & 0xfe00_0000 == 0 {
                bits -= 7;
                codepoint <<= 7;
            }
            let bytes_to_encode = ((bits + 6) / 7) as usize;
            encoded.push(0xe0 | bytes_to_encode as u8);
            for _ in 0..bytes_to_encode {
                encoded.push(((codepoint >> 25) as u8 & 0x7f) | 0x80);
                codepoint <<= 7;
            }
        }
    }
    encoded
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(octagram);
}
