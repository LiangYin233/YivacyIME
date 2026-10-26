use crate::host_file;
use std::path::Path;
use yivacy_dict::{built_in_entries, MemoryDictionary};
use yivacy_types::ErrorCode;

pub(super) fn verify_pack(path: &Path) -> i32 {
    match load_pack(path) {
        Ok(dictionary) => {
            println!("{{\"candidate_count\":{}}}", dictionary.candidate_count());
            0
        }
        Err(code) => {
            eprintln!(
                "pack verification failed: {} ({})",
                format_error(code),
                code.as_u32()
            );
            if code == ErrorCode::Io {
                4
            } else {
                5
            }
        }
    }
}

pub(super) fn verify_pack_with_source(path: &Path, manifest: &Path) -> i32 {
    let bytes = match std::fs::read(manifest) {
        Ok(bytes) => bytes,
        Err(_) => {
            eprintln!("source manifest could not be read");
            return 4;
        }
    };
    use sha2::{Digest, Sha256};
    let expected: [u8; 32] = Sha256::digest(bytes).into();
    match yivacy_dict::pack::load_file_with_manifest(Some(expected), path) {
        Ok(dictionary) => {
            println!("{{\"candidate_count\":{}}}", dictionary.candidate_count());
            0
        }
        Err(error) => {
            eprintln!(
                "pack verification failed: {} ({})",
                format_error(error.code()),
                error.code().as_u32()
            );
            if error.code() == ErrorCode::Io {
                4
            } else {
                5
            }
        }
    }
}

pub(super) fn inspect_pack(path: &Path) -> i32 {
    match load_pack(path) {
        Ok(dictionary) => {
            let prefix = hash_prefix(path).unwrap_or_else(|| "unknown".to_owned());
            println!(
                "{{\"candidate_count\":{},\"hash_prefix\":\"{}\"}}",
                dictionary.candidate_count(),
                prefix
            );
            0
        }
        Err(code) => {
            eprintln!(
                "pack inspection failed: {} ({})",
                format_error(code),
                code.as_u32()
            );
            if code == ErrorCode::Io {
                4
            } else {
                5
            }
        }
    }
}

pub(super) fn build_fixture(path: &Path) -> i32 {
    let bytes = match yivacy_dict::pack::compile(&built_in_entries()) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("pack compilation failed ({})", error.code().as_u32());
            return 10;
        }
    };
    match host_file::write_atomic(path, &bytes) {
        Ok(()) => {
            println!("built verified fixture pack at {}", path.display());
            0
        }
        Err(_) => {
            eprintln!("pack write failed");
            4
        }
    }
}

fn load_pack(path: &Path) -> Result<MemoryDictionary, ErrorCode> {
    yivacy_dict::pack::load_file(path).map_err(|error| error.code())
}

fn hash_prefix(path: &Path) -> Option<String> {
    use sha2::Digest;
    let bytes = std::fs::read(path).ok()?;
    let digest = sha2::Sha256::digest(bytes);
    Some(
        digest[..6]
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect(),
    )
}

fn format_error(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::Io => "io",
        ErrorCode::CorruptPack => "corrupt_pack",
        ErrorCode::UnsupportedPack => "unsupported_pack",
        _ => "invalid_pack",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    include!("tests.rs");
    tests!(pack);
}
