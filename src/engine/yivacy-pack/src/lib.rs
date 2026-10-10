//! Minimal versioned YVP container and defensive section validation.
//!
//! M0 writes one `Entries` JSONL section. The fixed-size header, section table,
//! little-endian offsets, required-section flag, and per-section checksum follow
//! the stable container contract documented for the first implementation milestone.

use std::io::{Read, Write};
use std::sync::atomic::{AtomicU64, Ordering};
use yivacy_dict::MemoryDictionary;
use yivacy_types::{ErrorCode, YivacyError};

/// Current minimal YVP container version.
pub const FORMAT_VERSION: u16 = 1;
const HEADER_SIZE: usize = 64;
const SECTION_TABLE_ENTRY_SIZE: usize = 36;
const SECTION_KIND_ENTRIES: u16 = 3;
const SECTION_VERSION: u16 = 1;
const SECTION_FLAG_REQUIRED: u32 = 1;
const KNOWN_HEADER_FLAGS: u32 = 0;
const MAGIC: &[u8; 4] = b"YVP1";
const DEFAULT_PROFILE_ID: &str = "pinyin";
static TEMP_FILE_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug)]
struct Section {
    kind: u16,
    version: u16,
    offset: usize,
    length: usize,
    item_count: usize,
    checksum: u32,
    flags: u32,
}

/// Builds a deterministic M0 YVP pack with one required entries section.
pub fn encode(dictionary: &MemoryDictionary) -> Vec<u8> {
    encode_for_profile(DEFAULT_PROFILE_ID, dictionary)
}

/// Builds a deterministic YVP pack tagged with one validated profile id.
pub fn encode_for_profile(profile_id: &str, dictionary: &MemoryDictionary) -> Vec<u8> {
    encode_for_profile_with_manifest(profile_id, [0; 32], dictionary)
}

/// Builds a deterministic YVP pack carrying the SHA-256 of its source manifest.
/// A zero hash is reserved for self-contained development fixtures.
pub fn encode_for_profile_with_manifest(
    profile_id: &str,
    source_manifest_hash: [u8; 32],
    dictionary: &MemoryDictionary,
) -> Vec<u8> {
    let payload = dictionary.to_jsonl().into_bytes();
    let payload_length = u64::try_from(payload.len()).expect("a Rust allocation fits in u64");
    let item_count =
        u64::try_from(dictionary.candidate_count()).expect("candidate count fits in u64");
    let table_end = HEADER_SIZE + SECTION_TABLE_ENTRY_SIZE;
    let payload_offset = align_to_eight(table_end);
    let checksum = crc32fast::hash(&payload);
    let mut output = Vec::with_capacity(payload_offset.saturating_add(payload.len()));

    // Fixed 64-byte YVP header.
    output.extend_from_slice(MAGIC);
    output.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    output.extend_from_slice(&(HEADER_SIZE as u16).to_le_bytes());
    output.extend_from_slice(&KNOWN_HEADER_FLAGS.to_le_bytes());
    output.extend_from_slice(&profile_id_hash(profile_id).to_le_bytes());
    output.extend_from_slice(&source_manifest_hash);
    output.extend_from_slice(&1u16.to_le_bytes()); // section count
    output.extend_from_slice(&[0u8; 10]); // reserved
    debug_assert_eq!(output.len(), HEADER_SIZE);

    // One 36-byte section-table entry: kind, version, offset, length, item count, CRC, flags.
    output.extend_from_slice(&SECTION_KIND_ENTRIES.to_le_bytes());
    output.extend_from_slice(&SECTION_VERSION.to_le_bytes());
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
    output.extend_from_slice(&payload);
    output
}

/// Opens and validates a memory pack before decoding dictionary entries.
pub fn decode(bytes: &[u8]) -> Result<MemoryDictionary, YivacyError> {
    decode_for_profile(DEFAULT_PROFILE_ID, bytes)
}

/// Validates and decodes a pack whose profile tag must match `profile_id`.
pub fn decode_for_profile(profile_id: &str, bytes: &[u8]) -> Result<MemoryDictionary, YivacyError> {
    decode_for_profile_with_manifest(profile_id, None, bytes)
}

