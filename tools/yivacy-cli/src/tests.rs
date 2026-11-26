use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

/// Runs the CLI against `args` as if typed after the program name.
pub(crate) fn run_args(args: &[&str]) -> i32 {
    crate::run(
        std::iter::once("yivacy")
            .chain(args.iter().copied())
            .map(Into::into),
    )
}

pub(crate) struct TempDir(pub(crate) PathBuf);

impl TempDir {
    pub(crate) fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "yivacy-cli-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("cli temp directory should exist");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

macro_rules! yivacy_tests {
    (main) => {
        #[test]
        fn rejects_missing_or_unknown_cli_commands_with_usage_code() {
            use crate::tests::run_args;

            assert_eq!(run_args(&[]), 2);
            assert_eq!(run_args(&["unknown"]), 2);
            assert_eq!(run_args(&["user", "export"]), 2);
            assert_eq!(run_args(&["benchmark", "--sizes", "bad"]), 2);
        }
    };

    (benchmark) => {
        use super::*;

        #[test]
        fn benchmark_parses_size_aliases_and_rejects_invalid_lists() {
            for (label, count) in [("100k", 100_000), ("500k", 500_000), ("1m", 1_000_000)] {
                assert_eq!(
                    parse_size(label),
                    Ok(BenchmarkSize {
                        label: label.to_owned(),
                        count
                    })
                );
            }
            assert!(parse_size("50k").is_err());
        }
    };

    (dictionary) => {
        use super::*;
        use crate::tests::{run_args, TempDir};
        use yivacy_dict::MemoryDictionary;

        #[test]
        fn dict_check_and_build_produce_expected_exit_codes_and_artifacts() {
            let dir = TempDir::new("dict");
            let src = dir.0.join("src");
            let out = dir.0.join("out");
            std::fs::create_dir_all(&src).unwrap();
            std::fs::create_dir_all(&out).unwrap();

            let dict = src.join("sample.dict.yaml");
            std::fs::write(&dict, "---\nname: sample\n...\n你好\tni hao\t10\n").unwrap();

            assert_eq!(run_args(&["dict", "check", "--strict"]), 2);
            assert_eq!(run_args(&["dict", "check", dict.to_str().unwrap()]), 0);
            assert_eq!(
                run_args(&[
                    "dict",
                    "build",
                    "--source",
                    src.to_str().unwrap(),
                    "--out",
                    out.to_str().unwrap(),
                ]),
                0
            );
            assert!(out.join(IMAGE_FILE).is_file());
            assert!(out.join(MANIFEST_FILE).is_file());
            let image =
                MemoryDictionary::from_bytes(std::fs::read(out.join(IMAGE_FILE)).unwrap()).unwrap();
            assert_eq!(image.lookup("nihao", 5).next().unwrap().text(), "你好");

            // Invalid weight or unsupported-char code warns and skips, failing only under --strict; empty code fails with exit code 3.
            let warn_only = dir.0.join("warn.dict.yaml");
            std::fs::write(&warn_only, "---\nname: warn\n...\n坏权\thuai\t-1\n").unwrap();
            assert_eq!(run_args(&["dict", "check", warn_only.to_str().unwrap()]), 0);
            assert_eq!(
                run_args(&["dict", "check", warn_only.to_str().unwrap(), "--strict"]),
                3
            );

            let unsupported_code = dir.0.join("unsupported_code.dict.yaml");
            std::fs::write(
                &unsupported_code,
                "---\nname: unsupported_code\n...\n坏码\thuai1\t10\n",
            )
            .unwrap();
            assert_eq!(
                run_args(&["dict", "check", unsupported_code.to_str().unwrap()]),
                0
            );
            assert_eq!(
                run_args(&[
                    "dict",
                    "check",
                    unsupported_code.to_str().unwrap(),
                    "--strict",
                ]),
                3
            );

            let broken = dir.0.join("broken.dict.yaml");
            std::fs::write(&broken, "---\nname: broken\n...\n坏码\t\t10\n").unwrap();
            assert_eq!(run_args(&["dict", "check", broken.to_str().unwrap()]), 3);
        }
    };

    (model) => {
        use crate::tests::{run_args, TempDir};

        #[test]
        fn model_import_validates_arguments_and_rejects_corrupt_gram() {
            let dir = TempDir::new("model");
            let bad_gram = dir.0.join("corrupt.gram");
            std::fs::write(&bad_gram, b"not-a-grammar").unwrap();
            let bad_gram = bad_gram.to_str().unwrap();

            let data_dir = dir.0.join("data");
            let data_dir = data_dir.to_str().unwrap();
            assert_eq!(run_args(&["model"]), 2);
            assert_eq!(run_args(&["model", "import"]), 2);
            assert_eq!(run_args(&["model", "import", bad_gram]), 2);
            assert_eq!(
                run_args(&["model", "import", bad_gram, "--data-dir", "relative-path"]),
                2
            );
            assert_eq!(
                run_args(&["model", "import", bad_gram, "--data-dir", data_dir]),
                3
            );
        }
    };

    (user) => {
        use super::*;
        use crate::tests::TempDir;
        use yivacy_host::DataRoot;
        use yivacy_types::{CandidateSource, LearningEvent};

        #[test]
        fn offline_export_and_import_round_trip_user_learning_data() {
            let dir = TempDir::new("user");
            let root = DataRoot::from_path(dir.0.join("data")).unwrap();
            root.ensure_layout().unwrap();
            let db_path = root.user_db();
            {
                let store = LearningStore::open(&db_path).unwrap();
                let event = LearningEvent {
                    code: "nihao".into(),
                    text: "你好".into(),
                    source: CandidateSource::Dictionary,
                    token_path: Vec::new(),
                    selection_signals: Vec::new(),
                    permanent: true,
                };
                assert!(store.record(event.clone()));
                assert!(store.record(event));
                store.flush().unwrap();
            }

            let export_path = dir.0.join("export.json");
            assert_eq!(export_user_data(&db_path, &export_path), 0);
            assert!(export_path.is_file());
            let exported_text = std::fs::read_to_string(&export_path).unwrap();
            assert!(exported_text.contains("你好"));

            // Import into a second fresh DataRoot database and reject corrupt JSON cleanly.
            let target_root = DataRoot::from_path(dir.0.join("data2")).unwrap();
            target_root.ensure_layout().unwrap();
            let target_db = target_root.user_db();
            drop(LearningStore::open(&target_db).unwrap());
            assert_eq!(import_user_data(&target_db, &export_path), 0);

            let imported = LearningStore::open(&target_db).unwrap();
            assert!(!imported
                .dictionary_page(yivacy_user::UserDictionaryLayer::Permanent, 0, 10)
                .unwrap()
                .entries
                .is_empty());
            drop(imported);

            let corrupt = dir.0.join("corrupt.json");
            std::fs::write(&corrupt, b"{broken").unwrap();
            assert_eq!(import_user_data(&target_db, &corrupt), 3);
        }
    };

    (host) => {
        use super::*;
        use crate::tests::TempDir;

        #[test]
        fn resolve_tsf_dll_path_prefers_explicit_then_env_then_exe_sibling_and_rejects_missing() {
            let dir = TempDir::new("host-dll");
            let explicit = dir.0.join("explicit.dll");
            let env_dll = dir.0.join("env.dll");
            let exe_dir = dir.0.join("bin");
            std::fs::create_dir_all(&exe_dir).unwrap();
            let exe = exe_dir.join("yivacy.exe");
            let sibling_dll = exe_dir.join("yivacy_tsf.dll");

            std::fs::write(&explicit, b"dll").unwrap();
            std::fs::write(&env_dll, b"dll").unwrap();

            // Missing sibling DLL fails cleanly instead of returning the .exe path.
            assert!(resolve_tsf_dll_path(None, None, Some(&exe)).is_err());
            assert!(
                resolve_tsf_dll_path(None, Some(std::ffi::OsString::new()), Some(&exe)).is_err()
            );

            std::fs::write(&sibling_dll, b"dll").unwrap();
            assert_eq!(
                resolve_tsf_dll_path(
                    Some(&explicit),
                    Some(env_dll.as_os_str().to_owned()),
                    Some(&exe)
                )
                .unwrap(),
                explicit
            );
            assert_eq!(
                resolve_tsf_dll_path(None, Some(env_dll.as_os_str().to_owned()), Some(&exe))
                    .unwrap(),
                env_dll
            );
            assert_eq!(
                resolve_tsf_dll_path(None, None, Some(&exe)).unwrap(),
                sibling_dll
            );
            assert!(
                resolve_tsf_dll_path(Some(&dir.0.join("missing.dll")), None, Some(&exe)).is_err()
            );
        }
    };
}

pub(crate) use yivacy_tests;
