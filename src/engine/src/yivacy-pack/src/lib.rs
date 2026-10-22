//! YVP pack validation and read-only image mapping.
//!
//! A pack is a fixed header plus one compiled `yivacy-dict` image. The header
//! carries source lineage; the image carries its own structure and checksum.

use std::ops::Range;
use std::sync::Arc;
use yivacy_dict::DictionaryBacking;
pub use yivacy_dict::{DictionaryEntry, MemoryDictionary};
use yivacy_types::{ErrorCode, YivacyError};

/// Current full-Pinyin YVP container version.
pub const FORMAT_VERSION: u16 = 1;
const HEADER_SIZE: usize = 64;
const KNOWN_HEADER_FLAGS: u32 = 0;
const MAGIC: &[u8; 4] = b"YVP\0";

/// Builds a deterministic YVP pack with the dictionary's compiled image.
pub fn encode(dictionary: &MemoryDictionary) -> Vec<u8> {
    encode_with_manifest([0; 32], dictionary)
}

/// Compiles dictionary rows into a verified YVP pack without a source manifest.
pub fn compile(dictionary: &MemoryDictionary) -> Result<Vec<u8>, YivacyError> {
    compile_with_manifest([0; 32], dictionary)
}

/// Compiles dictionary rows into a verified YVP pack carrying their source-manifest SHA-256.
pub fn compile_with_manifest(
    source_manifest_hash: [u8; 32],
    dictionary: &MemoryDictionary,
) -> Result<Vec<u8>, YivacyError> {
    let bytes = encode_with_manifest(source_manifest_hash, dictionary);
    decode_with_manifest(Some(source_manifest_hash), &bytes)?;
    Ok(bytes)
}

/// Builds a deterministic YVP pack carrying its source-manifest SHA-256.
/// A zero hash is reserved for self-contained development fixtures.
pub fn encode_with_manifest(
    source_manifest_hash: [u8; 32],
    dictionary: &MemoryDictionary,
) -> Vec<u8> {
    let payload = dictionary.to_image_bytes();
    let payload_length = u64::try_from(payload.len()).expect("an image allocation fits in u64");
    let mut output = Vec::with_capacity(HEADER_SIZE.saturating_add(payload.len()));

    output.extend_from_slice(MAGIC);
    output.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    output.extend_from_slice(&(HEADER_SIZE as u16).to_le_bytes());
    output.extend_from_slice(&KNOWN_HEADER_FLAGS.to_le_bytes());
    output.extend_from_slice(&payload_length.to_le_bytes());
    output.extend_from_slice(&source_manifest_hash);
    output.extend_from_slice(&[0u8; 12]);
    debug_assert_eq!(output.len(), HEADER_SIZE);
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
    let image = parse_header(expected_manifest_hash, bytes)?;
    let image: Arc<[u8]> = Arc::from(image);
    let backing: Arc<dyn DictionaryBacking> = Arc::new(OwnedImageBacking { image });
    MemoryDictionary::from_backing(backing)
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
    let image = parse_header(expected_manifest_hash, &mapping)?;
    let range = HEADER_SIZE..image.len() + HEADER_SIZE;
    let backing: Arc<dyn DictionaryBacking> = Arc::new(MappedImageBacking {
        mapping: Arc::new(mapping),
        range,
    });
    MemoryDictionary::from_backing(backing)
}

fn parse_header<'a>(
    expected_manifest_hash: Option<[u8; 32]>,
    bytes: &'a [u8],
) -> Result<&'a [u8], YivacyError> {
    if bytes.len() < HEADER_SIZE || bytes.get(..4) != Some(MAGIC.as_slice()) {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let version = read_u16(bytes, 4)?;
    let header_size = usize::from(read_u16(bytes, 6)?);
    if version != FORMAT_VERSION || header_size != HEADER_SIZE {
        return Err(YivacyError::new(ErrorCode::UnsupportedPack));
    }
    if read_u32(bytes, 8)? & !KNOWN_HEADER_FLAGS != 0 {
        return Err(YivacyError::new(ErrorCode::UnsupportedPack));
    }
    let image_length = usize::try_from(read_u64(bytes, 12)?)
        .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
    let embedded_manifest_hash: [u8; 32] = bytes
        .get(20..52)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?
        .try_into()
        .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
    if expected_manifest_hash.is_some_and(|expected| expected != embedded_manifest_hash)
        || bytes.get(52..HEADER_SIZE) != Some(&[0u8; 12])
    {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    if image_length == 0 || image_length != bytes.len() - HEADER_SIZE {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    Ok(&bytes[HEADER_SIZE..])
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
