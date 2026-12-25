use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("xtask crate sits under tools/xtask")
        .to_path_buf()
}

pub(super) struct TempDir(pub(super) PathBuf);

impl TempDir {
    pub(super) fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "yivacy-xtask-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("xtask temp directory should exist");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

macro_rules! yivacy_tests {
    (benchmark) => {
        use super::*;

        #[test]
        fn benchmark_parses_size_aliases_and_rejects_invalid_lists() {
            assert_eq!(
                parse_sizes("100k,500k,1m").unwrap(),
                [("100k", 100_000), ("500k", 500_000), ("1m", 1_000_000)]
            );
            assert_eq!(
                parse_sizes("100000,1000000").unwrap(),
                [("100000", 100_000), ("1000000", 1_000_000)]
            );
            for input in ["", "50k", "100k,", "1m,bad"] {
                assert!(parse_sizes(input).is_err());
            }
        }
    };

    (dictionary) => {
        use super::*;
        #[test]
        fn build_fixture_as_file_or_directory() {
            let temp = crate::tests::TempDir::new("dictionary");
            for source in ["tests/fixtures", "tests/fixtures/dictionary.dict.yaml"] {
                let out = temp.0.join(if source.ends_with(".yaml") {
                    "file"
                } else {
                    "directory"
                });
                build(&crate::tests::repo_root().join(source), &out).unwrap();
                assert!(out.join(DataRoot::DICTIONARY_CACHE).is_file());
                assert!(out.join(DataRoot::DICTIONARY_MANIFEST).is_file());
            }
        }
    };

    (ui_contracts) => {
        use super::*;

        #[test]
        fn generated_ui_contracts_match_workspace() {
            let root = crate::tests::repo_root();
            run(&root, true).expect("generated TypeScript/SCSS artifacts must match Rust sources");
        }
    };

    (versions) => {
        use super::*;

        #[test]
        fn unified_version_check_and_parser_validate_strict_semver() {
            let root = crate::tests::repo_root();
            let version = check(&root).expect("workspace versions must stay synchronized");
            assert_eq!(
                parse_version(Some(&version.to_string()), "TEST").unwrap(),
                version
            );
            assert!(parse_version(Some("2026.12.21"), "TEST").is_ok());
            assert!(parse_version(Some("2026.12.21-abc1234"), "TEST").is_err());
            assert!(parse_version(Some("2026.12.21+abc1234"), "TEST").is_err());
        }
    };

    (boundaries) => {
        use super::*;
        use crate::tests::TempDir;

        #[test]
        fn workspace_satisfies_boundaries_and_detector_rejects_platform_markers_and_escaping_paths()
        {
            check_boundaries_inner(&crate::tests::repo_root())
                .expect("live repository must pass dependency and platform boundaries");

            assert_eq!(
                engine_platform_marker("#[cfg(windows)]\nfn bad() {}"),
                Some("#[cfg(windows)]")
            );
            assert_eq!(engine_platform_marker("pub fn neutral() {}"), None);

            // Escaping `#[path = "../shared.rs"]` in a crate must be caught.
            let dir = TempDir::new("boundary");
            let crate_root = dir.0.join("crate");
            std::fs::create_dir_all(crate_root.join("src")).unwrap();
            std::fs::write(
                crate_root.join("src").join("lib.rs"),
                "#[path = \"../escape.rs\"]\nmod escape;\n",
            )
            .unwrap();
            assert!(check_source_module_paths(&crate_root).is_err());

            let build_dep_doc: toml_edit::Document =
                "[dependencies]\nserde = \"1\"\n[build-dependencies]\nyivacy-winres = \"0.1\"\n"
                    .parse()
                    .unwrap();
            assert!(
                check_manifest_dependencies(&build_dep_doc, &["serde"], &["yivacy-winres"], "test")
                    .is_ok()
            );
            assert!(check_manifest_dependencies(&build_dep_doc, &["serde"], &[], "test").is_err());

            // Optional compiler-only dependencies must stay optional.
            let optional_ok: toml_edit::Document =
                "[dependencies]\nserde_yaml = { version = \"0.9\", optional = true }\n"
                    .parse()
                    .unwrap();
            let optional_bad: toml_edit::Document =
                "[dependencies]\nserde_yaml = \"0.9\"\n".parse().unwrap();
            assert!(check_optional_dependencies(&optional_ok, &["serde_yaml"], "dict").is_ok());
            assert!(check_optional_dependencies(&optional_bad, &["serde_yaml"], "dict").is_err());

            // Canonical `[workspace.lints]` ignores ordering and comments, but catches drift.
            let lints_a: toml_edit::Document = r#"
[workspace.lints.rust]
# comment
unsafe_op_in_unsafe_fn = "deny"
[workspace.lints.clippy]
large_futures = "deny"
result_large_err = "allow"
"#
            .parse()
            .unwrap();
            let lints_b: toml_edit::Document = r#"
[workspace.lints.clippy]
result_large_err = "allow"
large_futures = "deny"
[workspace.lints.rust]
unsafe_op_in_unsafe_fn = "deny"
"#
            .parse()
            .unwrap();
            let lints_diff_level: toml_edit::Document = r#"
[workspace.lints.rust]
unsafe_op_in_unsafe_fn = "warn"
[workspace.lints.clippy]
large_futures = "deny"
result_large_err = "allow"
"#
            .parse()
            .unwrap();
            let lints_extra: toml_edit::Document = r#"
[workspace.lints.rust]
unsafe_op_in_unsafe_fn = "deny"
missing_docs = "warn"
[workspace.lints.clippy]
large_futures = "deny"
result_large_err = "allow"
"#
            .parse()
            .unwrap();
            let expected = canonical_workspace_lints(&lints_a, "a").unwrap();
            assert_eq!(canonical_workspace_lints(&lints_b, "b").unwrap(), expected);
            assert_ne!(
                canonical_workspace_lints(&lints_diff_level, "diff").unwrap(),
                expected
            );
            assert_ne!(
                canonical_workspace_lints(&lints_extra, "extra").unwrap(),
                expected
            );

            // Member lint inheritance check.
            let inherits_ok: toml_edit::Document = "[lints]\nworkspace = true\n".parse().unwrap();
            let inherits_false: toml_edit::Document =
                "[lints]\nworkspace = false\n".parse().unwrap();
            let inherits_missing: toml_edit::Document =
                "[package]\nname = \"demo\"\n".parse().unwrap();
            assert!(check_member_inherits_lints(&inherits_ok, "ok").is_ok());
            assert!(check_member_inherits_lints(&inherits_false, "false").is_err());
            assert!(check_member_inherits_lints(&inherits_missing, "missing").is_err());

            // Workspace resolver check.
            let resolver_3: toml_edit::Document = "[workspace]\nresolver = \"3\"\n".parse().unwrap();
            let resolver_2: toml_edit::Document = "[workspace]\nresolver = \"2\"\n".parse().unwrap();
            let resolver_missing: toml_edit::Document = "[workspace]\n".parse().unwrap();
            assert!(check_workspace_resolver(&resolver_3, "r3").is_ok());
            assert!(check_workspace_resolver(&resolver_2, "r2").is_err());
            assert!(check_workspace_resolver(&resolver_missing, "missing").is_err());
        }
    };

    (ffi_contracts) => {
        use super::*;

        #[test]
        fn ffi_header_matches_rust_abi_and_detects_drift() {
            let root = crate::tests::repo_root();
            check(&root).expect("yivacy_ffi.h must stay synchronized with engine/ffi");

            let header = read_text(&root.join(FFI_HEADER)).unwrap();
            let lib_rs = read_text(&root.join(FFI_LIB_RS)).unwrap();
            let types_rs = read_text(&root.join(TYPES_LIB_RS)).unwrap();
            let sources = read_ffi_sources(&root.join(FFI_SRC_DIR)).unwrap();
            let source_refs: Vec<(&str, &str)> = sources
                .iter()
                .map(|(name, text)| (name.as_str(), text.as_str()))
                .collect();

            // Constant mismatch.
            let bad_const = header.replace("YIVACY_ERR_INVALID_INPUT = 1001u", "YIVACY_ERR_INVALID_INPUT = 1999u");
            assert_ne!(bad_const, header);
            assert!(check_constants(&lib_rs, &types_rs, &bad_const).is_err());

            // Missing function.
            let missing_fn = header.replace("size_t yivacy_engine_dictionary_size(const YivacyEngine *engine);", "");
            assert_ne!(missing_fn, header);
            assert!(check_functions(&source_refs, &missing_fn).is_err());

            // Extra function.
            let extra_fn = format!("{header}\nvoid yivacy_extra_unexported(void);\n");
            assert!(check_functions(&source_refs, &extra_fn).is_err());

            // Mismatched parameter arity.
            let bad_arity = header.replace(
                "uint32_t yivacy_dictionary_validate(const uint8_t *image_bytes, size_t image_len);",
                "uint32_t yivacy_dictionary_validate(const uint8_t *image_bytes);",
            );
            assert_ne!(bad_arity, header);
            assert!(check_functions(&source_refs, &bad_arity).is_err());

            // Reordered #[repr(C)] struct fields.
            let reordered_field = header.replace(
                "typedef struct YivacyBufferView {\r\n    const uint8_t *data;\r\n    size_t len;\r\n} YivacyBufferView;",
                "typedef struct YivacyBufferView {\r\n    size_t len;\r\n    const uint8_t *data;\r\n} YivacyBufferView;",
            ).replace(
                "typedef struct YivacyBufferView {\n    const uint8_t *data;\n    size_t len;\n} YivacyBufferView;",
                "typedef struct YivacyBufferView {\n    size_t len;\n    const uint8_t *data;\n} YivacyBufferView;",
            );
            assert_ne!(reordered_field, header);
            assert!(check_types(&source_refs, &reordered_field).is_err());

            // Missing opaque handle typedef.
            let missing_handle = header.replace("typedef struct YivacyPrediction YivacyPrediction;", "");
            assert_ne!(missing_handle, header);
            assert!(check_types(&source_refs, &missing_handle).is_err());
        }
    };

    (package) => {
        use super::*;
        use crate::tests::TempDir;

        #[test]
        fn package_helpers_clean_old_artifacts_and_record_unified_version() {
            let root = TempDir::new("package");
            let output = root.0.join(ARTIFACTS_DIR);
            assert_eq!(prepare_artifacts_dir(&root.0).unwrap(), output);

            fs::create_dir(output.join("assets")).unwrap();
            fs::write(output.join("assets/old.bin"), b"old asset").unwrap();
            fs::write(output.join("old-installer.exe"), b"old installer").unwrap();
            fs::write(output.join(".gitignore"), b"*\n!.gitignore\n").unwrap();
            fs::write(root.0.join("outside.bin"), b"outside").unwrap();

            prepare_artifacts_dir(&root.0).unwrap();
            assert_eq!(fs::read_dir(&output).unwrap().count(), 1);
            assert_eq!(
                fs::read(output.join(".gitignore")).unwrap(),
                b"*\n!.gitignore\n"
            );
            assert_eq!(fs::read(root.0.join("outside.bin")).unwrap(), b"outside");

            assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00Z");
            assert_eq!(utc_timestamp(1_700_000_000_000), "2023-11-14T22:13:20Z");

            let manifest = manifest_value(
                "2026.12.21-deadbee",
                "release",
                1_700_000_000_000,
                "2023-11-14T22:13:20Z",
                &[ArtifactEntry {
                    part: "engine".into(),
                    file: PackageFile {
                        path: "yivacy-server.exe".into(),
                        bytes: 42,
                        sha256: "abc".into(),
                    },
                }],
                Some("deadbee"),
                false,
            );
            assert_eq!(manifest["version"], "2026.12.21-deadbee");
            assert_eq!(manifest["files"][0]["path"], "yivacy-server.exe");
        }

        #[test]
        fn inno_setup_script_stages_every_required_runtime_file() {
            let root = crate::tests::repo_root();
            let iss = std::fs::read_to_string(root.join("tools/packaging/yivacyime.iss"))
                .expect("tools/packaging/yivacyime.iss should exist");
            assert!(!iss.contains(r"{#SourceDir}\yivacy.exe"));
            assert!(!iss.contains(r#"Filename: "{app}\yivacy.exe""#));
            for action in [
                "--init-data",
                "--clear-data",
                "--stop-runtime",
                "--refresh-runtime",
                "--verify-runtime",
            ] {
                assert!(iss.contains(action), "missing maintenance action {action}");
            }
            for required in yivacy_host::package::REQUIRED_FILES {
                let windows_path = required.replace('/', "\\");
                assert!(
                    iss.contains(&format!("{{#SourceDir}}\\{windows_path}")),
                    "packaging/yivacyime.iss is missing required file {windows_path}"
                );
            }
            assert!(
                iss.contains("{#SourceDir}\\manifest.json"),
                "packaging/yivacyime.iss is missing manifest.json"
            );
            assert!(
                !iss.contains("restartreplace"),
                "packaging/yivacyime.iss must not stage restartreplace for runtime files"
            );
            assert!(
                iss.contains("'is-*.tmp'"),
                "packaging/yivacyime.iss must sweep is-*.tmp before installing"
            );
            for binary in [
                "yivacy-server.exe",
                "yivacy-ui.exe",
                "yivacy_tsf.dll",
                "yivacy_tsf_x86.dll",
            ] {
                assert!(
                    iss.lines().any(|line| {
                        line.contains(&format!("{{#SourceDir}}\\{binary}"))
                            && line.contains("BeforeInstall: RenameLockedTarget")
                    }),
                    "packaging/yivacyime.iss must rename locked {binary} aside before install"
                );
            }
        }
    };
}

pub(crate) use yivacy_tests;
