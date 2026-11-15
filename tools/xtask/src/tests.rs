macro_rules! tests {
    (key_codes) => {
        #[test]
        fn generated_constants_check_detects_drift_without_rewriting_it() {
            let root = std::env::temp_dir().join(format!("yivacy-key-codes-{}", std::process::id()));
            let path = root.join(super::OUTPUT);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(
                root.join("packages/ui/candidate-themes.json"),
                r#"[{"id":"green","name":"青绿","en":"Jade"}]"#,
            )
            .unwrap();
            super::run(&root, false).unwrap();
            super::run(&root, true).unwrap();
            for output in [
                super::OUTPUT,
                super::THEMES_OUTPUT,
                super::RUNTIME_CONTRACTS_OUTPUT,
                super::CANDIDATE_STYLES_OUTPUT,
            ] {
                let path = root.join(output);
                std::fs::write(&path, "outdated").unwrap();
                assert_eq!(super::run(&root, true).unwrap_err(), format!("{output} is out of date; run cargo xtask key-codes"));
                assert_eq!(std::fs::read_to_string(&path).unwrap(), "outdated");
                super::run(&root, false).unwrap();
            }
            std::fs::remove_dir_all(root).unwrap();
        }
    };
    (version_fixture) => {
        struct VersionFixture(std::path::PathBuf);

        impl VersionFixture {
            fn new() -> Self {
                static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
                let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let fixture = Self(std::env::temp_dir().join(format!("yivacy-{}-{}-{id}", module_path!().replace("::", "-"), std::process::id())));
                fixture.write("Cargo.toml", r#"
[workspace]
resolver = "2"
members = [
    "packages/shared/host",
    "packages/shared/ipc",
    "packages/shared/winpipe",
    "packages/tsf",
    "tools/yivacy-harness",
    "tools/yivacy-rime-import",
    "tools/yivacy-cli",
    "tools/xtask",
]
exclude = ["packages/engine", "packages/engine/src/*", "packages/server"]
[workspace.package]
version = "0.1.0"
edition = "2021"

[workspace.dependencies]
yivacy-host = { path = "packages/shared/host", version = "0.1.0" }
yivacy-ipc = { path = "packages/shared/ipc", version = "0.1.0" }
yivacy-winpipe = { path = "packages/shared/winpipe", version = "0.1.0" }
yivacy-tsf = { path = "packages/tsf", version = "0.1.0" }
yivacy-rime-import = { path = "tools/yivacy-rime-import", version = "0.1.0" }
yivacy-engine = { path = "packages/engine" }
yivacy-dict = { path = "packages/engine/src/yivacy-dict" }
"#);

                for (path, name) in [
                    ("packages/shared/host", "yivacy-host"),
                    ("packages/shared/ipc", "yivacy-ipc"),
                    ("packages/shared/winpipe", "yivacy-winpipe"),
                    ("packages/tsf", "yivacy-tsf"),
                    ("tools/yivacy-harness", "yivacy-harness"),
                    ("tools/yivacy-rime-import", "yivacy-rime-import"),
                    ("tools/yivacy-cli", "yivacy-cli"),
                    ("tools/xtask", "xtask"),
                ] {
                    let dependencies = if name == "yivacy-tsf" {
                        "\n[dependencies]\nyivacy-host.workspace = true\nyivacy-engine.workspace = true\n"
                    } else {
                        ""
                    };
                    fixture.write(
                        &format!("{path}/Cargo.toml"),
                        &format!("[package]\nname = \"{name}\"\nversion.workspace = true\nedition.workspace = true\n{dependencies}"),
                    );
                    fixture.write(&format!("{path}/src/lib.rs"), "");
                }
                fixture.write("packages/engine/Cargo.toml", r#"
[package]
name = "yivacy-engine"
version.workspace = true
edition.workspace = true

[dependencies]
yivacy-dict.workspace = true

[workspace]
resolver = "2"
members = [
    "src/yivacy-types",
    "src/yivacy-rules",
    "src/yivacy-user",
    "src/yivacy-pinyin",
    "src/yivacy-model",
    "src/yivacy-dict",
    "../server",
]
[workspace.package]
version = "0.1.0"
edition = "2021"

[workspace.dependencies]
yivacy-types = { path = "src/yivacy-types" }
yivacy-rules = { path = "src/yivacy-rules" }
yivacy-user = { path = "src/yivacy-user" }
yivacy-pinyin = { path = "src/yivacy-pinyin" }
yivacy-model = { path = "src/yivacy-model" }
yivacy-dict = { path = "src/yivacy-dict" }
yivacy-engine = { path = "." }
yivacy-host = { path = "../shared/host" }
"#);
                fixture.write("packages/engine/src/lib.rs", "");
                for (path, name) in [
                    ("packages/engine/src/yivacy-types", "yivacy-types"),
                    ("packages/engine/src/yivacy-rules", "yivacy-rules"),
                    ("packages/engine/src/yivacy-user", "yivacy-user"),
                    ("packages/engine/src/yivacy-pinyin", "yivacy-pinyin"),
                    ("packages/engine/src/yivacy-model", "yivacy-model"),
                    ("packages/engine/src/yivacy-dict", "yivacy-dict"),
                ] {
                    let dependencies = if name == "yivacy-dict" {
                        "\n[dependencies]\nyivacy-types.workspace = true\n"
                    } else {
                        ""
                    };
                    fixture.write(
                        &format!("{path}/Cargo.toml"),
                        &format!("[package]\nname = \"{name}\"\nversion.workspace = true\nedition.workspace = true\n{dependencies}"),
                    );
                    fixture.write(&format!("{path}/src/lib.rs"), "");
                }
                fixture.write("packages/server/Cargo.toml", r#"
[package]
name = "yivacy-server"
version.workspace = true
workspace = "../engine"
edition.workspace = true

[[bin]]
name = "yivacy-server"
path = "src/main.rs"

[dependencies]
yivacy-host.workspace = true
yivacy-engine.workspace = true
"#);
                fixture.write("packages/server/src/main.rs", "fn main() {}\n");

                fixture.write("packages/ui/src-tauri/Cargo.toml", r#"
[package]
name = "yivacy-ui"
version = "0.1.0"
edition = "2021"
[dependencies]
yivacy-dict = { path = "../../engine/src/yivacy-dict" }
[workspace]
"#);
                fixture.write("packages/ui/src-tauri/src/lib.rs", "");
                fixture.write("packages/ui/package.json", "{\"name\":\"yivacy-ui\",\"version\":\"0.1.0\",\"private\":true}\n");
                fixture.write("packages/ui/package-lock.json", "{\"name\":\"yivacy-ui\",\"version\":\"0.1.0\",\"lockfileVersion\":3,\"packages\":{\"\":{\"name\":\"yivacy-ui\",\"version\":\"0.1.0\"}}}\n");
                fixture.write("packages/ui/src-tauri/tauri.conf.json", "{\"version\":\"0.1.0\"}\n");
                for manifest in ["Cargo.toml", "packages/engine/Cargo.toml", "packages/ui/src-tauri/Cargo.toml"] {
                    assert_eq!(crate::run_cargo(&fixture.0, &["generate-lockfile", "--offline", "--manifest-path", manifest]).unwrap(), 0);
                }
                fixture
            }

            fn write(&self, relative: &str, content: &str) {
                let path = self.0.join(relative);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, content).unwrap();
            }

        }

        impl Drop for VersionFixture {
            fn drop(&mut self) {
                // The path was created by this fixture under the system temp directory.
                std::fs::remove_dir_all(&self.0).unwrap();
            }
        }
    };
    (versions) => {
        tests!(version_fixture);

        impl VersionFixture {
            fn read(&self, relative: &str) -> String {
                std::fs::read_to_string(self.0.join(relative)).unwrap()
            }
        }

        #[test]
        fn engine_bump_preserves_app_and_updates_all_cargo_locks() {
            let fixture = VersionFixture::new();
            let npm_before = fixture.read("packages/ui/package-lock.json");
            let versions = super::bump(&fixture.0, super::Group::Engine, "patch").unwrap();
            assert_eq!(versions.engine.to_string(), "0.1.1");
            assert_eq!(versions.app.to_string(), "0.1.0");
            assert_eq!(fixture.read("packages/ui/package-lock.json"), npm_before);
            assert!(fixture.read("Cargo.lock").contains("name = \"yivacy-engine\"\nversion = \"0.1.1\""));
            assert!(fixture.read("packages/engine/Cargo.lock").contains("name = \"yivacy-engine\"\nversion = \"0.1.1\""));
            assert!(fixture.read("packages/ui/src-tauri/Cargo.lock").contains("name = \"yivacy-dict\"\nversion = \"0.1.1\""));
            assert!(fixture.read("packages/engine/Cargo.toml").contains("version = \"0.1.1\""));
            assert!(fixture.read("packages/server/Cargo.toml").contains("version.workspace = true"));
        }

        #[test]
        fn app_bump_synchronizes_cargo_npm_and_tauri_without_bumping_engine() {
            let fixture = VersionFixture::new();
            let engine_before = fixture.read("packages/engine/Cargo.toml");
            let versions = super::bump(&fixture.0, super::Group::App, "minor").unwrap();
            assert_eq!(versions.app.to_string(), "0.2.0");
            assert_eq!(versions.engine.to_string(), "0.1.0");
            assert_eq!(fixture.read("packages/engine/Cargo.toml"), engine_before);
            assert!(fixture.read("Cargo.toml").contains("yivacy-host = { path = \"packages/shared/host\", version = \"0.2.0\" }"));
            assert!(fixture.read("Cargo.lock").contains("name = \"yivacy-host\"\nversion = \"0.2.0\""));
            assert!(fixture.read("packages/engine/Cargo.lock").contains("name = \"yivacy-host\"\nversion = \"0.2.0\""));
            assert!(fixture.read("packages/ui/src-tauri/Cargo.lock").contains("name = \"yivacy-ui\"\nversion = \"0.2.0\""));
            assert!(fixture.read("packages/ui/package-lock.json").contains("\"version\": \"0.2.0\""));
            assert!(fixture.read("packages/ui/src-tauri/tauri.conf.json").contains("\"version\": \"0.2.0\""));
        }

        #[test]
        fn both_bumps_apply_to_each_groups_current_version() {
            let fixture = VersionFixture::new();
            super::bump(&fixture.0, super::Group::Engine, "minor").unwrap();
            let versions = super::bump(&fixture.0, super::Group::Both, "patch").unwrap();
            assert_eq!(versions.engine.to_string(), "0.2.1");
            assert_eq!(versions.app.to_string(), "0.1.1");
            let versions = super::bump(&fixture.0, super::Group::Both, "major").unwrap();
            assert_eq!(versions.engine.to_string(), "1.0.0");
            assert_eq!(versions.app.to_string(), "1.0.0");
        }

        #[test]
        fn version_check_detects_manifest_dependency_and_lockfile_drift() {
            for (path, before, after) in [
                ("packages/engine/src/yivacy-dict/Cargo.toml", "version.workspace = true", "version = \"0.1.0\""),
                ("packages/tsf/Cargo.toml", "version.workspace = true", "version = \"0.1.0\""),
                ("packages/engine/Cargo.toml", "yivacy-types = { path = \"src/yivacy-types\" }", "yivacy-types = { path = \"src/yivacy-types\", version = \"0.1.0\" }"),
                ("Cargo.toml", "version = \"0.1.0\" }", "version = \"0.9.0\" }"),
                ("packages/ui/package-lock.json", "0.1.0", "0.9.0"),
                ("packages/ui/src-tauri/tauri.conf.json", "0.1.0", "0.9.0"),
                ("Cargo.lock", "name = \"yivacy-engine\"\nversion = \"0.1.0\"", "name = \"yivacy-engine\"\nversion = \"0.9.0\""),
                ("packages/engine/Cargo.lock", "name = \"yivacy-engine\"\nversion = \"0.1.0\"", "name = \"yivacy-engine\"\nversion = \"0.9.0\""),
                ("packages/ui/src-tauri/Cargo.lock", "name = \"yivacy-dict\"\nversion = \"0.1.0\"", "name = \"yivacy-dict\"\nversion = \"0.9.0\""),
            ] {
                let fixture = VersionFixture::new();
                let changed = fixture.read(path).replace(before, after);
                fixture.write(path, &changed);
                assert!(super::check(&fixture.0).is_err(), "undetected drift in {path}");
            }
        }

        #[test]
        fn version_check_detects_workspace_ownership_drift() {
            let fixture = VersionFixture::new();
            let changed = fixture
                .read("packages/server/Cargo.toml")
                .replace("workspace = \"../engine\"", "workspace = \"../\"");
            fixture.write("packages/server/Cargo.toml", &changed);
            assert!(super::check(&fixture.0).is_err());

            let fixture = VersionFixture::new();
            let changed = fixture
                .read("Cargo.toml")
                .replace("\"tools/xtask\",", "\"tools/xtask\", \"packages/server\",");
            fixture.write("Cargo.toml", &changed);
            assert!(super::check(&fixture.0).is_err());

            let fixture = VersionFixture::new();
            let changed = fixture
                .read("packages/engine/Cargo.toml")
                .replace("    \"../server\",\n", "");
            fixture.write("packages/engine/Cargo.toml", &changed);
            assert!(super::check(&fixture.0).is_err());
        }

        #[test]
        fn versions_use_three_numeric_components_and_invalid_bumps_do_not_write() {
            for input in ["1.2", "1.2.3-beta.1", "1.2.3+build.4"] {
                assert!(super::parse_version(Some(input), "test").is_err());
            }
            let fixture = VersionFixture::new();
            let before = fixture.read("Cargo.toml");
            assert!(super::bump(&fixture.0, super::Group::Both, "invalid").is_err());
            assert_eq!(fixture.read("Cargo.toml"), before);
        }
    };
    (release) => {
        tests!(version_fixture);

        #[test]
        fn release_requires_committed_versions_and_unique_group_tags() {
            let fixture = VersionFixture::new();
            super::git(&fixture.0, &["init", "--quiet"]).unwrap();
            assert!(super::release_tags(&fixture.0, crate::versions::Group::Engine).is_err());
            super::git(&fixture.0, &["config", "user.name", "Version test"]).unwrap();
            super::git(&fixture.0, &["config", "user.email", "versions@example.test"]).unwrap();
            super::git(&fixture.0, &["add", "."]).unwrap();
            super::git(&fixture.0, &["commit", "--quiet", "-m", "Release fixture"]).unwrap();
            assert_eq!(super::release_tags(&fixture.0, crate::versions::Group::Both).unwrap(), ["engine-v0.1.0", "app-v0.1.0"]);
            super::git(&fixture.0, &["tag", "engine-v0.1.0"]).unwrap();
            assert!(super::release_tags(&fixture.0, crate::versions::Group::Engine).is_err());
            assert_eq!(super::release_tags(&fixture.0, crate::versions::Group::App).unwrap(), ["app-v0.1.0"]);
        }
    };
    (package) => {
use super::{manifest_value, now_ms, utc_timestamp, ArtifactEntry};

fn entry(part: &str, name: &str) -> ArtifactEntry {
    ArtifactEntry {
        part: part.to_owned(),
        file: yivacy_host::package::PackageFile {
            path: name.to_owned(),
            bytes: 42,
            sha256: "a".repeat(64),
        },
    }
}

#[test]
fn build_branches_overlap() {
    use std::sync::mpsc;
    use std::time::Duration;

    let (engine_started, wait_for_engine) = mpsc::channel();
    let (app_started, wait_for_app) = mpsc::channel();
    let (frontend_started, wait_for_frontend) = mpsc::channel();
    let result = super::run_build_branches(
        move || {
            engine_started.send(()).unwrap();
            wait_for_frontend
                .recv_timeout(Duration::from_secs(5))
                .expect("frontend must start while ENGINE is running");
            Ok(0)
        },
        move || {
            app_started.send(()).unwrap();
            wait_for_engine
                .recv_timeout(Duration::from_secs(5))
                .expect("ENGINE must start while APP is running");
            Ok(0)
        },
        move || {
            frontend_started.send(()).unwrap();
            wait_for_app
                .recv_timeout(Duration::from_secs(5))
                .expect("APP must start while the frontend is running");
            Ok(0)
        },
    );
    assert_eq!(result, Ok(0));
}

#[test]
fn build_branches_finish_before_reporting_exit_codes_or_spawn_errors() {
    use std::sync::atomic::{AtomicU8, Ordering};

    for (engine, app, frontend, expected) in [
        (Ok(0), Ok(0), Ok(0), Ok(0)),
        (Ok(17), Ok(0), Ok(0), Ok(17)),
        (Ok(0), Ok(18), Ok(0), Ok(18)),
        (Ok(0), Ok(0), Ok(19), Ok(19)),
        (Err("ENGINE spawn failed".to_owned()), Ok(0), Ok(0), Err("ENGINE spawn failed".to_owned())),
        (Ok(0), Err("APP spawn failed".to_owned()), Ok(0), Err("APP spawn failed".to_owned())),
        (Ok(0), Ok(0), Err("frontend spawn failed".to_owned()), Err("frontend spawn failed".to_owned())),
    ] {
        let finished = AtomicU8::new(0);
        let result = super::run_build_branches(
            || {
                finished.fetch_or(1, Ordering::Relaxed);
                engine
            },
            || {
                finished.fetch_or(2, Ordering::Relaxed);
                app
            },
            || {
                finished.fetch_or(4, Ordering::Relaxed);
                frontend
            },
        );
        assert_eq!(finished.load(Ordering::Relaxed), 7);
        assert_eq!(result, expected);
    }
}

#[test]
fn frontend_sync_preserves_unchanged_assets_and_replaces_changed_output() {
    use std::fs::{self, File, FileTimes};
    use std::time::{Duration, UNIX_EPOCH};

    let root = std::env::temp_dir().join(format!(
        "yivacy-xtask-frontend-sync-{}-{}",
        std::process::id(),
        now_ms()
    ));
    let source = root.join("build");
    let destination = root.join("dist");
    fs::create_dir_all(source.join("assets")).unwrap();
    fs::write(source.join("index.html"), b"original page").unwrap();
    fs::write(source.join("assets/logo.svg"), b"logo").unwrap();
    fs::write(source.join("assets/old.js"), b"old script").unwrap();
    super::sync_frontend_dist(&source, &destination).unwrap();

    let old_time = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    for path in ["index.html", "assets/logo.svg"] {
        File::options().write(true).open(destination.join(path)).unwrap()
            .set_times(FileTimes::new().set_modified(old_time)).unwrap();
    }
    super::sync_frontend_dist(&source, &destination).unwrap();
    for path in ["index.html", "assets/logo.svg"] {
        assert_eq!(fs::metadata(destination.join(path)).unwrap().modified().unwrap(), old_time);
    }

    fs::write(source.join("index.html"), b"updated page").unwrap();
    fs::remove_file(source.join("assets/old.js")).unwrap();
    fs::write(source.join("assets/new.js"), b"new script").unwrap();
    fs::create_dir_all(destination.join("obsolete/nested")).unwrap();
    fs::write(destination.join("obsolete/nested/file.js"), b"obsolete script").unwrap();
    super::sync_frontend_dist(&source, &destination).unwrap();
    assert_eq!(fs::read(destination.join("index.html")).unwrap(), b"updated page");
    assert_ne!(fs::metadata(destination.join("index.html")).unwrap().modified().unwrap(), old_time);
    assert_eq!(fs::metadata(destination.join("assets/logo.svg")).unwrap().modified().unwrap(), old_time);
    assert_eq!(fs::read(destination.join("assets/new.js")).unwrap(), b"new script");
    assert!(!destination.join("assets/old.js").exists());
    assert!(!destination.join("obsolete").exists());
    fs::remove_dir_all(root).unwrap();
}

#[test]
fn manifest_records_profile_and_files_without_protocol_versions() {
    let entries = [
        entry("server", "yivacy-server.exe"),
        entry("tsf", "yivacy_tsf.dll"),
        entry("config", "config.default.json"),
    ];
    let built_ms = now_ms();
    let manifest = manifest_value(
        &crate::versions::Versions {
            app: semver::Version::new(1, 2, 3),
            engine: semver::Version::new(2, 3, 4),
        },
        "release",
        built_ms,
        &utc_timestamp(built_ms),
        &entries,
        Some("d089394"),
        true,
    );
    assert_eq!(manifest["product"], "Yivacy IME");
    assert_eq!(manifest["app_version"], "1.2.3");
    assert_eq!(manifest["engine_version"], "2.3.4");
    assert_eq!(manifest["profile"], "release");
    assert!(manifest.get("protocols").is_none());
    assert_eq!(manifest["files"][1]["path"], "yivacy_tsf.dll");
    assert_eq!(manifest["files"][1]["bytes"], 42);
    assert_eq!(manifest["files"][0]["part"], "server");
    assert_eq!(manifest["files"][2]["path"], "config.default.json");
    assert_eq!(manifest["built_ms"], built_ms);
    assert_eq!(manifest["git_head"], "d089394");
    assert_eq!(manifest["git_dirty"], true);
    let built_utc = manifest["built_utc"].as_str().unwrap_or_default();
    assert!(built_utc.ends_with('Z'), "{built_utc}");
    assert_eq!(built_utc.len(), 20, "{built_utc}");
}

#[test]
fn package_removes_retired_artifacts_without_changing_other_files() {
    let output_dir = std::env::temp_dir().join(format!(
        "yivacy-xtask-retired-artifacts-{}-{}",
        std::process::id(),
        now_ms()
    ));
    std::fs::create_dir(&output_dir).expect("package fixture directory should be created");
    for name in super::RETIRED_ARTIFACTS {
        let path = output_dir.join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"retired artifact")
            .expect("stale package file should be written");
    }
    std::fs::write(output_dir.join("preserved.txt"), b"preserve")
        .expect("unrelated package file should be written");

    let active_dictionary = output_dir.join(super::DEFAULT_DICTIONARY_SOURCE_PATH);
    std::fs::create_dir_all(active_dictionary.parent().unwrap()).unwrap();
    std::fs::write(&active_dictionary, b"active dictionary").unwrap();

    super::remove_retired_artifacts(&output_dir).expect("retired artifacts should be removed");
    super::remove_retired_artifacts(&output_dir)
        .expect("repackaging without retired artifacts should succeed");

    for name in super::RETIRED_ARTIFACTS {
        assert!(
            !output_dir.join(name).exists(),
            "stale package file {name} should be removed"
        );
    }
    assert_eq!(
        std::fs::read(output_dir.join("preserved.txt")).unwrap(),
        b"preserve"
    );
    assert_eq!(std::fs::read(active_dictionary).unwrap(), b"active dictionary");
    std::fs::remove_dir_all(output_dir).expect("package fixture should be removed");
}

#[test]
fn package_default_runtime_config_matches_defaults() {
    let root = std::env::temp_dir().join(format!(
        "yivacy-xtask-default-config-{}-{}",
        std::process::id(),
        now_ms()
    ));
    super::write_default_runtime_config(&root).expect("the default config should be generated");
    let bytes = std::fs::read(root.join(super::DEFAULT_RUNTIME_CONFIG_SOURCE))
        .expect("the generated config should exist");
    let config: yivacy_host::RuntimeConfig =
        serde_json::from_slice(&bytes).expect("the generated config should parse");
    assert_eq!(config, yivacy_host::RuntimeConfig::default());
    std::fs::remove_dir_all(root).expect("the temporary config fixture should be removed");
}

#[test]
fn default_package_does_not_require_or_stage_external_grammar_models() {
    let artifacts = super::packaged_artifacts("release");
    assert!(artifacts
        .iter()
        .any(|artifact| artifact.name == super::DEFAULT_DICTIONARY_SOURCE_PATH));
    assert!(artifacts
        .iter()
        .all(|artifact| !artifact.name.ends_with(".gram")));

    let root = std::env::temp_dir().join(format!(
        "yivacy-xtask-no-grammar-{}-{}",
        std::process::id(),
        now_ms()
    ));
    write_default_dictionary(&root);
    assert!(super::ensure_default_dictionary_payload(&root).is_ok());
    assert!(!root.join("assets/models").exists());
    std::fs::remove_dir_all(root).expect("temporary package fixture should be removed");
}

#[test]
fn default_package_rejects_a_dictionary_source_without_rows() {
    let root = std::env::temp_dir().join(format!(
        "yivacy-xtask-empty-dictionary-{}-{}",
        std::process::id(),
        now_ms()
    ));
    let source = root.join(super::DEFAULT_DICTIONARY_SOURCE_PATH);
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, "name: empty\ncolumns: [text, code]\n...\n").unwrap();
    std::fs::write(
        root.join(super::DEFAULT_DICTIONARY_LICENSES_PATH),
        b"license fixture",
    )
    .unwrap();

    assert!(super::ensure_default_dictionary_payload(&root)
        .expect_err("an empty default dictionary should be rejected")
        .contains("produced no rows"));
    std::fs::remove_dir_all(root).expect("temporary package fixture should be removed");
}

#[test]
fn default_dictionary_verification_caches_valid_sources_and_rebuilds_on_change() {
    let root = std::env::temp_dir().join(format!(
        "yivacy-xtask-dict-cache-{}-{}",
        std::process::id(),
        now_ms()
    ));
    write_default_dictionary(&root);
    assert_eq!(super::ensure_default_dictionary_payload_checked(&root), Ok(true));
    assert_eq!(super::ensure_default_dictionary_payload_checked(&root), Ok(false));

    std::fs::remove_file(root.join(super::DEFAULT_DICTIONARY_LICENSES_PATH)).unwrap();
    assert!(super::ensure_default_dictionary_payload_checked(&root)
        .expect_err("missing license must reject even when source digest matches")
        .contains("license is missing"));

    std::fs::write(root.join(super::DEFAULT_DICTIONARY_LICENSES_PATH), b"license fixture").unwrap();
    assert_eq!(super::ensure_default_dictionary_payload_checked(&root), Ok(false));

    std::fs::write(
        root.join(super::DEFAULT_DICTIONARY_SOURCE_PATH),
        "name: empty\ncolumns: [text, code]\n...\n",
    )
    .unwrap();
    assert!(super::ensure_default_dictionary_payload_checked(&root)
        .expect_err("modified empty source must bypass cache and fail")
        .contains("produced no rows"));
    std::fs::remove_dir_all(root).expect("temporary dictionary cache fixture should be removed");
}

#[test]
fn build_dictionary_compiles_a_file_and_a_merged_source_directory() {
    let root = std::env::temp_dir().join(format!(
        "yivacy-xtask-build-dictionary-{}-{}",
        std::process::id(),
        now_ms()
    ));
    write_default_dictionary(&root);
    let fixture = root.join("tests/fixtures/dictionary.dict.yaml");
    std::fs::create_dir_all(fixture.parent().unwrap()).unwrap();
    std::fs::write(&fixture, DEFAULT_DICTIONARY_FIXTURE).unwrap();
    assert_eq!(
        crate::build_dictionary(&root, &[]).unwrap(),
        0,
        "the default fixture should build"
    );
    let image = yivacy_dict::load_image_file(&root.join("build/base.bin"))
        .expect("the fixture image should load");
    assert_eq!(image.candidate_count(), 5);

    let source = root.join("assets/dictionary");
    std::fs::write(
        source.join("extra.dict.yaml"),
        "name: extra\ncolumns: [text, code, weight]\n...\n词典\tshu ru fa\t7\n",
    )
    .unwrap();
    let args = ["--source", "assets/dictionary", "--out", "build/dictionary.bin"]
        .map(str::to_owned);
    assert_eq!(crate::build_dictionary(&root, &args).unwrap(), 0);
    let merged = yivacy_dict::load_image_file(&root.join("build/dictionary.bin"))
        .expect("the merged image should load");
    assert_eq!(merged.candidate_count(), 6);
    std::fs::remove_dir_all(root).expect("temporary dictionary fixture should be removed");
}

/// Writes a valid bundled source plus the license next to it.
fn write_default_dictionary(root: &std::path::Path) {
    let source = root.join(super::DEFAULT_DICTIONARY_SOURCE_PATH);
    std::fs::create_dir_all(source.parent().unwrap()).unwrap();
    std::fs::write(&source, DEFAULT_DICTIONARY_FIXTURE).unwrap();
    std::fs::write(
        root.join(super::DEFAULT_DICTIONARY_LICENSES_PATH),
        b"license fixture",
    )
    .unwrap();
}

/// Five rows shared with the installer fixture; no diagnostics.
const DEFAULT_DICTIONARY_FIXTURE: &str = "name: fixture\nversion: \"1\"\nsort: by_weight\ncolumns: [text, code, weight]\n...\n输入法\tshurufa\t120\n输入\tshuru\t100\n书\tshu\t100\n数\tshu\t90\n树\tshu\t80\n";

#[test]
fn utc_timestamps_are_calendar_correct() {
    // Expected values cross-checked against .NET's
    // DateTimeOffset.FromUnixTimeSeconds.
    assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00Z");
    assert_eq!(utc_timestamp(951_782_400_000), "2000-02-29T00:00:00Z");
    assert_eq!(utc_timestamp(1_700_000_000_000), "2023-11-14T22:13:20Z");
    assert_eq!(utc_timestamp(1_797_000_000_000), "2026-12-11T14:40:00Z");
}

    };
    (boundaries) => {
use crate::workspace_root;

#[test]
fn source_paths_stay_inside_the_owning_crate() {
    let fixture = std::env::temp_dir().join(format!(
        "yivacy-source-boundary-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    let component = fixture.join("component");
    let source = component.join("src");
    std::fs::create_dir_all(source.join("nested")).unwrap();
    std::fs::write(source.join("shared.rs"), "pub fn shared() {}\n").unwrap();
    let module = source.join("nested/mod.rs");
    std::fs::write(&module, "#[path = \"../shared.rs\"]\nmod shared;\n").unwrap();
    super::check_source_module_paths(&component).expect("in-crate paths are allowed");

    std::fs::write(fixture.join("other_component.rs"), "pub fn shared() {}\n").unwrap();
    std::fs::write(&module, "#[path = \"../../../other_component.rs\"]\nmod shared;\n").unwrap();
    let error = super::check_source_module_paths(&component)
        .expect_err("cross-crate source sharing must use Cargo dependencies");
    assert!(error.contains("outside its crate"), "{error}");
    std::fs::remove_dir_all(fixture).unwrap();
}

#[test]
fn shared_host_services_do_not_link_engine_implementation() {
    let root = workspace_root().expect("repository root is discoverable");
    let manifest = super::read_manifest(&root, super::HOST_MANIFEST).unwrap();
    super::check_manifest_dependencies(&manifest, super::HOST_ALLOWED, "shared host services")
        .expect("host configuration and file operations are independent of the engine");
    let invalid = "[dependencies]\nyivacy-model.workspace = true\n";
    assert!(super::check_manifest_dependencies(&invalid.parse().unwrap(), super::HOST_ALLOWED, "shared host services").is_err());
}

/// The manifests the boundary guard reads are the repository's own, so the
/// guard is tested against the real files rather than a fixture that can drift.
#[test]
fn the_server_manifest_links_only_the_engine_ipc_and_host_facades() {
    let root = workspace_root().expect("repository root is discoverable");
    let manifest = super::read_manifest(&root, super::SERVER_MANIFEST)
        .expect("the server manifest is tracked");
    assert!(
        !super::manifest_sections(&manifest).any(|section| section == "lib"),
        "the engine server must stay a binary"
    );
    super::check_manifest_dependencies(&manifest, super::SERVER_ALLOWED, "the engine server")
        .expect("the server links the engine, IPC, and host facades only");
    assert!(
        root.join("packages/server/src/main.rs").is_file(),
        "the server keeps its binary entry point"
    );
}

#[test]
fn the_engine_facade_manifest_has_no_platform_section() {
    let root = workspace_root().expect("repository root is discoverable");
    let manifest = super::read_manifest(&root, super::ENGINE_MANIFEST)
        .expect("the engine facade manifest is tracked");
    assert!(
        !super::manifest_sections(&manifest).any(|section| section.starts_with("target.")),
        "the engine facade must stay platform-neutral"
    );
    super::check_manifest_dependencies(&manifest, super::CORE_ALLOWED, "the engine facade")
        .expect("the facade links its own crates only");
}

#[test]
fn engine_platform_guard_rejects_os_specific_sources() {
    for source in [
        "#[cfg(windows)] fn host() {}",
        "#[cfg(not(windows))] fn portable_host() {}",
        "std::os::windows::ffi::OsStrExt",
        "windows::Win32::Storage::FileSystem",
        "#[cfg(target_os = \"linux\")] fn host() {}",
        "#[cfg(target_family = \"unix\")] fn host() {}",
    ] {
        assert!(
            super::engine_platform_marker(source).is_some(),
            "platform-specific source should be rejected: {source}"
        );
    }
}

#[test]
fn engine_platform_guard_checks_sources_and_skips_build_output() {
    let root = std::env::temp_dir().join(format!(
        "yivacy-engine-platform-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    let engine = root.join("packages/engine");
    std::fs::create_dir_all(engine.join("src")).unwrap();
    std::fs::create_dir_all(engine.join("target/debug/build")).unwrap();
    std::fs::write(engine.join("src/lib.rs"), "pub fn portable() {}\n").unwrap();
    std::fs::write(engine.join("target/debug/build/generated.rs"), "windows::Win32\n").unwrap();
    super::check_engine_platform_neutral(&root).expect("build output is outside the source boundary");

    std::fs::write(engine.join("src/lib.rs"), "windows::Win32\n").unwrap();
    assert!(super::check_engine_platform_neutral(&root)
        .expect_err("platform-specific source is still rejected")
        .contains("lib.rs"));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn the_candidate_window_dependencies_match_its_shared_surface() {
    let root = workspace_root().expect("repository root is discoverable");
    let manifest = super::read_manifest(&root, super::FRONTEND_MANIFEST)
        .expect("the candidate window manifest is tracked");
    let mut declared = super::manifest_dependencies(&manifest)
        .into_iter()
        .map(|(_, name)| name)
        .filter(|name| name.starts_with("yivacy-"))
        .collect::<Vec<_>>();
    declared.sort_unstable();
    assert_eq!(
        declared,
        ["yivacy-host", "yivacy-ipc", "yivacy-rime-import", "yivacy-winpipe"],
        "the candidate window uses only its declared shared crates"
    );
}

#[test]
fn dependency_manifests_are_read_per_section() {
    let manifest = r#"
[package]
name = "yivacy-server"

[dependencies]
yivacy-ipc.workspace = true
yivacy-engine = { path = "../engine" }

[dev-dependencies]
yivacy-dict = { path = "../engine/src/yivacy-dict" }

[workspace.dependencies]
yivacy-model = { path = "src/yivacy-model" }
"#;
    assert_eq!(
        super::manifest_dependencies(&manifest.parse().unwrap()),
        vec![
            ("dependencies".to_owned(), "yivacy-ipc".to_owned()),
            ("dependencies".to_owned(), "yivacy-engine".to_owned()),
            ("dev-dependencies".to_owned(), "yivacy-dict".to_owned()),
        ]
    );
    // Test-only entries never reach the packaged artifact, so they are allowed
    // even when the shipped allowlist would reject them.
    super::check_manifest_dependencies(&manifest.parse().unwrap(), super::SERVER_ALLOWED, "the engine server")
        .expect("only shipped dependencies are checked");
}

#[test]
fn a_shipped_dependency_outside_the_allowlist_is_rejected() {
    let manifest = "[dependencies]\nyivacy-ipc.workspace = true\nyivacy-model.workspace = true";
    let error =
        super::check_manifest_dependencies(&manifest.parse().unwrap(), super::SERVER_ALLOWED, "the engine server")
            .expect_err("an unrelated engine crate must not be a server dependency");
    assert!(error.contains("yivacy-model"), "{error}");

    let library = "[dependencies]\nyivacy-dict.workspace = true\n\n[target.'cfg(windows)'.dependencies]\nwindows.workspace = true\n";
    assert!(
        super::check_manifest_dependencies(&library.parse().unwrap(), super::CORE_ALLOWED, "the algorithm library")
            .is_err(),
        "a platform crate must not be an algorithm library dependency"
    );
    assert!(
        super::manifest_sections(&library.parse().unwrap()).any(|section| section.starts_with("target.")),
        "the target section is visible to the platform-neutral guard"
    );
}

    };
    (main) => {
        #[test]
        fn frontend_dependency_stamp_ignores_version_bumps_and_tracks_lockfile_changes() {
            let root = std::env::temp_dir().join(format!(
                "yivacy-xtask-frontend-stamp-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let frontend = root.join(super::FRONTEND_DIR);
            std::fs::create_dir_all(frontend.join("node_modules")).unwrap();
            std::fs::write(
                frontend.join("package.json"),
                r#"{"name":"yivacy-ui","version":"0.15.1","dependencies":{"react":"^19.1.0"}}"#,
            )
            .unwrap();
            std::fs::write(
                frontend.join("package-lock.json"),
                r#"{"name":"yivacy-ui","version":"0.15.1","lockfileVersion":3,"packages":{"":{"version":"0.15.1","dependencies":{"react":"^19.1.0"}},"node_modules/react":{"version":"19.1.0"}}}"#,
            )
            .unwrap();

            let initial = super::frontend_dependency_digest(&root).unwrap();
            assert!(!super::frontend_dependencies_current(&root, &initial));

            std::fs::write(root.join(super::FRONTEND_LOCK_MARKER), "{}").unwrap();
            std::fs::write(root.join(super::FRONTEND_DEPS_STAMP), &initial).unwrap();
            assert!(super::frontend_dependencies_current(&root, &initial));

            std::fs::write(
                frontend.join("package.json"),
                r#"{"name":"yivacy-ui","version":"0.15.2","dependencies":{"react":"^19.1.0"}}"#,
            )
            .unwrap();
            std::fs::write(
                frontend.join("package-lock.json"),
                r#"{"name":"yivacy-ui","version":"0.15.2","lockfileVersion":3,"packages":{"":{"version":"0.15.2","dependencies":{"react":"^19.1.0"}},"node_modules/react":{"version":"19.1.0"}}}"#,
            )
            .unwrap();
            let bumped = super::frontend_dependency_digest(&root).unwrap();
            assert_eq!(bumped, initial);
            assert!(super::frontend_dependencies_current(&root, &bumped));

            std::fs::write(
                frontend.join("package-lock.json"),
                r#"{"name":"yivacy-ui","version":"0.15.2","lockfileVersion":3,"packages":{"":{"version":"0.15.2","dependencies":{"react":"^19.2.0"}},"node_modules/react":{"version":"19.2.0"}}}"#,
            )
            .unwrap();
            let changed = super::frontend_dependency_digest(&root).unwrap();
            assert_ne!(changed, initial);
            assert!(!super::frontend_dependencies_current(&root, &changed));

            std::fs::remove_dir_all(root).unwrap();
        }
    };
}
