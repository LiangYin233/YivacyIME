use super::{decode, decode_with_manifest, encode, encode_with_manifest, load_file, HEADER_SIZE};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use yivacy_dict::{DictionaryEntry, MemoryDictionary};
use yivacy_types::ErrorCode;

fn test_dictionary() -> MemoryDictionary {
    MemoryDictionary::new([
        DictionaryEntry::from_syllables("书", ["shu"], 100),
        DictionaryEntry::from_syllables("数", ["shu"], 90),
    ])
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
fn encoded_pack_has_a_v1_header_and_compiled_image() {
    let dictionary = test_dictionary();
    let bytes = encode(&dictionary);
    assert_eq!(&bytes[..4], b"YVP\0");
    assert_eq!(u16::from_le_bytes(bytes[4..6].try_into().unwrap()), 1);
    assert_eq!(
        u16::from_le_bytes(bytes[6..8].try_into().unwrap()) as usize,
        HEADER_SIZE
    );
    let image_length = u64::from_le_bytes(bytes[12..20].try_into().unwrap()) as usize;
    assert_eq!(image_length, dictionary.to_image_bytes().len());
    assert_eq!(&bytes[HEADER_SIZE..HEADER_SIZE + 4], b"YDI1");

    let decoded = decode(&bytes).expect("pack should decode");
    assert_eq!(decoded.candidate_count(), dictionary.candidate_count());
    assert_eq!(decoded.to_image_bytes(), dictionary.to_image_bytes());
}

#[test]
fn image_length_must_match_the_pack_size() {
    let mut bytes = encode(&test_dictionary());
    bytes[12..20].copy_from_slice(&3u64.to_le_bytes());
    assert_eq!(
        decode(&bytes).err().map(|error| error.code()),
        Some(ErrorCode::CorruptPack)
    );
}

#[test]
fn encoded_pack_round_trips_and_rejects_corruption() {
    let bytes = encode(&test_dictionary());
    let mut corrupt_payload = bytes.clone();
    corrupt_payload[HEADER_SIZE] ^= 0x40;
    assert_eq!(
        decode(&corrupt_payload).err().map(|error| error.code()),
        Some(ErrorCode::CorruptPack)
    );

    let mut corrupt_header = bytes.clone();
    corrupt_header[52] = 1;
    assert_eq!(
        decode(&corrupt_header).err().map(|error| error.code()),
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
fn entries_keep_two_readings_with_the_same_flat_code() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("先", ["xian"], 10),
        DictionaryEntry::from_syllables("西安", ["xi", "an"], 7),
    ]);
    let decoded = decode(&encode(&dictionary)).expect("compiled image should decode");
    assert_eq!(
        decoded
            .entries()
            .map(|entry| entry.to_owned())
            .collect::<Vec<_>>(),
        dictionary
            .entries()
            .map(|entry| entry.to_owned())
            .collect::<Vec<_>>()
    );
}

#[test]
fn entries_round_trip_literal_codes_that_look_like_syllables() {
    let dictionary =
        MemoryDictionary::new([DictionaryEntry::from_literal_code("蛙声两岸", "wa", 9)]);
    let decoded = decode(&encode(&dictionary)).expect("literal image row should decode");
    let entries: Vec<_> = decoded.entries().map(|entry| entry.to_owned()).collect();
    assert_eq!(
        entries,
        dictionary
            .entries()
            .map(|entry| entry.to_owned())
            .collect::<Vec<_>>()
    );
    assert!(entries[0].syllables.is_empty());
    assert!(!entries[0].reading_is_authoritative);
}

#[test]
fn packs_with_unsupported_versions_are_rejected_as_unsupported() {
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
    let decoded = decode_with_manifest(Some(expected), &bytes)
        .expect("matching source manifest should decode");
    assert_eq!(decoded.to_image_bytes(), dictionary.to_image_bytes());
    assert_eq!(
        decode_with_manifest(Some([8u8; 32]), &bytes)
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::CorruptPack)
    );
}

#[test]
fn mapped_file_loader_keeps_the_compiled_image_readable() {
    let path = temporary_path("mapped");
    let dictionary = test_dictionary();
    std::fs::write(&path, encode(&dictionary)).expect("fixture pack should write");
    let mapped = load_file(&path).expect("mapped pack should load");
    assert_eq!(mapped.candidate_count(), dictionary.candidate_count());
    assert_eq!(mapped.to_image_bytes(), dictionary.to_image_bytes());
    drop(mapped);
    let _ = std::fs::remove_file(path);
}
