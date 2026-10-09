use std::path::Path;
use yivacy_dict::{built_in_entries, import_rime_path, MemoryDictionary, RimeImportReport};
use yivacy_types::ErrorCode;
use yivacy_user::LearningStore;

fn main() {
    let code = run(std::env::args().skip(1).collect());
    if code != 0 {
        std::process::exit(code);
    }
}

fn run(args: Vec<String>) -> i32 {
    match args.as_slice() {
        [domain, command, file] if domain == "pack" && command == "verify" => {
            verify_pack(Path::new(file), "pinyin")
        }
        [domain, command, file] if domain == "pack" && command == "inspect" => {
            inspect_pack(Path::new(file), "pinyin")
        }
        [domain, command, file, flag, profile]
            if domain == "pack"
                && (command == "verify" || command == "inspect")
                && flag == "--profile" =>
        {
            if command == "verify" {
                verify_pack(Path::new(file), profile)
            } else {
                inspect_pack(Path::new(file), profile)
            }
        }
        [domain, command, file, source_flag, source]
            if domain == "pack" && command == "verify" && source_flag == "--source" =>
        {
            verify_pack_with_source(Path::new(file), "pinyin", Path::new(source))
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
        [domain, command, database, output] if domain == "user" && command == "export" => {
            export_user_data(Path::new(database), Path::new(output))
        }
        [domain, command, database, input] if domain == "user" && command == "import" => {
            import_user_data(Path::new(database), Path::new(input))
        }
        [command, flag, sizes] if command == "benchmark" && flag == "--sizes" => benchmark(sizes),
        [domain, command, dll_path] if domain == "tsf" && command == "register" => {
            tsf_registration(true, Some(Path::new(dll_path)))
        }
        [domain, command] if domain == "tsf" && command == "register" => {
            tsf_registration(true, None)
        }
        [domain, command] if domain == "tsf" && command == "unregister" => {
            tsf_registration(false, None)
        }
        [domain, command] if domain == "tsf" && command == "activate" => tsf_activate(),
        [domain, command, flag, pipe] if domain == "engine" && flag == "--pipe" => {
            engine_command(command, Some(pipe))
        }
        [domain, command] if domain == "engine" => engine_command(command, None),
        _ => {
            if args.first().is_some_and(|value| value == "dict") {
                run_dict_extended(&args)
            } else {
                eprintln!("usage: yivacy pack verify|inspect <pack.yvp> [--profile <id>] [--source <manifest>] | pack build-fixture <pack.yvp> | dict check <entries.jsonl> | dict check <rime.yaml> --profile <id> [--strict] | dict import-rime <path> --profile <id> --out <pack.yvp> | dict import-jsonl <entries.jsonl> <pack.yvp> | user export <db> <json> | user import <db> <json> | benchmark --sizes <list> | tsf register [dll] | tsf unregister | tsf activate | engine status|stop [--pipe <name>]");
                2
            }
        }
    }
}

fn run_dict_extended(args: &[String]) -> i32 {
    match args.get(1).map(String::as_str) {
        Some("check") => {
            let Some(input) = args.get(2) else {
                return 2;
            };
            if !input.ends_with(".yaml") && !input.ends_with(".yml") && !Path::new(input).is_dir() {
                return check_jsonl(Path::new(input));
            }
            let Some(profile) = option_value(args, "--profile") else {
                eprintln!("dict check requires --profile <id>");
                return 2;
            };
            let strict = args.iter().any(|arg| arg == "--strict");
            check_rime(Path::new(input), &profile, strict)
        }
        Some("import-rime") => {
            let Some(input) = args.get(2) else {
                return 2;
            };
            let Some(profile) = option_value(args, "--profile") else {
                eprintln!("dict import-rime requires --profile <id>");
                return 2;
            };
            let Some(output) = option_value(args, "--out") else {
                eprintln!("dict import-rime requires --out <pack.yvp>");
                return 2;
            };
            import_rime(Path::new(input), &profile, Path::new(&output))
        }
        _ => 2,
    }
}

fn option_value(args: &[String], key: &str) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == key)
        .map(|pair| pair[1].clone())
}

fn load_rime(path: &Path, profile: &str) -> Result<RimeImportReport, i32> {
    import_rime_path(path, profile).map_err(|error| {
        eprintln!("dictionary import failed ({})", error.code().as_u32());
        if error.code() == ErrorCode::Io {
            4
        } else if error.code() == ErrorCode::UnsupportedProfile {
            2
        } else {
            3
        }
    })
}

