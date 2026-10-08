//! Deterministic pack building entry points.

use yivacy_dict::MemoryDictionary;
use yivacy_types::YivacyError;

/// Compiles validated dictionary rows into a verified YVP byte stream.
pub fn compile(dictionary: &MemoryDictionary) -> Result<Vec<u8>, YivacyError> {
    let bytes = yivacy_pack::encode(dictionary);
    yivacy_pack::decode(&bytes)?;
    Ok(bytes)
}

/// Compiles a deterministic pack and atomically replaces the destination.
pub fn compile_atomic(
    path: &std::path::Path,
    dictionary: &MemoryDictionary,
) -> Result<(), YivacyError> {
    yivacy_pack::write_atomic(path, dictionary)
}

#[cfg(test)]
mod tests {
    use super::compile;
    use yivacy_dict::built_in_entries;

    #[test]
    fn identical_inputs_produce_identical_packs() {
        let first = compile(&built_in_entries()).expect("pack should compile");
        let second = compile(&built_in_entries()).expect("pack should compile");
        assert_eq!(first, second);
    }
}
