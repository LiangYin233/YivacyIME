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
    yivacy_profile::InputProfile::builtin(profile_id)?;
    let bytes = yivacy_pack::encode_for_profile(profile_id, dictionary);
    yivacy_pack::decode_for_profile(profile_id, &bytes)?;
    Ok(bytes)
}

/// Compiles a deterministic pack and atomically replaces the destination.
pub fn compile_atomic(
    path: &std::path::Path,
    dictionary: &MemoryDictionary,
) -> Result<(), YivacyError> {
    compile_atomic_for_profile("pinyin", path, dictionary)
}

/// Compiles and atomically replaces a pack tagged for one validated profile.
pub fn compile_atomic_for_profile(
    profile_id: &str,
    path: &std::path::Path,
    dictionary: &MemoryDictionary,
) -> Result<(), YivacyError> {
    compile_atomic_for_profile_with_manifest(profile_id, [0; 32], path, dictionary)
}

/// Compiles and atomically replaces a pack carrying its source manifest hash.
pub fn compile_atomic_for_profile_with_manifest(
    profile_id: &str,
    source_manifest_hash: [u8; 32],
    path: &std::path::Path,
    dictionary: &MemoryDictionary,
) -> Result<(), YivacyError> {
    yivacy_profile::InputProfile::builtin(profile_id)?;
    yivacy_pack::write_atomic_for_profile_with_manifest(
        profile_id,
        source_manifest_hash,
        path,
        dictionary,
    )
}

#[cfg(test)]
mod tests {
    use super::{compile, compile_for_profile};
    use yivacy_dict::built_in_entries;

    #[test]
    fn identical_inputs_produce_identical_packs() {
        let first = compile(&built_in_entries()).expect("pack should compile");
        let second = compile(&built_in_entries()).expect("pack should compile");
        assert_eq!(first, second);
    }

    #[test]
    fn profile_tag_is_deterministic_and_rejects_unknown_profiles() {
        let dictionary = built_in_entries();
        let first = compile_for_profile("pinyin", &dictionary).expect("pinyin profile should work");
        let second =
            compile_for_profile("pinyin", &dictionary).expect("pinyin profile should work");
        assert_eq!(first, second);
        assert!(compile_for_profile("missing", &dictionary).is_err());
    }
}
