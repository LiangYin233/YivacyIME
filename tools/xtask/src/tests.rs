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
        fn version_check_increments_semver_levels_and_formats_group_release_tags() {
            let root = crate::tests::repo_root();
            let versions = check(&root).expect("workspace versions must stay synchronized");
            assert_eq!(
                increment(&Version::new(0, 17, 11), "patch").unwrap(),
                Version::new(0, 17, 12)
            );
            assert_eq!(
                increment(&Version::new(0, 17, 11), "minor").unwrap(),
                Version::new(0, 18, 0)
            );
            assert_eq!(
                increment(&Version::new(1, 2, 3), "major").unwrap(),
                Version::new(2, 0, 0)
            );
            assert!(increment(&versions.app, "unknown").is_err());

            assert_eq!(
                Group::Engine.tags(&versions),
                vec![format!("engine-v{}", versions.engine)]
            );
            assert_eq!(
                Group::App.tags(&versions),
                vec![format!("app-v{}", versions.app)]
            );
            assert_eq!(
                Group::Both.tags(&versions),
                vec![
                    format!("engine-v{}", versions.engine),
                    format!("app-v{}", versions.app)
                ]
            );
        }
    };

    (version_plan) => {
        use super::*;

        fn commit(hash: &str, subject: &str, body: &str, files: &[&str]) -> RawCommit {
            RawCommit {
                short_hash: hash.to_owned(),
                subject: subject.to_owned(),
                body: body.to_owned(),
                files: files.iter().map(|file| (*file).to_owned()).collect(),
            }
        }

        #[test]
        fn classifies_paths_and_parses_conventional_commits_and_git_log() {
            assert_eq!(classify_path("engine/src/lib.rs"), PathGroup::Engine);
            assert_eq!(classify_path("app/ui/src/main.tsx"), PathGroup::App);
            assert_eq!(classify_path("tools/packaging/yivacyime.iss"), PathGroup::App);
            assert_eq!(classify_path("assets/logo.ico"), PathGroup::App);
            assert_eq!(classify_path("Cargo.lock"), PathGroup::SharedLock);
            assert_eq!(classify_path("THIRD_PARTY_LICENSES.txt"), PathGroup::SharedLock);
            assert_eq!(classify_path("tools/xtask/src/versions.rs"), PathGroup::Ignored);
            assert_eq!(classify_path(".github/workflows/ci.yml"), PathGroup::Ignored);
            assert_eq!(classify_path("AGENTS.md"), PathGroup::Ignored);

            let raw_log = "\x1eabc1234\x1ffix(engine): tighten beam pruning\x1fLine 1\nBREAKING CHANGE: drop legacy field\x1f\nengine/crates/model/src/beam.rs\nCargo.lock\n\x1edef5678\x1fchore(release): app 0.40.15\x1f\x1f\nCargo.toml\n";
            let parsed_log = parse_git_log(raw_log);
            assert_eq!(parsed_log.len(), 2);
            assert_eq!(parsed_log[0].short_hash, "abc1234");
            assert_eq!(
                parsed_log[0].files,
                vec!["engine/crates/model/src/beam.rs", "Cargo.lock"]
            );

            let entry = parse_commit(&parsed_log[0]).expect("conventional commit must parse");
            assert!(entry.breaking);
            assert!(entry.touches_engine);
            assert!(!entry.touches_app, "Cargo.lock alongside engine/ must not trigger direct APP bump");
            assert_eq!(entry.kind.bump_level(entry.breaking, 0), Some(BumpLevel::Minor));
            assert_eq!(entry.kind.bump_level(entry.breaking, 1), Some(BumpLevel::Major));
            assert!(
                parse_commit(&parsed_log[1]).is_none(),
                "chore(release) commits must be skipped"
            );
        }

        #[test]
        fn plans_auto_app_bump_app_only_noop_overrides_and_release_mode() {
            let current = Versions {
                app: Version::new(0, 40, 14),
                engine: Version::new(0, 44, 28),
            };
            let tagged = || TagBaseline {
                app_tagged: true,
                engine_tagged: true,
                latest_app_tag: "app-v0.40.14".to_owned(),
                latest_engine_tag: "engine-v0.44.28".to_owned(),
            };

            // Engine feature + shared Cargo.lock bumps ENGINE minor and auto-bumps APP patch.
            let engine_feat = vec![commit(
                "1111111",
                "feat(engine): add context caching",
                "",
                &["engine/src/session.rs", "Cargo.lock", "THIRD_PARTY_LICENSES.txt"],
            )];
            let plan = plan_release(
                &current,
                tagged(),
                &engine_feat,
                &engine_feat,
                &PlanOverrides::default(),
            )
            .expect("engine feature plan should succeed");
            assert_eq!(plan.mode, PlanMode::PreparePr);
            assert_eq!(plan.next_engine, Version::new(0, 45, 0));
            assert_eq!(plan.next_app, Version::new(0, 40, 15));
            assert!(plan.app_auto_bumped_by_engine);
            assert_eq!(plan.pr_title, "chore(release): app 0.40.15, engine 0.45.0");
            assert!(plan.changelog.contains("联动引擎版本更新"));

            // Standalone Cargo.lock fix bumps APP patch without touching ENGINE.
            let dep_fix = vec![commit("2222222", "fix(deps): refresh lockfile", "", &["Cargo.lock"])];
            let app_plan = plan_release(
                &current,
                tagged(),
                &dep_fix,
                &dep_fix,
                &PlanOverrides::default(),
            )
            .expect("app-only plan should succeed");
            assert_eq!(app_plan.mode, PlanMode::PreparePr);
            assert_eq!(app_plan.next_app, Version::new(0, 40, 15));
            assert_eq!(app_plan.next_engine, Version::new(0, 44, 28));
            assert!(!app_plan.app_auto_bumped_by_engine);
            assert_eq!(app_plan.pr_title, "chore(release): app 0.40.15");

            // Docs, tests, and xtask changes alone do not trigger a release PR.
            let ignored = vec![
                commit("3333333", "docs: update guide", "", &["AGENTS.md"]),
                commit("4444444", "feat(xtask): add planner", "", &["tools/xtask/src/main.rs"]),
                commit("5555555", "test(engine): add case", "", &["engine/src/tests.rs"]),
            ];
            let noop = plan_release(
                &current,
                tagged(),
                &ignored,
                &ignored,
                &PlanOverrides::default(),
            )
            .expect("noop plan should succeed");
            assert_eq!(noop.mode, PlanMode::Noop);

            // Explicit major override works and rejects non-increasing versions.
            let major = plan_release(
                &current,
                tagged(),
                &[],
                &[],
                &PlanOverrides {
                    app: Some(Version::new(1, 0, 0)),
                    engine: None,
                },
            )
            .expect("major override should succeed");
            assert_eq!(major.mode, PlanMode::PreparePr);
            assert_eq!(major.next_app, Version::new(1, 0, 0));
            assert_eq!(major.app_bump, Some(BumpLevel::Major));
            assert!(plan_release(
                &current,
                tagged(),
                &[],
                &[],
                &PlanOverrides {
                    app: Some(Version::new(0, 40, 14)),
                    engine: None,
                },
            )
            .is_err());

            // Untagged HEAD enters release mode with missing tags and release notes.
            let release_current = Versions {
                app: Version::new(0, 40, 15),
                engine: Version::new(0, 45, 0),
            };
            let release_plan = plan_release(
                &release_current,
                TagBaseline {
                    app_tagged: false,
                    engine_tagged: false,
                    latest_app_tag: "app-v0.40.14".to_owned(),
                    latest_engine_tag: "engine-v0.44.28".to_owned(),
                },
                &engine_feat,
                &engine_feat,
                &PlanOverrides::default(),
            )
            .expect("release mode plan should succeed");
            assert_eq!(release_plan.mode, PlanMode::Release);
            assert_eq!(release_plan.missing_tags, vec!["engine-v0.45.0", "app-v0.40.15"]);
            assert_eq!(release_plan.release_title, "Yivacy IME v0.40.15");
            assert!(release_plan.changelog.contains("add context caching"));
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
            assert!(check_manifest_dependencies(
                &build_dep_doc,
                &["serde"],
                &["yivacy-winres"],
                "test",
            )
            .is_ok());
            assert!(check_manifest_dependencies(&build_dep_doc, &["serde"], &[], "test").is_err());
        }
    };

    (package) => {
        use super::*;
        use crate::{tests::TempDir, versions};
        use semver::Version;

        #[test]
        fn package_helpers_clean_old_artifacts_and_record_independent_versions() {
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

            let versions = versions::Versions {
                engine: Version::new(0, 14, 10),
                app: Version::new(0, 17, 11),
            };
            let manifest = manifest_value(
                &versions,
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
            assert_eq!(manifest["app_version"], "0.17.11");
            assert_eq!(manifest["engine_version"], "0.14.10");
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
