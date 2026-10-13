use super::{
    manifest_value, now_ms, protocol_version, utc_timestamp, workspace_root, ArtifactEntry,
};

fn entry(part: &str, name: &str) -> ArtifactEntry {
    ArtifactEntry {
        part: part.to_owned(),
        path: name.to_owned(),
        bytes: 42,
        sha256: "a".repeat(64),
    }
}

#[test]
fn protocol_versions_come_from_the_contract_sources() {
    let root = workspace_root().expect("repository root is discoverable");
    for (channel, source) in super::IPC_CHANNEL_SOURCES {
        let version = protocol_version(&root, channel, source)
            .unwrap_or_else(|error| panic!("{channel}: {error}"));
        assert_eq!(
            version,
            if *channel == "engine" { 3 } else { 4 },
            "{channel} protocol version"
        );
    }
    assert!(protocol_version(&root, "missing", "src/shared/ipc/src/engine.rs").is_err());
}

#[test]
fn manifest_records_profile_protocols_and_files() {
    let entries = [
        entry("server", "yivacy-server.exe"),
        entry("tsf", "yivacy_tsf.dll"),
        entry("installer", "install.ps1"),
    ];
    let protocols = vec![("candidate".to_owned(), 2u16), ("engine".to_owned(), 1u16)];
    let built_ms = now_ms();
    let manifest = manifest_value(
        "release",
        built_ms,
        &utc_timestamp(built_ms),
        &protocols,
        &entries,
        Some("d089394"),
        true,
    );
    assert_eq!(manifest["product"], "Yivacy IME");
    assert_eq!(manifest["profile"], "release");
    assert_eq!(manifest["protocols"]["engine"], 1);
    assert_eq!(manifest["protocols"]["candidate"], 2);
    assert_eq!(manifest["files"][1]["path"], "yivacy_tsf.dll");
    assert_eq!(manifest["files"][1]["bytes"], 42);
    assert_eq!(manifest["files"][0]["part"], "server");
    assert_eq!(manifest["files"][2]["path"], "install.ps1");
    assert_eq!(manifest["built_ms"], built_ms);
    assert_eq!(manifest["git_head"], "d089394");
    assert_eq!(manifest["git_dirty"], true);
    let built_utc = manifest["built_utc"].as_str().unwrap_or_default();
    assert!(built_utc.ends_with('Z'), "{built_utc}");
    assert_eq!(built_utc.len(), 20, "{built_utc}");
}

#[test]
fn every_file_the_installer_requires_is_packaged() {
    let root = workspace_root().expect("repository root is discoverable");
    let template = std::fs::read_to_string(root.join(super::INSTALL_SCRIPT_TEMPLATE))
        .expect("the install script template is tracked");
    // The installer names its files in top-level `$<something>Name = "file"`
    // assignments; the function-local ones are indented, so requiring column
    // zero keeps only the declared package contents.
    let required: Vec<String> = template
        .lines()
        .filter(|line| line.starts_with('$'))
        .filter_map(|line| line.split_once(" = \""))
        .filter(|(name, _)| name.ends_with("Name"))
        .filter_map(|(_, value)| value.split_once('"').map(|(file, _)| file.to_owned()))
        .collect();
    assert!(
        required.contains(&super::UNINSTALL_SCRIPT_NAME.to_owned()),
        "the installer declares {UNINSTALL_SCRIPT_NAME}: {required:?}",
        UNINSTALL_SCRIPT_NAME = super::UNINSTALL_SCRIPT_NAME
    );
    let staged: Vec<&str> = super::packaged_artifacts("release")
        .iter()
        .map(|artifact| artifact.name)
        .collect();
    for file in &required {
        let file = file.replace('\\', "/");
        assert!(
            staged.contains(&file.as_str())
                || file == super::UNINSTALL_SCRIPT_NAME
                || file == super::INSTALL_SCRIPT_NAME,
            "{file} is required by {} but cargo xtask package does not stage it",
            super::INSTALL_SCRIPT_TEMPLATE
        );
    }
}

