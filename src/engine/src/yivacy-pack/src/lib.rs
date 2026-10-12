//! Minimal versioned YVP container and defensive section validation.
//!
//! M0 writes one `Entries` JSONL section. The fixed-size header, section table,
//! little-endian offsets, required-section flag, and per-section checksum follow
//! the stable container contract documented for the first implementation milestone.

use yivacy_dict::MemoryDictionary;
use yivacy_types::{ErrorCode, YivacyError};

/// Current minimal YVP container version.
pub const FORMAT_VERSION: u16 = 1;
const HEADER_SIZE: usize = 64;
const SECTION_TABLE_ENTRY_SIZE: usize = 36;
const SECTION_KIND_ENTRIES: u16 = 3;
const SECTION_VERSION: u16 = 1;
const SECTION_FLAG_REQUIRED: u32 = 1;
const KNOWN_HEADER_FLAGS: u32 = 0;
const MAGIC: &[u8; 4] = b"YVP1";
const DEFAULT_PROFILE_ID: &str = "pinyin";

#[derive(Clone, Copy, Debug)]
struct Section {
    kind: u16,
    version: u16,
    offset: usize,
    length: usize,
    item_count: usize,
    checksum: u32,
    flags: u32,
}

/// Builds a deterministic M0 YVP pack with one required entries section.
pub fn encode(dictionary: &MemoryDictionary) -> Vec<u8> {
    encode_for_profile(DEFAULT_PROFILE_ID, dictionary)
}

/// Builds a deterministic YVP pack tagged with one validated profile id.
pub fn encode_for_profile(profile_id: &str, dictionary: &MemoryDictionary) -> Vec<u8> {
    encode_for_profile_with_manifest(profile_id, [0; 32], dictionary)
}

/// Builds a deterministic YVP pack carrying the SHA-256 of its source manifest.
/// A zero hash is reserved for self-contained development fixtures.
pub fn encode_for_profile_with_manifest(
    profile_id: &str,
    source_manifest_hash: [u8; 32],
    dictionary: &MemoryDictionary,
) -> Vec<u8> {
    let payload = dictionary.to_jsonl().into_bytes();
    let payload_length = u64::try_from(payload.len()).expect("a Rust allocation fits in u64");
    let item_count =
        u64::try_from(dictionary.candidate_count()).expect("candidate count fits in u64");
    let table_end = HEADER_SIZE + SECTION_TABLE_ENTRY_SIZE;
    let payload_offset = align_to_eight(table_end);
    let checksum = crc32fast::hash(&payload);
    let mut output = Vec::with_capacity(payload_offset.saturating_add(payload.len()));

    // Fixed 64-byte YVP header.
    output.extend_from_slice(MAGIC);
    output.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    output.extend_from_slice(&(HEADER_SIZE as u16).to_le_bytes());
    output.extend_from_slice(&KNOWN_HEADER_FLAGS.to_le_bytes());
    output.extend_from_slice(&profile_id_hash(profile_id).to_le_bytes());
    output.extend_from_slice(&source_manifest_hash);
    output.extend_from_slice(&1u16.to_le_bytes()); // section count
    output.extend_from_slice(&[0u8; 10]); // reserved
    debug_assert_eq!(output.len(), HEADER_SIZE);

    // One 36-byte section-table entry: kind, version, offset, length, item count, CRC, flags.
    output.extend_from_slice(&SECTION_KIND_ENTRIES.to_le_bytes());
    output.extend_from_slice(&SECTION_VERSION.to_le_bytes());
    output.extend_from_slice(
        &u64::try_from(payload_offset)
            .expect("pack offset fits in u64")
            .to_le_bytes(),
    );
    output.extend_from_slice(&payload_length.to_le_bytes());
    output.extend_from_slice(&item_count.to_le_bytes());
    output.extend_from_slice(&checksum.to_le_bytes());
    output.extend_from_slice(&SECTION_FLAG_REQUIRED.to_le_bytes());
    debug_assert_eq!(output.len(), table_end);

    // Section payloads begin on 8-byte boundaries. Padding is always zero.
    output.resize(payload_offset, 0);
    output.extend_from_slice(&payload);
    output
}