/// Validates a pack and, when supplied, its exact source manifest hash.
pub fn decode_for_profile_with_manifest(
    profile_id: &str,
    expected_manifest_hash: Option<[u8; 32]>,
    bytes: &[u8],
) -> Result<MemoryDictionary, YivacyError> {
    if bytes.len() < HEADER_SIZE || bytes.get(..4) != Some(MAGIC.as_slice()) {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let version = read_u16(bytes, 4)?;
    let header_size = usize::from(read_u16(bytes, 6)?);
    if version != FORMAT_VERSION || header_size != HEADER_SIZE {
        return Err(YivacyError::new(ErrorCode::UnsupportedPack));
    }
    let flags = read_u32(bytes, 8)?;
    if flags & !KNOWN_HEADER_FLAGS != 0 || read_u64(bytes, 12)? != profile_id_hash(profile_id) {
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
    if section_count == 0 || section_count > 64 {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let table_length = section_count
        .checked_mul(SECTION_TABLE_ENTRY_SIZE)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    let table_end = header_size
        .checked_add(table_length)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    if table_end > bytes.len() {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let minimum_payload_offset = align_to_eight(table_end);
    let mut sections = Vec::with_capacity(section_count);
    for index in 0..section_count {
        let entry_offset = header_size
            .checked_add(
                index
                    .checked_mul(SECTION_TABLE_ENTRY_SIZE)
                    .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?,
            )
            .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
        let kind = read_u16(bytes, entry_offset)?;
        let section_version = read_u16(bytes, entry_offset + 2)?;
        let offset = usize::try_from(read_u64(bytes, entry_offset + 4)?)
            .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
        let length = usize::try_from(read_u64(bytes, entry_offset + 12)?)
            .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
        let item_count = usize::try_from(read_u64(bytes, entry_offset + 20)?)
            .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
        let checksum = read_u32(bytes, entry_offset + 28)?;
        let section_flags = read_u32(bytes, entry_offset + 32)?;
        let end = offset
            .checked_add(length)
            .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
        if offset < minimum_payload_offset || offset % 8 != 0 || end > bytes.len() {
            return Err(YivacyError::new(ErrorCode::CorruptPack));
        }
        if sections.iter().any(|existing: &Section| {
            let existing_end = existing.offset.saturating_add(existing.length);
            offset < existing_end && existing.offset < end
        }) {
            return Err(YivacyError::new(ErrorCode::CorruptPack));
        }
        if section_flags & !SECTION_FLAG_REQUIRED != 0 {
            return Err(YivacyError::new(ErrorCode::UnsupportedPack));
        }
        sections.push(Section {
            kind,
            version: section_version,
            offset,
            length,
            item_count,
            checksum,
            flags: section_flags,
        });
    }

    let entries: Vec<&Section> = sections
        .iter()
        .filter(|section| section.kind == SECTION_KIND_ENTRIES)
        .collect();
    if entries.len() != 1 {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let entries = entries[0];
    if entries.version != SECTION_VERSION {
        return Err(YivacyError::new(ErrorCode::UnsupportedPack));
    }
    for section in &sections {
        if section.kind != SECTION_KIND_ENTRIES && section.flags & SECTION_FLAG_REQUIRED != 0 {
            return Err(YivacyError::new(ErrorCode::UnsupportedPack));
        }
    }

    let payload_end = entries
        .offset
        .checked_add(entries.length)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    let last_section_end = sections
        .iter()
        .map(|section| section.offset.saturating_add(section.length))
        .max()
        .unwrap_or(minimum_payload_offset);
    if last_section_end != bytes.len()
        || crc32fast::hash(&bytes[entries.offset..payload_end]) != entries.checksum
    {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let payload = &bytes[entries.offset..payload_end];
    let payload_text =
        std::str::from_utf8(payload).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
    let dictionary = MemoryDictionary::from_jsonl(payload_text)?;
    if dictionary.candidate_count() != entries.item_count {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    Ok(dictionary)
}

/// Opens a pack file through a read-only memory map and validates every section
/// before returning its dictionary snapshot.
pub fn load_file(path: &std::path::Path) -> Result<MemoryDictionary, YivacyError> {
    load_file_for_profile(DEFAULT_PROFILE_ID, path)
}

/// Opens and validates a mapped pack for a specific profile.
pub fn load_file_for_profile(
    profile_id: &str,
    path: &std::path::Path,
) -> Result<MemoryDictionary, YivacyError> {
    load_file_for_profile_with_manifest(profile_id, None, path)
}

/// Opens and validates a mapped pack and optionally checks its source manifest hash.
pub fn load_file_for_profile_with_manifest(
    profile_id: &str,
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
    // SAFETY: the file handle remains alive for the map's lifetime and the map
    // is read-only; validation never mutates the mapped bytes.
    let mapped = unsafe {
        memmap2::MmapOptions::new()
            .map(&file)
            .map_err(|_| YivacyError::new(ErrorCode::Io))?
    };
    decode_for_profile_with_manifest(profile_id, expected_manifest_hash, &mapped)
}

/// Loads the first verified pack in priority order, preserving the last error
/// when every candidate is unavailable or corrupt.
pub fn load_with_fallback(paths: &[&std::path::Path]) -> Result<MemoryDictionary, YivacyError> {
    load_with_fallback_for_profile(DEFAULT_PROFILE_ID, paths)
}

/// Loads the first verified pack for a specific profile in priority order.
pub fn load_with_fallback_for_profile(
    profile_id: &str,
    paths: &[&std::path::Path],
) -> Result<MemoryDictionary, YivacyError> {
    let mut last_error = YivacyError::new(ErrorCode::Io);
    for path in paths {
        match load_file_for_profile(profile_id, path) {
            Ok(dictionary) => return Ok(dictionary),
            Err(error) => last_error = error,
        }
    }
    Err(last_error)
}

/// Writes a pack through a same-directory temporary file, flushes and verifies it,
/// then atomically replaces the target without deleting an unrelated temporary file.
pub fn write_atomic(
    path: &std::path::Path,
    dictionary: &MemoryDictionary,
) -> Result<(), YivacyError> {
    write_atomic_for_profile(DEFAULT_PROFILE_ID, path, dictionary)
}

/// Writes and verifies a profile-tagged pack before atomically replacing it.
pub fn write_atomic_for_profile(
    profile_id: &str,
    path: &std::path::Path,
    dictionary: &MemoryDictionary,
) -> Result<(), YivacyError> {
    write_atomic_for_profile_with_manifest(profile_id, [0; 32], path, dictionary)
}

/// Writes and verifies a profile-tagged pack carrying a source manifest hash.
pub fn write_atomic_for_profile_with_manifest(
    profile_id: &str,
    source_manifest_hash: [u8; 32],
    path: &std::path::Path,
    dictionary: &MemoryDictionary,
) -> Result<(), YivacyError> {
    let bytes = encode_for_profile_with_manifest(profile_id, source_manifest_hash, dictionary);
    decode_for_profile_with_manifest(profile_id, Some(source_manifest_hash), &bytes)?;
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let file_name = path
        .file_name()
        .ok_or_else(|| YivacyError::new(ErrorCode::Io))?;
    let sequence = TEMP_FILE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    let mut temporary_name = file_name.to_os_string();
    temporary_name.push(format!(".{}.{}.yvp.tmp", std::process::id(), sequence));
    let temporary_path = parent.join(temporary_name);
    let mut owns_temporary = false;

    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary_path)
            .map_err(|_| YivacyError::new(ErrorCode::Io))?;
        owns_temporary = true;
        file.write_all(&bytes)
            .map_err(|_| YivacyError::new(ErrorCode::Io))?;
        file.sync_all()
            .map_err(|_| YivacyError::new(ErrorCode::Io))?;
        drop(file);
        let mut persisted = Vec::new();
        std::fs::File::open(&temporary_path)
            .and_then(|mut file| file.read_to_end(&mut persisted))
            .map_err(|_| YivacyError::new(ErrorCode::Io))?;
        decode_for_profile_with_manifest(profile_id, Some(source_manifest_hash), &persisted)?;
        replace_existing(&temporary_path, path)?;
        owns_temporary = false;
        Ok(())
    })();

    if owns_temporary {
        let _ = std::fs::remove_file(&temporary_path);
    }
    result
}

#[cfg(windows)]
fn replace_existing(
    temporary: &std::path::Path,
    target: &std::path::Path,
) -> Result<(), YivacyError> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let source = temporary
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let destination = target
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect::<Vec<_>>();
    let flags = MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH;
    // SAFETY: both paths are NUL-terminated for the duration of the Win32 call.
    unsafe {
        MoveFileExW(PCWSTR(source.as_ptr()), PCWSTR(destination.as_ptr()), flags)
            .map_err(|_| YivacyError::new(ErrorCode::Io))
    }
}

#[cfg(not(windows))]
fn replace_existing(
    temporary: &std::path::Path,
    target: &std::path::Path,
) -> Result<(), YivacyError> {
    std::fs::rename(temporary, target).map_err(|_| YivacyError::new(ErrorCode::Io))
}

fn align_to_eight(value: usize) -> usize {
    value.saturating_add(7) & !7
}

fn profile_id_hash(id: &str) -> u64 {
    id.bytes().fold(0xcbf29ce484222325u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    })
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
mod tests {
    use super::{
        decode, decode_for_profile, decode_for_profile_with_manifest, encode, encode_for_profile,
        encode_for_profile_with_manifest, load_file, load_with_fallback, HEADER_SIZE,
    };
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    use yivacy_dict::{DictionaryEntry, MemoryDictionary};
    use yivacy_types::ErrorCode;

    fn test_dictionary() -> MemoryDictionary {
        MemoryDictionary::new([
            DictionaryEntry::new("书", "shu", 100),
            DictionaryEntry::new("数", "shu", 90),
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
    fn encoded_pack_has_a_64_byte_header_and_36_byte_section_entry() {
        let bytes = encode(&test_dictionary());
        assert_eq!(
            u16::from_le_bytes(bytes[6..8].try_into().unwrap()) as usize,
            HEADER_SIZE
        );
        assert_eq!(u16::from_le_bytes(bytes[52..54].try_into().unwrap()), 1);
        let section_offset =
            u64::from_le_bytes(bytes[HEADER_SIZE + 4..HEADER_SIZE + 12].try_into().unwrap())
                as usize;
        assert_eq!(section_offset % 8, 0);
        assert_eq!(&bytes[section_offset..][..4], b"{\"te");
        assert_eq!(
            decode(&bytes).expect("pack should decode"),
            test_dictionary()
        );
    }

    #[test]
    fn encoded_pack_round_trips_and_rejects_corruption() {
        let bytes = encode(&test_dictionary());
        let mut corrupt = bytes.clone();
        corrupt[HEADER_SIZE + 8] ^= 0x40; // section offset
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
    fn unknown_versions_are_explicitly_rejected() {
        let mut bytes = encode(&test_dictionary());
        bytes[4] = 2;
        assert_eq!(
            decode(&bytes).err().map(|error| error.code()),
            Some(ErrorCode::UnsupportedPack)
        );
    }

    #[test]
    fn profile_tag_mismatch_is_rejected_before_dictionary_decode() {
        let bytes = encode_for_profile("alt", &test_dictionary());
        assert_eq!(
            decode_for_profile("pinyin", &bytes)
                .err()
                .map(|error| error.code()),
            Some(ErrorCode::UnsupportedPack)
        );
        assert_eq!(
            decode_for_profile("alt", &bytes)
                .expect("matching profile should decode")
                .candidate_count(),
            test_dictionary().candidate_count()
        );
    }

    #[test]
    fn source_manifest_hash_is_embedded_and_checked_when_requested() {
        let dictionary = test_dictionary();
        let expected = [7u8; 32];
        let bytes = encode_for_profile_with_manifest("pinyin", expected, &dictionary);
        assert_eq!(
            decode_for_profile_with_manifest("pinyin", Some(expected), &bytes)
                .expect("matching source manifest should decode"),
            dictionary
        );
        assert_eq!(
            decode_for_profile_with_manifest("pinyin", Some([8u8; 32]), &bytes)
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
            test_dictionary()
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
            test_dictionary()
        );
        let _ = std::fs::remove_file(corrupt_path);
        let _ = std::fs::remove_file(good_path);
    }
}
