//! On-disk constants, checksums and little-endian field reads.

use super::*;

pub(crate) const MAGIC: &[u8; 4] = b"YDI1";
pub(crate) const VERSION: u16 = 1;
pub(crate) const HEADER_SIZE: usize = 64;
pub(crate) const SECTION_ENTRY_SIZE: usize = 20;
pub(crate) const NODE_SIZE: usize = 16;
pub(crate) const U24_MAX: usize = 0x00ff_ffff;
pub(crate) const EMPTY_ID: u32 = 0x00ff_ffff;
pub(crate) const SECTION_COUNT: usize = 21;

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

pub(crate) const SECTION_NAMES: [&str; SECTION_COUNT] = [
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
