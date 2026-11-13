//! On-disk constants, trie node field offsets, and little-endian field access.
//!
//! An image is the 4-byte magic, a fixed-order directory of 14 section
//! lengths (`u32` each), zero padding up to an 8-byte boundary, and the section
//! payloads. Nothing else is stored: section offsets follow from the lengths
//! and the 8-byte alignment of every payload, and every count follows from a
//! section length and its item width. The header size and section count are
//! compile-time properties of this module, so a reader that disagrees with the
//! writer about either one is rejected instead of silently misreading the
//! image.

use super::*;

pub(crate) const MAGIC: &[u8; 4] = b"YVDI";
pub(crate) const HEADER_SIZE: usize = MAGIC.len();
pub(crate) const SECTION_ENTRY_SIZE: usize = 4;
pub(crate) const NODE_SIZE: usize = 16;

/// Field offsets inside one fixed-size spelling-trie node.
///
/// Compilation writes these fields and parsing reads them back, so a field that
/// moves on one side only would produce an image the other side cannot load.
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
/// First payload byte: the magic plus the section directory, rounded up to the
/// next 8-byte boundary. The compiler writes zeros in the padding.
pub(crate) const DATA_START: usize =
    align_to_eight(HEADER_SIZE + SECTION_COUNT * SECTION_ENTRY_SIZE);

/// Accumulates the weight aggregate the weight model reads.
///
/// Validation builds it while checking rows, so the aggregate is derived from
/// the rows themselves.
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

/// Section positions inside the directory, in write and read order.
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

/// A `u32` offset table and the section whose items it partitions.
///
/// Entry `i` and entry `i + 1` bound item group `i`, so a table holds one more
/// entry than it has groups and its last entry equals the item count.
#[derive(Clone, Copy)]
pub(crate) struct Table {
    pub offsets: usize,
    pub items: usize,
    pub item_width: usize,
}

/// The five offset tables of an image.
pub(crate) mod table {
    use super::{section, Table};

    /// Rows of each key.
    pub const KEY_ROWS: Table = Table {
        offsets: section::KEY_ROW_OFFSETS,
        items: section::ROW_WEIGHTS,
        item_width: 4,
    };
    /// Syllable ids of each reading key.
    pub const KEY_SYLLABLES: Table = Table {
        offsets: section::KEY_SYLLABLE_OFFSETS,
        items: section::KEY_SYLLABLE_IDS,
        item_width: 2,
    };
    /// Text of each syllable.
    pub const SYLLABLES: Table = Table {
        offsets: section::SYLLABLE_OFFSETS,
        items: section::SYLLABLE_POOL,
        item_width: 1,
    };
    /// Code of each key.
    pub const KEY_CODES: Table = Table {
        offsets: section::KEY_CODE_OFFSETS,
        items: section::CODE_POOL,
        item_width: 1,
    };
    /// Text of each row.
    pub const ROW_TEXTS: Table = Table {
        offsets: section::ROW_TEXT_OFFSETS,
        items: section::TEXT_POOL,
        item_width: 1,
    };
}

pub(crate) fn corrupt() -> YivacyError {
    YivacyError::new(ErrorCode::CorruptPack)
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

/// Reads a little-endian `u24` from bytes that validation already bounded.
pub(crate) fn le_u24(bytes: &[u8], offset: usize) -> u32 {
    u32::from(bytes[offset])
        | (u32::from(bytes[offset + 1]) << 8)
        | (u32::from(bytes[offset + 2]) << 16)
}

pub(crate) const fn align_to_eight(value: usize) -> usize {
    value.saturating_add(7) & !7
}

/// Returns the number of leading positions in `0..len` for which `before`
/// holds, assuming it holds for a prefix and fails for the rest.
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
