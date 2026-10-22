//! YVP container validation and read-only image mapping.
//!
//! The outer container keeps source lineage and protects one compiled
//! `yivacy-dict` image. Dictionary columns and query indexes live inside that
//! image; the pack loader validates the envelope and gives the image a
//! range-backed view of the mapped file.

use std::ops::Range;
use std::sync::Arc;
use yivacy_dict::{DictionaryBacking, MemoryDictionary};
use yivacy_types::{ErrorCode, YivacyError};

/// Current full-Pinyin YVP container version.
pub const FORMAT_VERSION: u16 = 1;
const HEADER_SIZE: usize = 64;
const SECTION_TABLE_ENTRY_SIZE: usize = 34;
const SECTION_KIND_DICTIONARY_IMAGE: u16 = 4;
const SECTION_FLAG_REQUIRED: u32 = 1;
const KNOWN_HEADER_FLAGS: u32 = 0;
const MAGIC: &[u8; 4] = b"YVP\0";

#[derive(Clone, Debug)]
struct ImageSection {
    range: Range<usize>,
    item_count: usize,
}

/// Builds a deterministic YVP pack with the dictionary's compiled image.
pub fn encode(dictionary: &MemoryDictionary) -> Vec<u8> {
    encode_with_manifest([0; 32], dictionary)
}

/// Builds a deterministic YVP pack carrying its source-manifest SHA-256.
/// A zero hash is reserved for self-contained development fixtures.
pub fn encode_with_manifest(
    source_manifest_hash: [u8; 32],
    dictionary: &MemoryDictionary,
) -> Vec<u8> {
    let payload = dictionary.to_image_bytes();
    let payload_length = u64::try_from(payload.len()).expect("an image allocation fits in u64");
    let item_count =
        u64::try_from(dictionary.candidate_count()).expect("candidate count fits in u64");
    let table_end = HEADER_SIZE + SECTION_TABLE_ENTRY_SIZE;
    let payload_offset = align_to_eight(table_end);
    let checksum = crc32fast::hash(payload);
    let mut output = Vec::with_capacity(payload_offset.saturating_add(payload.len()));

    output.extend_from_slice(MAGIC);
    output.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    output.extend_from_slice(&(HEADER_SIZE as u16).to_le_bytes());
    output.extend_from_slice(&KNOWN_HEADER_FLAGS.to_le_bytes());
    output.extend_from_slice(&0u64.to_le_bytes());
    output.extend_from_slice(&source_manifest_hash);
    output.extend_from_slice(&1u16.to_le_bytes());
    output.extend_from_slice(&[0u8; 10]);
    debug_assert_eq!(output.len(), HEADER_SIZE);

    output.extend_from_slice(&SECTION_KIND_DICTIONARY_IMAGE.to_le_bytes());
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
    output.extend_from_slice(payload);
    output
}

/// Validates a memory pack and opens its compiled dictionary image.
pub fn decode(bytes: &[u8]) -> Result<MemoryDictionary, YivacyError> {
    decode_with_manifest(None, bytes)
}

/// Validates a pack and, when supplied, its exact source-manifest hash.
pub fn decode_with_manifest(
    expected_manifest_hash: Option<[u8; 32]>,
    bytes: &[u8],
) -> Result<MemoryDictionary, YivacyError> {
    let section = parse_image_section(expected_manifest_hash, bytes)?;
    let image: Arc<[u8]> = Arc::from(&bytes[section.range]);
    let backing: Arc<dyn DictionaryBacking> = Arc::new(OwnedImageBacking { image });
    let dictionary = MemoryDictionary::from_backing(backing)?;
    validate_candidate_count(&dictionary, section.item_count)?;
    Ok(dictionary)
}

/// Opens a pack file through a read-only memory map and validates its image.
pub fn load_file(path: &std::path::Path) -> Result<MemoryDictionary, YivacyError> {
    load_file_with_manifest(None, path)
}

