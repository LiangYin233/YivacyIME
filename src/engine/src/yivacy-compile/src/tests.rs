use super::{compile, compile_with_manifest};
use yivacy_dict::{built_in_entries, DictionaryEntry, MemoryDictionary};

#[test]
fn compile_is_deterministic_and_writes_full_pinyin_v1() {
    let dictionary = MemoryDictionary::new([DictionaryEntry::from_syllables("词", ["ci"], 7)]);
    let first = compile(&dictionary).expect("dictionary should compile");
    let second = compile(&dictionary).expect("dictionary should compile");
    assert_eq!(first, second);
    assert_eq!(u16::from_le_bytes(first[4..6].try_into().unwrap()), 1);
    assert_eq!(first, yivacy_pack::encode(&dictionary));
}

#[test]
fn manifest_hash_is_preserved_in_the_compiled_pack() {
    let manifest_hash = [17; 32];
    let pack = compile_with_manifest(manifest_hash, &built_in_entries())
        .expect("pinyin dictionary should compile");
    assert!(yivacy_pack::decode_with_manifest(Some(manifest_hash), &pack).is_ok());
    assert!(yivacy_pack::decode_with_manifest(Some([18; 32]), &pack).is_err());
}
