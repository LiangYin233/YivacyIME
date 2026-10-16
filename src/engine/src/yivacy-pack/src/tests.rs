use super::{
    decode, decode_with_manifest, encode, encode_with_manifest, load_file, load_with_fallback,
    HEADER_SIZE,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use yivacy_dict::{DictionaryEntry, MemoryDictionary};
use yivacy_types::ErrorCode;

fn test_entries() -> Vec<DictionaryEntry> {
    vec![
        DictionaryEntry::from_syllables("书", ["shu"], 100),
        DictionaryEntry::from_syllables("数", ["shu"], 90),
    ]
}

fn test_dictionary() -> MemoryDictionary {
    MemoryDictionary::new(test_entries())
}

fn temporary_path(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    std::env::temp_dir().join(format!(
        "yivacy-pack-{label}-{}-{}.yvp",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

#[test]
fn encoded_pack_has_a_64_byte_header_and_36_byte_section_entry() {
    let bytes = encode(&test_dictionary());
    assert_eq!(u16::from_le_bytes(bytes[4..6].try_into().unwrap()), 1);
    assert_eq!(
        u16::from_le_bytes(bytes[6..8].try_into().unwrap()) as usize,
        HEADER_SIZE
    );
    assert_eq!(u16::from_le_bytes(bytes[52..54].try_into().unwrap()), 1);
    let section_offset =
        u64::from_le_bytes(bytes[HEADER_SIZE + 4..HEADER_SIZE + 12].try_into().unwrap()) as usize;
    assert_eq!(section_offset % 8, 0);
    assert_eq!(&bytes[section_offset..][..4], b"{\"te");
    assert_eq!(decode(&bytes).expect("pack should decode"), test_entries());
}

#[test]
fn duplicate_entry_rows_are_rejected() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("书", ["shu"], 100),
        DictionaryEntry::from_syllables("数", ["shu"], 100),
    ]);
    let mut bytes = encode(&dictionary);
    let payload_offset =
        u64::from_le_bytes(bytes[HEADER_SIZE + 4..HEADER_SIZE + 12].try_into().unwrap()) as usize;
    let mut payload = String::from_utf8(bytes[payload_offset..].to_vec()).unwrap();
    let second_line = payload.find('\n').unwrap() + 1;
    let second_text = second_line + payload[second_line..].find("数").unwrap();
    payload.replace_range(second_text..second_text + "数".len(), "书");
    bytes[payload_offset..].copy_from_slice(payload.as_bytes());
    let checksum = crc32fast::hash(payload.as_bytes());
    bytes[HEADER_SIZE + 28..HEADER_SIZE + 32].copy_from_slice(&checksum.to_le_bytes());

    assert_eq!(
        decode(&bytes).err().map(|error| error.code()),
        Some(ErrorCode::CorruptPack)
    );
}

#[test]
fn encoded_pack_round_trips_and_rejects_corruption() {
    let bytes = encode(&test_dictionary());
    let mut corrupt = bytes.clone();
    corrupt[HEADER_SIZE + 8] ^= 0x40;
    assert_eq!(
        decode(&corrupt).err().map(|error| error.code()),
        Some(ErrorCode::CorruptPack)
    );
    let mut checksum_mismatch = bytes.clone();
    checksum_mismatch[HEADER_SIZE + 28] ^= 0x40;
    assert_eq!(
        decode(&checksum_mismatch).err().map(|error| error.code()),
        Some(ErrorCode::CorruptPack)
    );
    assert_eq!(
        decode(&bytes[..bytes.len() - 1])
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::CorruptPack)
    );
}

#[test]
fn older_entries_section_versions_are_rejected() {
    for version in [1u16, 2] {
        let mut bytes = encode(&test_dictionary());
        bytes[HEADER_SIZE + 2..HEADER_SIZE + 4].copy_from_slice(&version.to_le_bytes());
        assert_eq!(
            decode(&bytes).err().map(|error| error.code()),
            Some(ErrorCode::UnsupportedPack)
        );
    }
}

#[test]
fn entries_section_v3_keeps_two_readings_with_the_same_flat_code() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("先", ["xian"], 10),
        DictionaryEntry::from_syllables("西安", ["xi", "an"], 7),
    ]);
    let bytes = encode(&dictionary);
    assert_eq!(
        u16::from_le_bytes(bytes[HEADER_SIZE + 2..HEADER_SIZE + 4].try_into().unwrap()),
        3
    );
    let decoded = decode(&bytes).expect("v3 readings should decode");
    assert_eq!(decoded, dictionary.entries().cloned().collect::<Vec<_>>());
}

#[test]
fn entries_section_v3_round_trips_literal_codes_that_look_like_syllables() {
    let dictionary =
        MemoryDictionary::new([DictionaryEntry::from_literal_code("蛙声两岸", "wa", 9)]);
    let decoded = decode(&encode(&dictionary)).expect("literal entry should decode");
    assert_eq!(decoded, dictionary.entries().cloned().collect::<Vec<_>>());
    assert!(decoded[0].syllables.is_empty());
}

#[test]
fn unsupported_pack_versions_are_rejected() {
    for version in [2u16, 3] {
        let mut unsupported = encode(&test_dictionary());
        unsupported[4..6].copy_from_slice(&version.to_le_bytes());
        assert_eq!(
            decode(&unsupported).err().map(|error| error.code()),
            Some(ErrorCode::UnsupportedPack)
        );
    }
}

#[test]
fn source_manifest_hash_is_embedded_and_checked_when_requested() {
    let dictionary = test_dictionary();
    let expected = [7u8; 32];
    let bytes = encode_with_manifest(expected, &dictionary);
    assert_eq!(
        decode_with_manifest(Some(expected), &bytes)
            .expect("matching source manifest should decode"),
        dictionary.entries().cloned().collect::<Vec<_>>()
    );
    assert_eq!(
        decode_with_manifest(Some([8u8; 32]), &bytes)
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::CorruptPack)
    );
}

#[test]
fn mapped_file_loader_validates_and_decodes_pack() {
    let path = temporary_path("mapped");
    std::fs::write(&path, encode(&test_dictionary())).expect("fixture pack should write");
    assert_eq!(
        load_file(&path).expect("mapped pack should load"),
        test_entries()
    );
    let _ = std::fs::remove_file(path);
}

#[test]
fn fallback_loader_skips_corrupt_new_pack_and_keeps_previous_snapshot() {
    let corrupt_path = temporary_path("corrupt");
    let good_path = temporary_path("good");
    let mut corrupt = encode(&test_dictionary());
    corrupt[HEADER_SIZE + 28] ^= 0x40;
    std::fs::write(&corrupt_path, corrupt).expect("corrupt fixture should write");
    std::fs::write(&good_path, encode(&test_dictionary())).expect("good fixture should write");

    let paths = [corrupt_path.as_path(), good_path.as_path()];
    assert_eq!(
        load_with_fallback(&paths).expect("old verified pack should load"),
        test_entries()
    );
    let _ = std::fs::remove_file(corrupt_path);
    let _ = std::fs::remove_file(good_path);
}
