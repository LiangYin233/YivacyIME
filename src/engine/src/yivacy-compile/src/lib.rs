//! Deterministic pack building entry points.

use yivacy_dict::MemoryDictionary;
use yivacy_types::YivacyError;

/// Compiles validated dictionary rows into a verified YVP byte stream.
pub fn compile(dictionary: &MemoryDictionary) -> Result<Vec<u8>, YivacyError> {
    compile_with_manifest([0; 32], dictionary)
}

/// Compiles and verifies a pack carrying its source manifest hash.
pub fn compile_with_manifest(
    source_manifest_hash: [u8; 32],
    dictionary: &MemoryDictionary,
) -> Result<Vec<u8>, YivacyError> {
    let bytes = yivacy_pack::encode_with_manifest(source_manifest_hash, dictionary);
    yivacy_pack::decode_with_manifest(Some(source_manifest_hash), &bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests;
