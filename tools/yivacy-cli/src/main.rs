#[path = "../../../src/shared/host_file.rs"]
mod host_file;

use std::path::Path;
use yivacy_dict::{built_in_entries, DictionaryEntry, MemoryDictionary};
use yivacy_engine::{default_runtime_config, validate_octagram_file, DataRoot};
use yivacy_rime_import::{import_rime_path, RimeImportReport};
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
            verify_pack(Path::new(file))
        }
        [domain, command, file] if domain == "pack" && command == "inspect" => {
            inspect_pack(Path::new(file))
        }
        [domain, command, file, source_flag, source]
            if domain == "pack" && command == "verify" && source_flag == "--source" =>
        {
            verify_pack_with_source(Path::new(file), Path::new(source))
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
        [domain, command] if domain == "engine" => engine_command(command),
        _ => {
            if args.first().is_some_and(|value| value == "dict") {
                run_dict_extended(&args)
            } else if args.first().is_some_and(|value| value == "model") {
                run_model_extended(&args)
            } else {
                eprintln!("usage: yivacy pack verify|inspect <pack.yvp> [--source <manifest>] | pack build-fixture <pack.yvp> | dict check <entries.jsonl> | dict check <rime.yaml> [--strict] | dict import-rime <path> --out <pack.yvp> [--allow-invalid] | dict import-jsonl <entries.jsonl> <pack.yvp> | model import <source.gram> --data-dir <absolute> [--enable] | user export <db> <json> | user import <db> <json> | benchmark --sizes <list> | tsf register [dll] | tsf unregister | tsf activate | engine status|stop");
                2
            }
        }
    }
}

fn run_model_extended(args: &[String]) -> i32 {
    if args.get(1).map(String::as_str) != Some("import") {
        eprintln!("unsupported model command");
        return 2;
    }
    let Some(source) = args.get(2).map(Path::new) else {
        eprintln!("model import requires a .gram source file");
        return 2;
    };
    let mut data_dir = None;
    let mut enable = false;
    let mut index = 3;
    while index < args.len() {
        match args[index].as_str() {
            "--data-dir" if data_dir.is_none() => {
                let Some(value) = args.get(index + 1) else {
                    eprintln!("model import --data-dir requires an absolute path");
                    return 2;
                };
                data_dir = Some(Path::new(value));
                index += 2;
            }
            "--enable" if !enable => {
                enable = true;
                index += 1;
            }
            other => {
                eprintln!("unsupported model import argument: {other}");
                return 2;
            }
        }
    }
    let Some(data_dir) = data_dir else {
        eprintln!("model import requires --data-dir <absolute>");
        return 2;
    };
    let Ok(root) = DataRoot::from_path(data_dir) else {
        eprintln!("model import requires an absolute data directory");
        return 2;
    };
    if let Err(error) = validate_octagram_file(source) {
        eprintln!(
            "Octagram model validation failed for {} ({})",
            source.display(),
            error.code().as_u32()
        );
        return if error.code() == ErrorCode::Io { 4 } else { 3 };
    }
    if root.ensure_layout().is_err() {
        eprintln!("model data directory could not be created");
        return 4;
    }

    let mut config = if enable {
        match root.read_runtime_config() {
            Ok(Some(config)) => Some(config),
            Ok(None) => match default_runtime_config() {
                Ok(config) => Some(config),
                Err(_) => {
                    eprintln!("default runtime config could not be created");
                    return 4;
                }
            },
            Err(_) => {
                eprintln!("runtime config could not be read");
                return 4;
            }
        }
    } else {
        None
    };
    let next_generation = if let Some(config) = config.as_ref() {
        match config.generation.checked_add(1) {
            Some(generation) => Some(generation),
            None => {
                eprintln!("runtime config generation is exhausted");
                return 4;
            }
        }
    } else {
        None
    };

    let id = match next_octagram_import_id(&root) {
        Ok(id) => id,
        Err(()) => {
            eprintln!("no available imported Octagram model id");
            return 4;
        }
    };
    let name = source
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.trim().is_empty() && name.chars().count() <= 256)
        .unwrap_or_else(|| "Octagram model".to_owned());
    if root.stage_octagram_model(source, &id, &name).is_err() {
        eprintln!("Octagram model could not be staged in the data directory");
        return 4;
    }
    if let (Some(config), Some(generation)) = (config.as_mut(), next_generation) {
        config.generation = generation;
        config.octagram_model_id = Some(id.clone());
        if root.write_runtime_config(config).is_err() {
            eprintln!("Octagram model was staged, but runtime config could not be written");
            return 4;
        }
    }
    println!(
        "imported Octagram model {name:?} as {id}{}",
        if enable { " and enabled it" } else { "" }
    );
    0
}

