use std::path::Path;
use yivacy_dict::{built_in_entries, MemoryDictionary};
use yivacy_types::ErrorCode;

fn main() {
    let code = run(std::env::args().skip(1).collect());
    if code != 0 {
        std::process::exit(code);
    }
}

fn run(args: Vec<String>) -> i32 {
    match args.as_slice() {
        [domain, command, file] if domain == "pack" && command == "verify" => {
            verify_pack(Path::new(file))
        }
        [domain, command, file] if domain == "pack" && command == "inspect" => {
            inspect_pack(Path::new(file))
        }
        [domain, command, output] if domain == "pack" && command == "build-fixture" => {
            build_fixture(Path::new(output))
        }
        [domain, command, file] if domain == "dict" && command == "check" => {
            check_jsonl(Path::new(file))
        }
        [domain, command, input, output] if domain == "dict" && command == "import-jsonl" => {
            import_jsonl(Path::new(input), Path::new(output))
        }
        [command, flag, sizes] if command == "benchmark" && flag == "--sizes" => benchmark(sizes),
        [domain, command] if domain == "tsf" && command == "register" => tsf_registration(true),
        [domain, command] if domain == "tsf" && command == "unregister" => tsf_registration(false),
        _ => {
            eprintln!("usage: yivacy pack verify|inspect <pack.yvp> | pack build-fixture <pack.yvp> | dict check <entries.jsonl> | dict import-jsonl <entries.jsonl> <pack.yvp> | benchmark --sizes <list> | tsf register|unregister");
            2
        }
    }
}

fn verify_pack(path: &Path) -> i32 {
    match load_pack(path) {
        Ok(dictionary) => {
            println!(
                "{{\"format_version\":1,\"candidate_count\":{}}}",
                dictionary.candidate_count()
            );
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

fn inspect_pack(path: &Path) -> i32 {
    match load_pack(path) {
        Ok(dictionary) => {
            let prefix = hash_prefix(path).unwrap_or_else(|| "unknown".to_owned());
            println!(
                "{{\"format_version\":1,\"candidate_count\":{},\"hash_prefix\":\"{}\"}}",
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

fn build_fixture(path: &Path) -> i32 {
    match yivacy_compile::compile_atomic(path, &built_in_entries()) {
        Ok(()) => {
            println!("built verified fixture pack at {}", path.display());
            0
        }
        Err(error) => {
            eprintln!("pack compilation failed ({})", error.code().as_u32());
            if error.code() == ErrorCode::Io {
                4
            } else {
                10
            }
        }
    }
}

fn check_jsonl(path: &Path) -> i32 {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(_) => {
            eprintln!("dictionary input could not be read");
            return 4;
        }
    };
    match MemoryDictionary::from_jsonl(&contents) {
        Ok(dictionary) => {
            println!("checked {} candidate rows", dictionary.candidate_count());
            0
        }
        Err(error) => {
            eprintln!("dictionary input is malformed ({})", error.code().as_u32());
            3
        }
    }
}

fn import_jsonl(input: &Path, output: &Path) -> i32 {
    let contents = match std::fs::read_to_string(input) {
        Ok(contents) => contents,
        Err(_) => {
            eprintln!("dictionary input could not be read");
            return 4;
        }
    };
    let dictionary = match MemoryDictionary::from_jsonl(&contents) {
        Ok(dictionary) => dictionary,
        Err(error) => {
            eprintln!("dictionary input is malformed ({})", error.code().as_u32());
            return 3;
        }
    };
    match yivacy_compile::compile_atomic(output, &dictionary) {
        Ok(()) => {
            println!(
                "imported {} rows into a verified pack",
                dictionary.candidate_count()
            );
            0
        }
        Err(error) => {
            eprintln!("dictionary pack write failed ({})", error.code().as_u32());
            if error.code() == ErrorCode::Io {
                4
            } else {
                10
            }
        }
    }
}

fn load_pack(path: &Path) -> Result<MemoryDictionary, ErrorCode> {
    let bytes = std::fs::read(path).map_err(|_| ErrorCode::Io)?;
    yivacy_pack::decode(&bytes).map_err(|error| error.code())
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

fn benchmark(sizes: &str) -> i32 {
    let sizes: Vec<&str> = sizes.split(',').collect();
    if sizes.iter().any(|size| {
        !matches!(
            *size,
            "100k" | "500k" | "1m" | "100000" | "500000" | "1000000"
        )
    }) {
        eprintln!("benchmark sizes must use 100k,500k,1m aliases");
        return 2;
    }
    for size in sizes {
        println!("benchmark_size={size} status=not_implemented reason=synthetic_pack_generation_is_scheduled_for_m2");
    }
    0
}

fn tsf_registration(register: bool) -> i32 {
    #[cfg(windows)]
    {
        let result = if register {
            yivacy_tsf::register_current_user()
        } else {
            yivacy_tsf::unregister_current_user()
        };
        match result {
            Ok(()) => {
                println!(
                    "TSF profile {} succeeded",
                    if register {
                        "registration"
                    } else {
                        "unregistration"
                    }
                );
                0
            }
            Err(error) => {
                eprintln!(
                    "TSF profile {} failed (HRESULT 0x{:08x})",
                    if register {
                        "registration"
                    } else {
                        "unregistration"
                    },
                    error.code().0 as u32
                );
                4
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = register;
        eprintln!("TSF profile registration requires a Windows host");
        2
    }
}