fn print_rime_diagnostics(report: &RimeImportReport) {
    for diagnostic in &report.diagnostics {
        eprintln!(
            "{}:{}: {:?}: {}",
            diagnostic.file, diagnostic.line, diagnostic.severity, diagnostic.message
        );
    }
}

fn check_rime(path: &Path, profile: &str, strict: bool) -> i32 {
    let report = match load_rime(path, profile) {
        Ok(report) => report,
        Err(code) => return code,
    };
    print_rime_diagnostics(&report);
    if report.has_errors(strict) {
        return 3;
    }
    println!(
        "checked {} candidate rows (warnings={}, errors={})",
        report.manifest.entry_count, report.manifest.warning_count, report.manifest.error_count
    );
    0
}

fn import_rime(input: &Path, profile: &str, output: &Path) -> i32 {
    let report = match load_rime(input, profile) {
        Ok(report) => report,
        Err(code) => return code,
    };
    print_rime_diagnostics(&report);
    if report.has_errors(true) {
        return 3;
    }
    let manifest = match report.manifest_bytes() {
        Ok(manifest) => manifest,
        Err(error) => {
            eprintln!("manifest generation failed ({})", error.code().as_u32());
            return 10;
        }
    };
    let manifest_hash = match report.manifest_hash() {
        Ok(hash) => hash,
        Err(error) => {
            eprintln!("manifest hashing failed ({})", error.code().as_u32());
            return 10;
        }
    };
    if let Err(error) = yivacy_compile::compile_atomic_for_profile_with_manifest(
        profile,
        manifest_hash,
        output,
        &report.dictionary,
    ) {
        eprintln!("dictionary pack write failed ({})", error.code().as_u32());
        return if error.code() == ErrorCode::Io { 4 } else { 10 };
    }
    let manifest_path = output.with_extension("manifest.json");
    if atomic_write(&manifest_path, &manifest).is_err() {
        eprintln!("manifest write failed");
        return 4;
    }
    println!(
        "imported {} rows into a verified pack",
        report.manifest.entry_count
    );
    0
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), std::io::Error> {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQUENCE: AtomicU64 = AtomicU64::new(1);
    let parent = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)?;
    let file_name = path.file_name().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "missing output filename")
    })?;
    let temporary = parent.join(format!(
        ".{}.{}.tmp",
        file_name.to_string_lossy(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        use std::io::Write;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        replace_file(&temporary, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    result
}

#[cfg(windows)]
fn replace_file(source: &Path, target: &Path) -> Result<(), std::io::Error> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let target: Vec<u16> = target.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        MoveFileExW(
            PCWSTR(source.as_ptr()),
            PCWSTR(target.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|_| std::io::Error::last_os_error())
}

#[cfg(not(windows))]
fn replace_file(source: &Path, target: &Path) -> Result<(), std::io::Error> {
    std::fs::rename(source, target)
}

fn verify_pack(path: &Path, profile: &str) -> i32 {
    match load_pack(path, profile) {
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

fn verify_pack_with_source(path: &Path, profile: &str, manifest: &Path) -> i32 {
    let bytes = match std::fs::read(manifest) {
        Ok(bytes) => bytes,
        Err(_) => {
            eprintln!("source manifest could not be read");
            return 4;
        }
    };
    use sha2::{Digest, Sha256};
    let expected: [u8; 32] = Sha256::digest(bytes).into();
    match yivacy_pack::load_file_for_profile_with_manifest(profile, Some(expected), path) {
        Ok(dictionary) => {
            println!(
                "{{\"format_version\":1,\"candidate_count\":{}}}",
                dictionary.candidate_count()
            );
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

fn inspect_pack(path: &Path, profile: &str) -> i32 {
    match load_pack(path, profile) {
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

fn export_user_data(database: &Path, output: &Path) -> i32 {
    let mut store = match LearningStore::open(database) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("user data open failed ({})", error.code().as_u32());
            return 4;
        }
    };
    let bytes = match store.export_json() {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("user data export failed ({})", error.code().as_u32());
            return 4;
        }
    };
    let temporary = output.with_extension("json.tmp");
    if std::fs::write(&temporary, &bytes).is_err() || std::fs::rename(&temporary, output).is_err() {
        let _ = std::fs::remove_file(&temporary);
        eprintln!("user data export could not be written");
        return 4;
    }
    println!("exported user data to {}", output.display());
    0
}

fn import_user_data(database: &Path, input: &Path) -> i32 {
    let bytes = match std::fs::read(input) {
        Ok(bytes) => bytes,
        Err(_) => {
            eprintln!("user data import could not be read");
            return 4;
        }
    };
    let mut store = match LearningStore::open(database) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("user data open failed ({})", error.code().as_u32());
            return 4;
        }
    };
    if let Err(error) = store.import_json(&bytes) {
        eprintln!("user data import failed ({})", error.code().as_u32());
        return if matches!(error.code(), ErrorCode::Parse | ErrorCode::UnsupportedPack) {
            3
        } else {
            4
        };
    }
    println!("imported user data");
    0
}

fn load_pack(path: &Path, profile: &str) -> Result<MemoryDictionary, ErrorCode> {
    yivacy_profile::InputProfile::builtin(profile).map_err(|error| error.code())?;
    yivacy_pack::load_file_for_profile(profile, path).map_err(|error| error.code())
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
        let count = match size {
            "100k" | "100000" => 100_000,
            "500k" | "500000" => 500_000,
            "1m" | "1000000" => 1_000_000,
            _ => unreachable!("size was validated above"),
        };
        let build_start = std::time::Instant::now();
        let dictionary = MemoryDictionary::new((0..count).map(|index| {
            yivacy_dict::DictionaryEntry::new(format!("词{index}"), "ci", index % 10_000)
        }));
        let build_ms = build_start.elapsed().as_secs_f64() * 1000.0;
        let lookup_start = std::time::Instant::now();
        let candidates = dictionary.lookup("ci", 64);
        let lookup_us = lookup_start.elapsed().as_secs_f64() * 1_000_000.0;
        let top_text = candidates
            .first()
            .map(|candidate| candidate.text.as_str())
            .unwrap_or("");
        println!(
            "{{\"benchmark_size\":\"{size}\",\"entries\":{},\"build_ms\":{build_ms:.3},\"lookup_us\":{lookup_us:.3},\"top_text\":{}}}",
            dictionary.candidate_count(),
            serde_json::to_string(top_text).expect("synthetic text is JSON-safe")
        );
    }
    0
}

/// Reports or stops the algorithm backend process over the engine channel.
fn engine_command(command: &str, pipe: Option<&str>) -> i32 {
    #[cfg(windows)]
    {
        use std::time::Duration;
        use yivacy_ipc::engine::{EngineRequest, EngineResponse, ENGINE_PIPE_NAME};
        use yivacy_tsf::engine_client::EngineClient;

        let pipe_name = pipe.unwrap_or(ENGINE_PIPE_NAME).to_owned();
        let client = match EngineClient::start("yivacy-cli", Some(pipe_name.clone())) {
            Ok(client) => client,
            Err(error) => {
                eprintln!("engine client startup failed ({error})");
                return 2;
            }
        };
        if !client.wait_connected(Duration::from_millis(500)) {
            eprintln!("no engine is listening on {pipe_name}");
            return 5;
        }
        let request = match command {
            "status" => EngineRequest::Status,
            "stop" => EngineRequest::Shutdown,
            other => {
                eprintln!("unsupported engine command: {other} (expected status or stop)");
                return 2;
            }
        };
        match client.request(&request) {
            Ok(EngineResponse::Status(status)) => {
                match serde_json::to_string_pretty(&status.status) {
                    Ok(json) => {
                        println!("{json}");
                        0
                    }
                    Err(_) => 2,
                }
            }
            Ok(EngineResponse::Shutdown) => {
                println!("engine shutdown requested on {pipe_name}");
                0
            }
            Ok(other) => {
                eprintln!("unexpected engine response: {other:?}");
                5
            }
            Err(error) => {
                eprintln!("engine {command} failed: {error}");
                5
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (command, pipe);
        eprintln!("engine commands require a Windows host");
        2
    }
}

fn tsf_activate() -> i32 {
    #[cfg(windows)]
    {
        match yivacy_tsf::activate_current_user() {
            Ok(()) => {
                println!("TSF profile activation succeeded");
                0
            }
            Err(error) => {
                eprintln!(
                    "TSF profile activation failed (HRESULT 0x{:08x})",
                    error.code().0 as u32
                );
                4
            }
        }
    }
    #[cfg(not(windows))]
    {
        eprintln!("TSF profile activation requires a Windows host");
        2
    }
}

fn tsf_registration(register: bool, dll_path: Option<&Path>) -> i32 {
    #[cfg(windows)]
    {
        let result = if register {
            dll_path.map_or_else(
                yivacy_tsf::register_current_user,
                yivacy_tsf::register_current_user_at,
            )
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
        let _ = dll_path;
        eprintln!("TSF profile registration requires a Windows host");
        2
    }
}