fn next_octagram_import_id(root: &DataRoot) -> Result<String, ()> {
    let entries = std::fs::read_dir(root.octagram_models_dir()).map_err(|_| ())?;
    let used: std::collections::BTreeSet<_> = entries
        .map(|entry| {
            entry
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .map_err(|_| ())
        })
        .collect::<Result<_, _>>()?;
    let mut serial = 1u64;
    loop {
        let id = format!("import-{serial}");
        if !used.contains(&id) {
            return Ok(id);
        }
        serial = serial.checked_add(1).ok_or(())?;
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
            let strict = args.iter().any(|arg| arg == "--strict");
            check_rime(Path::new(input), strict)
        }
        Some("import-rime") => {
            let Some(input) = args.get(2) else {
                return 2;
            };
            let Some(output) = option_value(args, "--out") else {
                eprintln!("dict import-rime requires --out <pack.yvp>");
                return 2;
            };
            let allow_invalid = args.iter().any(|arg| arg == "--allow-invalid");
            import_rime(Path::new(input), Path::new(&output), allow_invalid)
        }
        _ => 2,
    }
}

fn option_value(args: &[String], key: &str) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == key)
        .map(|pair| pair[1].clone())
}

fn load_rime(path: &Path) -> Result<RimeImportReport, i32> {
    import_rime_path(path).map_err(|error| {
        eprintln!("dictionary import failed ({})", error.code().as_u32());
        if error.code() == ErrorCode::Io {
            4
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

fn check_rime(path: &Path, strict: bool) -> i32 {
    let report = match load_rime(path) {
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

fn import_rime(input: &Path, output: &Path, allow_invalid: bool) -> i32 {
    let report = match load_rime(input) {
        Ok(report) => report,
        Err(code) => return code,
    };
    print_rime_diagnostics(&report);
    if report.has_errors(true) && !allow_invalid {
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
    let pack = match yivacy_compile::compile_with_manifest(manifest_hash, &report.dictionary) {
        Ok(pack) => pack,
        Err(error) => {
            eprintln!(
                "dictionary pack compilation failed ({})",
                error.code().as_u32()
            );
            return 10;
        }
    };
    if host_file::write_atomic(output, &pack).is_err() {
        eprintln!("dictionary pack write failed");
        return 4;
    }
    let manifest_path = output.with_extension("manifest.json");
    if host_file::write_atomic(&manifest_path, &manifest).is_err() {
        eprintln!("manifest write failed");
        return 4;
    }
    println!(
        "imported {} rows into a verified pack",
        report.manifest.entry_count
    );
    0
}

fn verify_pack(path: &Path) -> i32 {
    match load_pack(path) {
        Ok(dictionary) => {
            println!("{{\"candidate_count\":{}}}", dictionary.len());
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

fn verify_pack_with_source(path: &Path, manifest: &Path) -> i32 {
    let bytes = match std::fs::read(manifest) {
        Ok(bytes) => bytes,
        Err(_) => {
            eprintln!("source manifest could not be read");
            return 4;
        }
    };
    use sha2::{Digest, Sha256};
    let expected: [u8; 32] = Sha256::digest(bytes).into();
    match yivacy_pack::load_file_with_manifest(Some(expected), path) {
        Ok(dictionary) => {
            println!("{{\"candidate_count\":{}}}", dictionary.len());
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

fn inspect_pack(path: &Path) -> i32 {
    match load_pack(path) {
        Ok(dictionary) => {
            let prefix = hash_prefix(path).unwrap_or_else(|| "unknown".to_owned());
            println!(
                "{{\"candidate_count\":{},\"hash_prefix\":\"{}\"}}",
                dictionary.len(),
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
    let bytes = match yivacy_compile::compile(&built_in_entries()) {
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
    let bytes = match yivacy_compile::compile(&dictionary) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!(
                "dictionary pack compilation failed ({})",
                error.code().as_u32()
            );
            return 10;
        }
    };
    match host_file::write_atomic(output, &bytes) {
        Ok(()) => {
            println!(
                "imported {} rows into a verified pack",
                dictionary.candidate_count()
            );
            0
        }
        Err(_) => {
            eprintln!("dictionary pack write failed");
            4
        }
    }
}

fn export_user_data(database: &Path, output: &Path) -> i32 {
    let store = match LearningStore::open(database) {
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
    let store = match LearningStore::open(database) {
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

fn load_pack(path: &Path) -> Result<Vec<DictionaryEntry>, ErrorCode> {
    yivacy_pack::load_file(path).map_err(|error| error.code())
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
            yivacy_dict::DictionaryEntry::from_syllables(
                format!("词{index}"),
                ["ci"],
                index % 10_000,
            )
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
fn engine_command(command: &str) -> i32 {
    #[cfg(windows)]
    {
        use std::time::Duration;
        use yivacy_ipc::engine::{EngineRequest, EngineResponse};
        use yivacy_tsf::engine_client::EngineClient;

        let client = match EngineClient::start("yivacy-cli") {
            Ok(client) => client,
            Err(error) => {
                eprintln!("engine client startup failed ({error})");
                return 2;
            }
        };
        if !client.wait_connected(Duration::from_millis(500)) {
            eprintln!("no engine is listening on the Named Pipe");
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
                println!("engine shutdown requested on the Named Pipe");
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
        let _ = command;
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

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::Digest;

    fn temporary_root(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "yivacy-cli-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock should be after epoch")
                .as_nanos()
        ))
    }

    fn valid_grammar_bytes() -> Vec<u8> {
        let mut bytes = vec![0u8; 52];
        const FORMAT: &[u8] = b"Rime::Grammar/1.0";
        bytes[..FORMAT.len()].copy_from_slice(FORMAT);
        bytes[36..40].copy_from_slice(&2u32.to_le_bytes());
        bytes[40..44].copy_from_slice(&4i32.to_le_bytes());
        bytes[48..52].copy_from_slice(&1u32.to_le_bytes());
        bytes
    }

    #[test]
    fn model_import_stages_without_changing_existing_config_unless_enabled() {
        let path = temporary_root("model-import");
        std::fs::create_dir_all(&path).expect("test root should be created");
        let source = path.join("user-grammar.gram");
        std::fs::write(&source, valid_grammar_bytes()).expect("grammar should be written");
        let data_dir = path.join("profile");
        let root = DataRoot::from_path(&data_dir).expect("profile path is absolute");

        assert_eq!(
            run_model_extended(&[
                "model".to_owned(),
                "import".to_owned(),
                source.to_string_lossy().into_owned(),
                "--data-dir".to_owned(),
                data_dir.to_string_lossy().into_owned(),
            ]),
            0
        );
        assert_eq!(root.read_runtime_config().unwrap(), None);
        assert_eq!(
            std::fs::read(root.octagram_model("import-1").unwrap()).unwrap(),
            valid_grammar_bytes()
        );
        let metadata: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root.octagram_model_metadata("import-1").unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(metadata, serde_json::json!({"name": "user-grammar"}));

        let mut existing = yivacy_engine::RuntimeConfig::default();
        existing.generation = 12;
        existing.dictionary_ids = vec!["my-dictionary".to_owned()];
        existing.learning_enabled = false;
        existing.log_level = "info".to_owned();
        root.write_runtime_config(&existing).unwrap();

        assert_eq!(
            run_model_extended(&[
                "model".to_owned(),
                "import".to_owned(),
                source.to_string_lossy().into_owned(),
                "--data-dir".to_owned(),
                data_dir.to_string_lossy().into_owned(),
            ]),
            0
        );
        assert_eq!(root.read_runtime_config().unwrap(), Some(existing.clone()));

        assert_eq!(
            run_model_extended(&[
                "model".to_owned(),
                "import".to_owned(),
                source.to_string_lossy().into_owned(),
                "--data-dir".to_owned(),
                data_dir.to_string_lossy().into_owned(),
                "--enable".to_owned(),
            ]),
            0
        );
        let enabled = root.read_runtime_config().unwrap().unwrap();
        assert_eq!(enabled.generation, 13);
        assert_eq!(enabled.octagram_model_id.as_deref(), Some("import-3"));
        assert_eq!(enabled.dictionary_ids, existing.dictionary_ids);
        assert_eq!(enabled.learning_enabled, existing.learning_enabled);
        assert_eq!(enabled.log_level, existing.log_level);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn invalid_model_import_does_not_create_a_profile() {
        let path = temporary_root("invalid-model-import");
        std::fs::create_dir_all(&path).expect("test root should be created");
        let source = path.join("invalid.gram");
        std::fs::write(&source, b"not an Octagram model").expect("invalid model should be written");
        let data_dir = path.join("profile");

        assert_eq!(
            run_model_extended(&[
                "model".to_owned(),
                "import".to_owned(),
                source.to_string_lossy().into_owned(),
                "--data-dir".to_owned(),
                data_dir.to_string_lossy().into_owned(),
            ]),
            3
        );
        assert!(!data_dir.exists());
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn rime_import_writes_a_single_version_yvp_pack() {
        let root = temporary_root("rime-import");
        std::fs::create_dir_all(&root).expect("test root should be created");
        let source = root.join("fixture.dict.yaml");
        let output = root.join("fixture.yvp");
        std::fs::write(
            &source,
            "---\nname: fixture\ncolumns: [text, code, weight]\n...\n书 shu 100\n",
        )
        .expect("Rime fixture should be written");

        assert_eq!(import_rime(&source, &output, false), 0);
        let pack = std::fs::read(&output).expect("YVP pack should be written");
        assert_eq!(&pack[..4], b"YVP\0");
        assert_eq!(u16::from_le_bytes(pack[4..6].try_into().unwrap()), 1);
        let entries_offset = u64::from_le_bytes(pack[66..74].try_into().unwrap()) as usize;
        assert_eq!(entries_offset, 104);

        let manifest_path = output.with_extension("manifest.json");
        let manifest_bytes =
            std::fs::read(&manifest_path).expect("Rime manifest should be written");
        let manifest: serde_json::Value =
            serde_json::from_slice(&manifest_bytes).expect("manifest should be JSON");
        assert!(manifest.get("format_version").is_none());
        assert!(manifest.get("importer_version").is_none());
        let manifest_hash: [u8; 32] = sha2::Sha256::digest(&manifest_bytes).into();
        let entries = yivacy_pack::load_file_with_manifest(Some(manifest_hash), &output)
            .expect("new YVP layout should verify with the Rime manifest");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].text, "书");

        let _ = std::fs::remove_dir_all(root);
    }
}
