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
        use super::*;
        use crate::tests::run_args;
        use clap::Parser;
        use std::path::Path;

        #[test]
        fn cli_rejects_invalid_usage_and_parses_lifecycle_commands() {
            for args in [
                &[][..],
                &["unknown"][..],
                &["user", "export"][..],
                &["user", "import"][..],
                &["user", "parse-dictionary", "input", "output"][..],
                &["user", "render-dictionary", "input", "output"][..],
                &["benchmark", "--sizes", "bad"][..],
            ] {
                assert_eq!(run_args(args), 2, "args: {args:?}");
            }

            let parse = |args: &[&str]| {
                Cli::try_parse_from(std::iter::once("yivacy").chain(args.iter().copied()))
                    .unwrap()
                    .command
            };
            assert!(matches!(
                parse(&["tsf", "register", "a.dll", "--dll-x86", "b.dll"]),
                Command::Tsf(TsfCommand::Register {
                    dll: Some(ref dll),
                    dll_x86: Some(ref dll_x86),
                }) if dll == Path::new("a.dll") && dll_x86 == Path::new("b.dll")
            ));
            assert!(matches!(
                parse(&["tsf", "enable"]),
                Command::Tsf(TsfCommand::Enable)
            ));
            assert!(matches!(
                parse(&["tsf", "disable"]),
                Command::Tsf(TsfCommand::Disable)
            ));
            assert!(matches!(
                parse(&["tsf", "unregister", "--machine"]),
                Command::Tsf(TsfCommand::Unregister { machine: true })
            ));
            assert!(matches!(
                parse(&["tsf", "unregister"]),
                Command::Tsf(TsfCommand::Unregister { machine: false })
            ));
            assert!(matches!(
                parse(&["runtime", "stop", "--root", r"C:\Program Files\YivacyIME"]),
                Command::Runtime(RuntimeCommand::Stop { .. })
            ));
            assert!(matches!(
                parse(&["runtime", "refresh"]),
                Command::Runtime(RuntimeCommand::Refresh)
            ));
            assert!(matches!(
                parse(&["runtime", "verify"]),
                Command::Runtime(RuntimeCommand::Verify { program_dir: None })
            ));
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

    (host) => {
        use super::*;
        use crate::tests::TempDir;

        #[test]
        fn resolve_tsf_dll_paths_prefer_explicit_then_env_then_sibling_and_reject_missing() {
            let dir = TempDir::new("host-dll");
            let explicit = dir.0.join("explicit.dll");
            let env_dll = dir.0.join("env.dll");
            let exe_dir = dir.0.join("bin");
            std::fs::create_dir_all(&exe_dir).unwrap();
            let exe = exe_dir.join("yivacy.exe");
            let sibling = exe_dir.join("yivacy_tsf.dll");
            let empty = || Some(std::ffi::OsString::new());

            std::fs::write(&explicit, b"dll").unwrap();
            std::fs::write(&env_dll, b"dll").unwrap();
            // Missing sibling DLL fails cleanly instead of returning the .exe path.
            assert!(resolve_tsf_dll_path(None, None, Some(&exe)).is_err());
            assert!(resolve_tsf_dll_path(None, empty(), Some(&exe)).is_err());
            std::fs::write(&sibling, b"dll").unwrap();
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
                sibling
            );
            assert!(
                resolve_tsf_dll_path(Some(&dir.0.join("missing.dll")), None, Some(&exe)).is_err()
            );

            let explicit_x86 = dir.0.join("explicit-x86.dll");
            let env_x86 = dir.0.join("env-x86.dll");
            let sibling_x86 = exe_dir.join("yivacy_tsf_x86.dll");
            std::fs::write(&explicit_x86, b"dll").unwrap();
            std::fs::write(&env_x86, b"dll").unwrap();
            assert!(resolve_tsf_dll_x86_path(None, None, &sibling).is_err());
            assert!(resolve_tsf_dll_x86_path(None, empty(), &sibling).is_err());
            std::fs::write(&sibling_x86, b"dll").unwrap();
            assert_eq!(
                resolve_tsf_dll_x86_path(
                    Some(&explicit_x86),
                    Some(env_x86.as_os_str().to_owned()),
                    &sibling
                )
                .unwrap(),
                explicit_x86
            );
            assert_eq!(
                resolve_tsf_dll_x86_path(None, Some(env_x86.as_os_str().to_owned()), &sibling)
                    .unwrap(),
                env_x86
            );
            assert_eq!(
                resolve_tsf_dll_x86_path(None, None, &sibling).unwrap(),
                sibling_x86
            );
            assert!(
                resolve_tsf_dll_x86_path(Some(&dir.0.join("missing-x86.dll")), None, &sibling)
                    .is_err()
            );
        }
    };

    (data) => {
        use super::*;
        use crate::tests::{run_args, TempDir};
        use yivacy_host::package::{DEFAULT_EMOJI_PATH, DEFAULT_SYMBOL_PATH};

        fn create_bundled_package(root: &std::path::Path) {
            for (relative, bytes) in [
                (DEFAULT_EMOJI_PATH, b"{}".as_slice()),
                (DEFAULT_SYMBOL_PATH, b"{}".as_slice()),
            ] {
                let target = root.join(relative);
                std::fs::create_dir_all(target.parent().unwrap()).unwrap();
                std::fs::write(&target, bytes).unwrap();
            }
        }

        #[test]
        fn data_init_and_clear_build_defaults_and_protect_non_data_roots() {
            let dir = TempDir::new("data");
            let pkg_dir = dir.0.join("pkg");
            let data_dir = dir.0.join("data");
            create_bundled_package(&pkg_dir);

            assert_eq!(
                run_args(&[
                    "data",
                    "init",
                    "--program-dir",
                    pkg_dir.to_str().unwrap(),
                    "--data-dir",
                    data_dir.to_str().unwrap(),
                ]),
                0
            );
            let root = DataRoot::from_path(&data_dir).unwrap();
            assert!(root.desired_config_path().is_file());
            assert!(root.dictionary_cache().is_file());
            assert!(root.dictionary_manifest().is_file());
            assert!(root.emoji_overrides_path().is_file());
            assert!(root.symbol_overrides_path().is_file());

            // Pre-existing user marker survives normal init, and is removed by init --clear.
            let marker = data_dir.join("user-marker.txt");
            std::fs::write(&marker, "keep").unwrap();
            assert_eq!(
                run_args(&[
                    "data",
                    "init",
                    "--program-dir",
                    pkg_dir.to_str().unwrap(),
                    "--data-dir",
                    data_dir.to_str().unwrap(),
                ]),
                0
            );
            assert!(marker.is_file());

            assert_eq!(
                run_args(&[
                    "data",
                    "init",
                    "--program-dir",
                    pkg_dir.to_str().unwrap(),
                    "--data-dir",
                    data_dir.to_str().unwrap(),
                    "--clear",
                ]),
                0
            );
            assert!(!marker.exists());
            assert!(root.dictionary_cache().is_file());

            // Parent directory containing protected program dir must be refused.
            assert_eq!(
                run_args(&[
                    "data",
                    "clear",
                    "--data-dir",
                    dir.0.to_str().unwrap(),
                    "--protect",
                    pkg_dir.to_str().unwrap(),
                ]),
                2
            );
            assert!(pkg_dir.is_dir());

            // Isolated data dir clears cleanly.
            assert_eq!(
                run_args(&["data", "clear", "--data-dir", data_dir.to_str().unwrap()]),
                0
            );
            assert!(!root.dictionary_dir().exists());
            assert!(pkg_dir.is_dir());
        }
    };

    (runtime) => {
        use super::*;
        use std::path::Path;

        #[test]
        fn same_path_normalizes_windows_separators_and_case() {
            if cfg!(windows) {
                assert!(same_path(
                    Path::new(r"C:\Program Files\YivacyIME\"),
                    Path::new(r"c:/program files/yivacyime"),
                ));
            }
        }
    };

    (tsf_registration) => {
        use super::*;

        #[test]
        fn tsf_registry_helpers_format_clsid_and_parse_terminated_reg_sz() {
            assert_eq!(
                guid_registry_text(&CLSID_YIVACY_IME),
                "{81071AD1-BCF4-4EE4-A598-93CC8954DC01}"
            );
            assert_eq!(parse_reg_sz(&[b'C' as u16, 0]).unwrap(), &[b'C' as u16]);
            assert_eq!(parse_reg_sz(&[]).unwrap_err().code(), E_INVALIDARG);
            assert_eq!(parse_reg_sz(&[0]).unwrap_err().code(), E_POINTER);
            assert_eq!(
                parse_reg_sz(&[b'C' as u16, 0, b'R' as u16]).unwrap_err().code(),
                E_INVALIDARG
            );
            assert_eq!(parse_reg_sz(&[b'C' as u16]).unwrap_err().code(), E_INVALIDARG);
        }
    };
}

pub(crate) use yivacy_tests;
