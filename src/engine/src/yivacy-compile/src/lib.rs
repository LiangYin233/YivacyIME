//! Deterministic pack building entry points.

use yivacy_dict::MemoryDictionary;
use yivacy_types::YivacyError;

/// Compiles validated dictionary rows into a verified YVP byte stream.
pub fn compile(dictionary: &MemoryDictionary) -> Result<Vec<u8>, YivacyError> {
    compile_for_profile("pinyin", dictionary)
}

/// Compiles a pack tagged for one validated built-in profile.
pub fn compile_for_profile(
    profile_id: &str,
    dictionary: &MemoryDictionary,
) -> Result<Vec<u8>, YivacyError> {
    compile_for_profile_with_manifest(profile_id, [0; 32], dictionary)
}

/// Compiles and verifies a pack carrying its source manifest hash.
pub fn compile_for_profile_with_manifest(
    profile_id: &str,
    source_manifest_hash: [u8; 32],
    dictionary: &MemoryDictionary,
) -> Result<Vec<u8>, YivacyError> {
    yivacy_profile::InputProfile::builtin(profile_id)?;
    let bytes =
        yivacy_pack::encode_for_profile_with_manifest(profile_id, source_manifest_hash, dictionary);
    yivacy_pack::decode_for_profile_with_manifest(profile_id, Some(source_manifest_hash), &bytes)?;
    Ok(bytes)
}

#[cfg(test)]
mod tests;