#[test]
fn utc_timestamps_are_calendar_correct() {
    // Expected values cross-checked against .NET's
    // DateTimeOffset.FromUnixTimeSeconds.
    assert_eq!(utc_timestamp(0), "1970-01-01T00:00:00Z");
    assert_eq!(utc_timestamp(951_782_400_000), "2000-02-29T00:00:00Z");
    assert_eq!(utc_timestamp(1_700_000_000_000), "2023-11-14T22:13:20Z");
    assert_eq!(utc_timestamp(1_797_000_000_000), "2026-12-11T14:40:00Z");
}

#[test]
fn the_install_script_template_is_versioned_and_written_with_a_header() {
    let root = workspace_root().expect("repository root is discoverable");
    let template = std::fs::read_to_string(root.join(super::INSTALL_SCRIPT_TEMPLATE))
        .expect("the install script template is tracked");
    assert!(
        template.contains("param("),
        "the script keeps its parameter block"
    );
    assert!(
        template.contains("tsf register"),
        "the script registers the staged DLL"
    );
    assert!(
        template.contains("yivacy-ui.exe"),
        "the script starts the window"
    );
}

/// The manifests the boundary guard reads are the repository's own, so the
/// guard is tested against the real files rather than a fixture that can drift.
#[test]
fn the_server_manifest_links_only_the_engine_and_ipc_facades() {
    let root = workspace_root().expect("repository root is discoverable");
    let manifest = std::fs::read_to_string(root.join(super::SERVER_MANIFEST))
        .expect("the server manifest is tracked");
    assert!(
        !super::manifest_sections(&manifest).any(|section| section == "lib"),
        "the engine server must stay a binary"
    );
    super::check_manifest_dependencies(&manifest, super::SERVER_ALLOWED, "the engine server")
        .expect("the server links the engine and IPC facades only");
    assert!(
        root.join("src/server/src/main.rs").is_file(),
        "the server keeps its binary entry point"
    );
}

#[test]
fn the_engine_facade_manifest_has_no_platform_section() {
    let root = workspace_root().expect("repository root is discoverable");
    let manifest = std::fs::read_to_string(root.join(super::CORE_MANIFEST))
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
fn the_candidate_window_depends_on_data_tools_and_the_contract_only() {
    let root = workspace_root().expect("repository root is discoverable");
    let manifest = std::fs::read_to_string(root.join(super::FRONTEND_MANIFEST))
        .expect("the candidate window manifest is tracked");
    let mut declared = manifest
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.split_once('='))
        .map(|(name, _)| name.trim())
        .filter(|name| name.starts_with("yivacy-"))
        .collect::<Vec<_>>();
    declared.sort_unstable();
    assert_eq!(
        declared,
        ["yivacy-data", "yivacy-ipc", "yivacy-pack", "yivacy-winpipe"],
        "the window uses data tools and the wire contract directly"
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
"#;
    assert_eq!(
        super::manifest_dependencies(manifest),
        vec![
            ("dependencies".to_owned(), "yivacy-ipc".to_owned()),
            ("dependencies".to_owned(), "yivacy-engine".to_owned()),
            ("dev-dependencies".to_owned(), "yivacy-dict".to_owned()),
        ]
    );
    // Test-only entries never reach the packaged artifact, so they are allowed
    // even when the shipped allowlist would reject them.
    super::check_manifest_dependencies(manifest, super::SERVER_ALLOWED, "the engine server")
        .expect("only shipped dependencies are checked");
}

#[test]
fn a_shipped_dependency_outside_the_allowlist_is_rejected() {
    let manifest = "[dependencies]\nyivacy-ipc.workspace = true\nyivacy-ffi.workspace = true";
    let error =
        super::check_manifest_dependencies(manifest, super::SERVER_ALLOWED, "the engine server")
            .expect_err("an unrelated engine crate must not be a server dependency");
    assert!(error.contains("yivacy-ffi"), "{error}");

    let library = "[dependencies]\nyivacy-runtime.workspace = true\n\n[target.'cfg(windows)'.dependencies]\nwindows.workspace = true\n";
    assert!(
        super::check_manifest_dependencies(library, super::CORE_ALLOWED, "the algorithm library")
            .is_err(),
        "a platform crate must not be an algorithm library dependency"
    );
    assert!(
        super::manifest_sections(library).any(|section| section.starts_with("target.")),
        "the target section is visible to the platform-neutral guard"
    );
}
