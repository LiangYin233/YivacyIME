use crate::host_file;
use std::path::Path;
use yivacy_dict::built_in_entries;
use yivacy_types::ErrorCode;

pub(super) fn verify_pack(path: &Path) -> i32 {
    match yivacy_dict::pack::load_file(path) {
        Ok(dictionary) => {
            println!("{{\"candidate_count\":{}}}", dictionary.candidate_count());
            0
        }
        Err(error) => {
            let code = error.code();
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

pub(super) fn build_fixture(path: &Path) -> i32 {
    let bytes = yivacy_dict::pack::encode(&built_in_entries());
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