/// Opens and validates a memory pack before decoding dictionary entries.
pub fn decode(bytes: &[u8]) -> Result<MemoryDictionary, YivacyError> {
    decode_for_profile(DEFAULT_PROFILE_ID, bytes)
}

/// Validates and decodes a pack whose profile tag must match `profile_id`.
pub fn decode_for_profile(profile_id: &str, bytes: &[u8]) -> Result<MemoryDictionary, YivacyError> {
    decode_for_profile_with_manifest(profile_id, None, bytes)
}

/// Validates a pack and, when supplied, its exact source manifest hash.
pub fn decode_for_profile_with_manifest(
    profile_id: &str,
    expected_manifest_hash: Option<[u8; 32]>,
    bytes: &[u8],
) -> Result<MemoryDictionary, YivacyError> {
    if bytes.len() < HEADER_SIZE || bytes.get(..4) != Some(MAGIC.as_slice()) {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let version = read_u16(bytes, 4)?;
    let header_size = usize::from(read_u16(bytes, 6)?);
    if version != FORMAT_VERSION || header_size != HEADER_SIZE {
        return Err(YivacyError::new(ErrorCode::UnsupportedPack));
    }
    let flags = read_u32(bytes, 8)?;
    if flags & !KNOWN_HEADER_FLAGS != 0 || read_u64(bytes, 12)? != profile_id_hash(profile_id) {
        return Err(YivacyError::new(ErrorCode::UnsupportedPack));
    }
    let embedded_manifest_hash: [u8; 32] = bytes
        .get(20..52)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?
        .try_into()
        .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
    if expected_manifest_hash.is_some_and(|expected| expected != embedded_manifest_hash)
        || bytes.get(54..64) != Some(&[0u8; 10])
    {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let section_count = usize::from(read_u16(bytes, 52)?);
    if section_count == 0 || section_count > 64 {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let table_length = section_count
        .checked_mul(SECTION_TABLE_ENTRY_SIZE)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    let table_end = header_size
        .checked_add(table_length)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    if table_end > bytes.len() {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let minimum_payload_offset = align_to_eight(table_end);
    let mut sections = Vec::with_capacity(section_count);
    for index in 0..section_count {
        let entry_offset = header_size
            .checked_add(
                index
                    .checked_mul(SECTION_TABLE_ENTRY_SIZE)
                    .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?,
            )
            .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
        let kind = read_u16(bytes, entry_offset)?;
        let section_version = read_u16(bytes, entry_offset + 2)?;
        let offset = usize::try_from(read_u64(bytes, entry_offset + 4)?)
            .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
        let length = usize::try_from(read_u64(bytes, entry_offset + 12)?)
            .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
        let item_count = usize::try_from(read_u64(bytes, entry_offset + 20)?)
            .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
        let checksum = read_u32(bytes, entry_offset + 28)?;
        let section_flags = read_u32(bytes, entry_offset + 32)?;
        let end = offset
            .checked_add(length)
            .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
        if offset < minimum_payload_offset || offset % 8 != 0 || end > bytes.len() {
            return Err(YivacyError::new(ErrorCode::CorruptPack));
        }
        if sections.iter().any(|existing: &Section| {
            let existing_end = existing.offset.saturating_add(existing.length);
            offset < existing_end && existing.offset < end
        }) {
            return Err(YivacyError::new(ErrorCode::CorruptPack));
        }
        if section_flags & !SECTION_FLAG_REQUIRED != 0 {
            return Err(YivacyError::new(ErrorCode::UnsupportedPack));
        }
        sections.push(Section {
            kind,
            version: section_version,
            offset,
            length,
            item_count,
            checksum,
            flags: section_flags,
        });
    }

    let entries: Vec<&Section> = sections
        .iter()
        .filter(|section| section.kind == SECTION_KIND_ENTRIES)
        .collect();
    if entries.len() != 1 {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let entries = entries[0];
    if entries.version != SECTION_VERSION {
        return Err(YivacyError::new(ErrorCode::UnsupportedPack));
    }
    for section in &sections {
        if section.kind != SECTION_KIND_ENTRIES && section.flags & SECTION_FLAG_REQUIRED != 0 {
            return Err(YivacyError::new(ErrorCode::UnsupportedPack));
        }
    }

    let payload_end = entries
        .offset
        .checked_add(entries.length)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    let last_section_end = sections
        .iter()
        .map(|section| section.offset.saturating_add(section.length))
        .max()
        .unwrap_or(minimum_payload_offset);
    if last_section_end != bytes.len()
        || crc32fast::hash(&bytes[entries.offset..payload_end]) != entries.checksum
    {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let payload = &bytes[entries.offset..payload_end];
    let payload_text =
        std::str::from_utf8(payload).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
    let dictionary = MemoryDictionary::from_jsonl(payload_text)?;
    if dictionary.candidate_count() != entries.item_count {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    Ok(dictionary)
}

/// Opens a pack file through a read-only memory map and validates every section
/// before returning its dictionary snapshot.
pub fn load_file(path: &std::path::Path) -> Result<MemoryDictionary, YivacyError> {
    load_file_for_profile(DEFAULT_PROFILE_ID, path)
}

/// Opens and validates a mapped pack for a specific profile.
pub fn load_file_for_profile(
    profile_id: &str,
    path: &std::path::Path,
) -> Result<MemoryDictionary, YivacyError> {
    load_file_for_profile_with_manifest(profile_id, None, path)
}

/// Opens and validates a mapped pack and optionally checks its source manifest hash.
pub fn load_file_for_profile_with_manifest(
    profile_id: &str,
    expected_manifest_hash: Option<[u8; 32]>,
    path: &std::path::Path,
) -> Result<MemoryDictionary, YivacyError> {
    let file = std::fs::File::open(path).map_err(|_| YivacyError::new(ErrorCode::Io))?;
    let metadata = file
        .metadata()
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    if metadata.len() < HEADER_SIZE as u64 {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    // SAFETY: the file handle remains alive for the map's lifetime and the map
    // is read-only; validation never mutates the mapped bytes.
    let mapped = unsafe {
        memmap2::MmapOptions::new()
            .map(&file)
            .map_err(|_| YivacyError::new(ErrorCode::Io))?
    };
    decode_for_profile_with_manifest(profile_id, expected_manifest_hash, &mapped)
}

/// Loads the first verified pack in priority order, preserving the last error
/// when every candidate is unavailable or corrupt.
pub fn load_with_fallback(paths: &[&std::path::Path]) -> Result<MemoryDictionary, YivacyError> {
    load_with_fallback_for_profile(DEFAULT_PROFILE_ID, paths)
}

/// Loads the first verified pack for a specific profile in priority order.
pub fn load_with_fallback_for_profile(
    profile_id: &str,
    paths: &[&std::path::Path],
) -> Result<MemoryDictionary, YivacyError> {
    let mut last_error = YivacyError::new(ErrorCode::Io);
    for path in paths {
        match load_file_for_profile(profile_id, path) {
            Ok(dictionary) => return Ok(dictionary),
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

fn align_to_eight(value: usize) -> usize {
    value.saturating_add(7) & !7
}

fn profile_id_hash(id: &str) -> u64 {
    id.bytes().fold(0xcbf29ce484222325u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    })
}

fn read_u16(bytes: &[u8], offset: usize) -> Result<u16, YivacyError> {
    let end = offset
        .checked_add(2)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    let raw: [u8; 2] = bytes
        .get(offset..end)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?
        .try_into()
        .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
    Ok(u16::from_le_bytes(raw))
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, YivacyError> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    let raw: [u8; 4] = bytes
        .get(offset..end)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?
        .try_into()
        .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
    Ok(u32::from_le_bytes(raw))
}

fn read_u64(bytes: &[u8], offset: usize) -> Result<u64, YivacyError> {
    let end = offset
        .checked_add(8)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    let raw: [u8; 8] = bytes
        .get(offset..end)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?
        .try_into()
        .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
    Ok(u64::from_le_bytes(raw))
}

#[cfg(test)]
mod tests;
