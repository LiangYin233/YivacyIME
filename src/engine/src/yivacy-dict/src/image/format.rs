//! On-disk constants, checksums and little-endian field reads.

use super::*;

pub(crate) const MAGIC: &[u8; 4] = b"YDI1";
pub(crate) const VERSION: u16 = 1;
pub(crate) const HEADER_SIZE: usize = 64;
pub(crate) const SECTION_ENTRY_SIZE: usize = 20;
pub(crate) const NODE_SIZE: usize = 16;
pub(crate) const U24_MAX: usize = 0x00ff_ffff;
pub(crate) const EMPTY_ID: u32 = 0x00ff_ffff;
pub(crate) const SECTION_COUNT: usize = 15;

pub(crate) mod section {
    pub const KEY_ROW_OFFSETS: usize = 0;
    pub const KEY_MAX_WEIGHTS: usize = 1;
    pub const KEY_SYLLABLE_OFFSETS: usize = 2;
    pub const KEY_SYLLABLE_IDS: usize = 3;
    pub const SYLLABLE_OFFSETS: usize = 4;
    pub const SYLLABLE_POOL: usize = 5;
    pub const KEY_CODE_OFFSETS: usize = 6;
    pub const CODE_POOL: usize = 7;
    pub const KEY_IDS_BY_CODE: usize = 8;
    pub const ROW_TEXT_OFFSETS: usize = 9;
    pub const TEXT_POOL: usize = 10;
    pub const ROW_WEIGHTS: usize = 11;
    pub const SPELLING_NODES: usize = 12;
    pub const SPELLING_LABELS: usize = 13;
    pub const SPELLING_LOGICAL_IDS: usize = 14;
}

pub(crate) const SECTION_NAMES: [&str; SECTION_COUNT] = [
    "key_row_offsets",
    "key_max_weights",
    "key_syllable_offsets",
    "key_syllable_ids",
    "syllable_offsets",
    "syllable_pool",
    "key_code_offsets",
    "code_pool",
    "key_ids_by_code",
    "row_text_offsets",
    "text_pool",
    "row_weights",
    "spelling_nodes",
    "spelling_labels",
    "spelling_logical_ids",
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
