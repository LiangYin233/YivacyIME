//! On-disk constants, header field offsets, and little-endian field access.

use super::*;

pub(crate) const MAGIC: &[u8; 4] = b"YDI1";
pub(crate) const VERSION: u16 = 1;
pub(crate) const HEADER_SIZE: usize = 48;
pub(crate) const SECTION_ENTRY_SIZE: usize = 16;
pub(crate) const NODE_SIZE: usize = 16;

/// Field offsets inside one fixed-size spelling-trie node.
///
/// Compilation writes these fields and parsing reads them back, so a field that
/// moves on one side only would produce a pack the other side cannot load.
pub(crate) const NODE_CHILD_START_OFFSET: usize = 0;
pub(crate) const NODE_CHILD_COUNT_OFFSET: usize = 3;
/// Byte offset of the label reference inside one spelling-trie node.
pub(crate) const NODE_LABEL_OFFSET: usize = 5;
pub(crate) const NODE_LABEL_LENGTH_OFFSET: usize = 8;
pub(crate) const NODE_TERMINAL_OFFSET: usize = 9;
pub(crate) const NODE_MAX_WEIGHT_OFFSET: usize = 12;
pub(crate) const U24_MAX: usize = 0x00ff_ffff;
pub(crate) const EMPTY_ID: u32 = 0x00ff_ffff;
pub(crate) const SECTION_COUNT: usize = 14;
pub(crate) const DATA_START: usize = HEADER_SIZE + SECTION_COUNT * SECTION_ENTRY_SIZE;

/// Field offsets inside the fixed header.
///
/// Names carry the `_OFFSET` suffix because the value at that offset has a
/// same-named constant in the parent module.
pub(crate) mod header {
    /// Format version, a `u16`.
    pub const VERSION_OFFSET: usize = 4;
    /// Declared header size, a `u16` that must equal [`HEADER_SIZE`](super::HEADER_SIZE).
    pub const SIZE_OFFSET: usize = 6;
    /// Number of section entries, a `u32` that must equal [`SECTION_COUNT`](super::SECTION_COUNT).
    pub const SECTION_COUNT_OFFSET: usize = 8;
    pub const CANDIDATE_COUNT_OFFSET: usize = 12;
    pub const KEY_COUNT_OFFSET: usize = 16;
    pub const READING_COUNT_OFFSET: usize = 20;
    pub const SYLLABLE_COUNT_OFFSET: usize = 24;
    pub const SPELLING_NODE_COUNT_OFFSET: usize = 28;
    /// Total candidate weight, a `u64`.
    pub const TOTAL_WEIGHT_OFFSET: usize = 32;
    pub const MINIMUM_POSITIVE_WEIGHT_OFFSET: usize = 40;
    pub const ZERO_WEIGHT_COUNT_OFFSET: usize = 44;
}

/// Field offsets inside one section directory entry, relative to its start.
pub(crate) mod section_entry {
    /// One-based section identifier, a `u16`.
    pub const ID: usize = 0;
    /// Reserved flags, a `u16` that must be zero.
    pub const FLAGS: usize = 2;
    pub const OFFSET: usize = 4;
    pub const LENGTH: usize = 8;
    pub const COUNT: usize = 12;
}

/// Accumulates the weight aggregate the header records.
///
/// Compilation builds it while writing rows; validation rebuilds it while
/// checking them. Both sides use this type so the aggregate cannot drift.
pub(crate) struct WeightStats {
    total: u64,
    minimum_positive: i32,
    zero_count: usize,
}

impl WeightStats {
    pub(crate) fn new() -> Self {
        Self {
            total: 0,
            minimum_positive: i32::MAX,
            zero_count: 0,
        }
    }

    /// Records one row weight. Non-positive weights count as zero, matching
    /// the canonicalization that turns negative weights into zero.
    pub(crate) fn add(&mut self, weight: i32) {
        if weight > 0 {
            self.total = self.total.saturating_add(weight as u64);
            self.minimum_positive = self.minimum_positive.min(weight);
        } else {
            self.zero_count += 1;
        }
    }

    pub(crate) fn total(&self) -> u64 {
        self.total
    }

    /// Smallest positive weight, or zero when every row weighs nothing.
    pub(crate) fn minimum_positive(&self) -> i32 {
        if self.total == 0 {
            0
        } else {
            self.minimum_positive
        }
    }

    pub(crate) fn zero_count(&self) -> usize {
        self.zero_count
    }
}

/// Total order of the rows inside one key: weight descending, then text ascending.
///
/// Compilation sorts by it and validation rejects any pair that is not
/// strictly ascending, so the rule lives in exactly one place.
pub(crate) fn row_order(left: (i32, &[u8]), right: (i32, &[u8])) -> std::cmp::Ordering {
    right.0.cmp(&left.0).then_with(|| left.1.cmp(right.1))
}

pub(crate) mod section {
    pub const KEY_ROW_OFFSETS: usize = 0;
    pub const KEY_SYLLABLE_OFFSETS: usize = 1;
    pub const KEY_SYLLABLE_IDS: usize = 2;
    pub const SYLLABLE_OFFSETS: usize = 3;
    pub const SYLLABLE_POOL: usize = 4;
    pub const KEY_CODE_OFFSETS: usize = 5;
    pub const CODE_POOL: usize = 6;
    pub const KEY_IDS_BY_CODE: usize = 7;
    pub const ROW_TEXT_OFFSETS: usize = 8;
    pub const TEXT_POOL: usize = 9;
    pub const ROW_WEIGHTS: usize = 10;
    pub const SPELLING_NODES: usize = 11;
    pub const SPELLING_LABELS: usize = 12;
    pub const SPELLING_LOGICAL_IDS: usize = 13;
}

pub(crate) fn corrupt() -> YivacyError {
    YivacyError::new(ErrorCode::CorruptPack)
}

pub(crate) fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, YivacyError> {
    let end = offset.checked_add(2).ok_or_else(corrupt)?;
    let raw: [u8; 2] = bytes
        .get(offset..end)
        .ok_or_else(corrupt)?
        .try_into()
        .map_err(|_| corrupt())?;
    Ok(u16::from_le_bytes(raw))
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

pub(crate) fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, YivacyError> {
    let end = offset.checked_add(8).ok_or_else(corrupt)?;
    let raw: [u8; 8] = bytes
        .get(offset..end)
        .ok_or_else(corrupt)?
        .try_into()
        .map_err(|_| corrupt())?;
    Ok(u64::from_le_bytes(raw))
}

pub(crate) fn read_i32(bytes: &[u8], offset: usize) -> Result<i32, YivacyError> {
    let end = offset.checked_add(4).ok_or_else(corrupt)?;
    let raw: [u8; 4] = bytes
        .get(offset..end)
        .ok_or_else(corrupt)?
        .try_into()
        .map_err(|_| corrupt())?;
    Ok(i32::from_le_bytes(raw))
}

pub(crate) fn read_u24(bytes: &[u8], offset: usize) -> Result<u32, YivacyError> {
    let end = offset.checked_add(3).ok_or_else(corrupt)?;
    let raw = bytes.get(offset..end).ok_or_else(corrupt)?;
    Ok(u32::from(raw[0]) | (u32::from(raw[1]) << 8) | (u32::from(raw[2]) << 16))
}

pub(crate) fn align_to_eight(value: usize) -> usize {
    value.saturating_add(7) & !7
}
