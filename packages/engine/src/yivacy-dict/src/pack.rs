//! YVP pack validation and read-only image mapping.
//!
//! A pack is a fixed header plus one compiled `yivacy-dict` image.

use crate::DictionaryBacking;
use crate::MemoryDictionary;
use std::sync::Arc;
use yivacy_types::{ErrorCode, YivacyError};

/// Current full-Pinyin YVP container version.
pub const FORMAT_VERSION: u16 = 1;
const HEADER_SIZE: usize = 8;
const MAGIC: &[u8; 4] = b"YVP\0";

/// Builds a deterministic YVP pack with the dictionary's compiled image.
pub fn encode(dictionary: &MemoryDictionary) -> Vec<u8> {
    let payload = dictionary.to_image_bytes();
    let mut output = Vec::with_capacity(HEADER_SIZE + payload.len());

    output.extend_from_slice(MAGIC);
    output.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    output.extend_from_slice(&(HEADER_SIZE as u16).to_le_bytes());
    output.extend_from_slice(payload);
    output
}

/// Validates a memory pack and opens its compiled dictionary image.
pub fn decode(bytes: &[u8]) -> Result<MemoryDictionary, YivacyError> {
    let image = parse_header(bytes)?;
    MemoryDictionary::from_bytes(image.to_vec())
}

/// Validates a borrowed pack without copying its image, returning its row count.
pub fn validate(bytes: &[u8]) -> Result<usize, YivacyError> {
    let image = parse_header(bytes)?;
    Ok(crate::image::ImageLayout::parse(image)?.candidate_count)
}

/// Opens a pack file through a read-only memory map and validates its image.
pub fn load_file(path: &std::path::Path) -> Result<MemoryDictionary, YivacyError> {
    let file = std::fs::File::open(path).map_err(|_| YivacyError::new(ErrorCode::Io))?;
    let metadata = file
        .metadata()
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    if metadata.len() < HEADER_SIZE as u64 {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    // SAFETY: the file handle remains alive while the read-only map is created;
    // the returned Arc-backed dictionary keeps the map alive for every image view.
    let mapping = unsafe {
        memmap2::MmapOptions::new()
            .map(&file)
            .map_err(|_| YivacyError::new(ErrorCode::Io))?
    };
    parse_header(&mapping)?;
    MemoryDictionary::from_backing(Arc::new(MappedImageBacking(mapping)))
}

fn parse_header(bytes: &[u8]) -> Result<&[u8], YivacyError> {
    if bytes.len() < HEADER_SIZE || bytes.get(..4) != Some(MAGIC.as_slice()) {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    if bytes[4..6] != FORMAT_VERSION.to_le_bytes()
        || bytes[6..8] != (HEADER_SIZE as u16).to_le_bytes()
    {
        return Err(YivacyError::new(ErrorCode::UnsupportedPack));
    }
    Ok(&bytes[HEADER_SIZE..])
}

struct MappedImageBacking(memmap2::Mmap);

impl DictionaryBacking for MappedImageBacking {
    fn as_bytes(&self) -> &[u8] {
        &self.0[HEADER_SIZE..]
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    dictionary_tests!(pack);
}