/// Opens and validates a mapped pack and optionally checks its source hash.
pub fn load_file_with_manifest(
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
    // SAFETY: the file handle remains alive while the read-only map is created;
    // the returned backing owns an Arc to the map for every image view.
    let mapping = unsafe {
        memmap2::MmapOptions::new()
            .map(&file)
            .map_err(|_| YivacyError::new(ErrorCode::Io))?
    };
    let section = parse_image_section(expected_manifest_hash, &mapping)?;
    let backing: Arc<dyn DictionaryBacking> = Arc::new(MappedImageBacking {
        mapping: Arc::new(mapping),
        range: section.range,
    });
    let dictionary = MemoryDictionary::from_backing(backing)?;
    validate_candidate_count(&dictionary, section.item_count)?;
    Ok(dictionary)
}

fn parse_image_section(
    expected_manifest_hash: Option<[u8; 32]>,
    bytes: &[u8],
) -> Result<ImageSection, YivacyError> {
    if bytes.len() < HEADER_SIZE || bytes.get(..4) != Some(MAGIC.as_slice()) {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let version = read_u16(bytes, 4)?;
    let header_size = usize::from(read_u16(bytes, 6)?);
    if version != FORMAT_VERSION || header_size != HEADER_SIZE {
        return Err(YivacyError::new(ErrorCode::UnsupportedPack));
    }
    let flags = read_u32(bytes, 8)?;
    let pinyin_tag = read_u64(bytes, 12)?;
    if flags & !KNOWN_HEADER_FLAGS != 0 || pinyin_tag != 0 {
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
    if section_count != 1 {
        return Err(YivacyError::new(ErrorCode::UnsupportedPack));
    }
    let table_end = header_size
        .checked_add(SECTION_TABLE_ENTRY_SIZE)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    if table_end > bytes.len() {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let minimum_payload_offset = align_to_eight(table_end);
    if bytes.get(table_end..minimum_payload_offset) != Some(&[0u8; 6][..]) {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }

    let kind = read_u16(bytes, header_size)?;
    if kind != SECTION_KIND_DICTIONARY_IMAGE {
        return Err(YivacyError::new(ErrorCode::UnsupportedPack));
    }
    let offset = usize::try_from(read_u64(bytes, header_size + 2)?)
        .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
    let length = usize::try_from(read_u64(bytes, header_size + 10)?)
        .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
    let item_count = usize::try_from(read_u64(bytes, header_size + 18)?)
        .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
    let checksum = read_u32(bytes, header_size + 26)?;
    let section_flags = read_u32(bytes, header_size + 30)?;
    if section_flags & !SECTION_FLAG_REQUIRED != 0 {
        return Err(YivacyError::new(ErrorCode::UnsupportedPack));
    }
    if section_flags & SECTION_FLAG_REQUIRED == 0 {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let end = offset
        .checked_add(length)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    if offset < minimum_payload_offset || offset % 8 != 0 || length == 0 || end != bytes.len() {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let range = offset..end;
    if crc32fast::hash(&bytes[range.clone()]) != checksum {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }

    Ok(ImageSection { range, item_count })
}

fn validate_candidate_count(
    dictionary: &MemoryDictionary,
    expected: usize,
) -> Result<(), YivacyError> {
    if dictionary.candidate_count() != expected {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    Ok(())
}

struct OwnedImageBacking {
    image: Arc<[u8]>,
}

impl DictionaryBacking for OwnedImageBacking {
    fn as_bytes(&self) -> &[u8] {
        &self.image
    }
}

struct MappedImageBacking {
    mapping: Arc<memmap2::Mmap>,
    range: Range<usize>,
}

impl DictionaryBacking for MappedImageBacking {
    fn as_bytes(&self) -> &[u8] {
        &self.mapping[self.range.clone()]
    }
}

fn align_to_eight(value: usize) -> usize {
    value.saturating_add(7) & !7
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
