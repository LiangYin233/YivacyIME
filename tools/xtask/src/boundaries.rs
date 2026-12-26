use super::{APP_MANIFEST, ENGINE_MANIFEST, ENGINE_TARGET_DIR, FRONTEND_MANIFEST};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;
use toml_edit::{DocumentMut, Item, Table, Value};

/// Windows engine server manifest: engine, IPC, and shared host services.
const SERVER_MANIFEST: &str = "app/windows/server/Cargo.toml";
/// Host component source roots whose modules stay inside their owning crates.
const HOST_COMPONENTS: &[&str] = &[
    "app/windows/server",
    "app/windows/tsf",
    "app/ui/src-tauri",
    "app/shared/host",
    "app/shared/logging",
    "app/windows/winres",
    "app/windows/registration",
    "tools/xtask",
    "tools/harness",
];
/// Engine crates that must never enter the TSF bridge binary.
///
/// The bridge is loaded by ctfmon and by every TSF host process, so linking an
/// engine crate — the facade or any crate it composes — would force a host
/// restart for every backend change.
const BRIDGE_FORBIDDEN: &[&str] = &[
    "yivacy-host",
    "sha2",
    "yivacy-types",
    "yivacy-dict",
    "yivacy-extensions",
    "yivacy-lm",
    "yivacy-model",
    "yivacy-pinyin",
    "yivacy-user",
    "yivacy-engine",
    "yivacy-ffi",
    "yivacy-server",
    "yivacy-harness",
];

/// Bridge crates that must never enter the engine server.
const SERVER_FORBIDDEN: &[&str] = &[
    "serde_yaml",
    "serde-saphyr",
    "yivacy-ffi",
    "yivacy-tsf",
    "yivacy-harness",
];

/// Crates the engine server links directly for runtime orchestration, persistence, transport, and host services.
const SERVER_ALLOWED: &[&str] = &[
    "windows",
    "log",
    "yivacy-logging",
    "serde",
    "yivacy-engine",
    "yivacy-ipc",
    "yivacy-host",
    "yivacy-user",
    "yivacy-winpipe",
];

/// Build-script-only crates allowed for the engine server.
const SERVER_BUILD_ALLOWED: &[&str] = &["yivacy-winres"];

/// Portable engine crates whose source modules must stay inside their owning crates.
const ENGINE_COMPONENTS: &[&str] = &[
    "engine/crates/rules",
    "engine/crates/types",
    "engine/crates/pinyin",
    "engine/crates/dict",
    "engine/crates/extensions",
    "engine/crates/lm",
    "engine/crates/user",
    "engine/crates/model",
    "engine/crates/engine",
    "engine/ffi",
];

const DICT_MANIFEST: &str = "engine/crates/dict/Cargo.toml";
const DICT_COMPILER_ONLY: &[&str] = &["ferrous-opencc", "pinyin", "serde-saphyr", "sha2"];

/// Declarative dependency allowlists: `(manifest, allowed_deps, subject)`.
const CRATE_ALLOWLISTS: &[(&str, &[&str], &str)] = &[
    (
        "app/shared/host/Cargo.toml",
        &[
            "memmap2",
            "serde",
            "serde_json",
            "sha2", // Package file digests and stable database ownership keys.
            "tempfile",
            "yivacy-ipc",
            "yivacy-dict",
            "yivacy-rules",
            "windows",
        ],
        "shared host services",
    ),
    (
        "engine/crates/engine/Cargo.toml",
        &[
            "yivacy-dict",
            "yivacy-extensions",
            "yivacy-lm",
            "yivacy-model",
            "yivacy-pinyin",
            "yivacy-rules",
            "yivacy-types",
        ],
        "the engine facade",
    ),
    (
        "engine/crates/rules/Cargo.toml",
        &["serde"],
        "the engine rules crate",
    ),
    (
        "engine/crates/types/Cargo.toml",
        &["serde", "yivacy-rules"],
        "the engine types crate",
    ),
    (
        "engine/crates/pinyin/Cargo.toml",
        &["yivacy-rules", "yivacy-types"],
        "the engine pinyin crate",
    ),
    (
        DICT_MANIFEST,
        &[
            "ferrous-opencc",
            "pinyin",
            "rustc-hash",
            "serde",
            "serde-saphyr",
            "sha2",
            "yivacy-pinyin",
            "yivacy-types",
        ],
        "the engine dictionary crate",
    ),
    (
        "engine/crates/user/Cargo.toml",
        &[
            "rusqlite",
            "serde",
            "serde_json",
            "yivacy-pinyin",
            "yivacy-rules",
            "yivacy-types",
        ],
        "the engine user crate",
    ),
    (
        "engine/crates/model/Cargo.toml",
        &[
            "rustc-hash",
            "yivacy-dict",
            "yivacy-lm",
            "yivacy-pinyin",
            "yivacy-rules",
            "yivacy-types",
        ],
        "the engine model crate",
    ),
    (
        "engine/crates/extensions/Cargo.toml",
        &[
            "ferrous-opencc",
            "serde",
            "serde_json",
            "yivacy-pinyin",
            "yivacy-rules",
            "yivacy-types",
        ],
        "the engine extensions crate",
    ),
    // `yivacy-lm` reads models trained outside this repository and stays below the decoder.
    (
        "engine/crates/lm/Cargo.toml",
        &[
            "ort",
            "pinyin",
            "rustc-hash",
            "serde",
            "serde_json",
            "yivacy-rules",
            "yivacy-types",
        ],
        "the engine language models crate",
    ),
    // The C FFI crate bridges the portable engine and must stay platform-neutral too.
    (
        "engine/ffi/Cargo.toml",
        &[
            "serde",
            "serde_json",
            "yivacy-engine",
            "yivacy-dict",
            "yivacy-user",
        ],
        "the engine C FFI crate",
    ),
];

/// Verifies the dependency seams before anything is built.
pub(super) fn check_boundaries_inner(root: &Path) -> Result<(), String> {
    let bridge = dependency_tree(root, APP_MANIFEST, "yivacy-tsf")?;
    require_dependency_state(&bridge, BRIDGE_FORBIDDEN, false, |forbidden| {
        format!(
            "the TSF bridge must not depend on {forbidden}; publish the value through yivacy-ipc instead"
        )
    })?;
    require_dependency_state(&bridge, &["yivacy-ipc"], true, |_| {
        "the TSF bridge must depend on yivacy-ipc".to_owned()
    })?;

    let server = dependency_tree(root, APP_MANIFEST, "yivacy-server")?;
    require_dependency_state(&server, SERVER_FORBIDDEN, false, |forbidden| {
        format!("the engine server must not depend on {forbidden}")
    })?;
    require_dependency_state(&server, SERVER_ALLOWED, true, |dependency| {
        format!("the engine server must link {dependency} through its public boundary")
    })?;

    // The server is a process, not a library: nothing may link it.
    let server_manifest = read_manifest(root, SERVER_MANIFEST)?;
    if server_manifest
        .as_table()
        .get("lib")
        .is_some_and(|item| item.is_table())
    {
        return Err(format!(
            "the engine server must stay a binary; remove the [lib] target from {SERVER_MANIFEST}"
        ));
    }
    check_manifest_dependencies(
        &server_manifest,
        SERVER_ALLOWED,
        SERVER_BUILD_ALLOWED,
        "the engine server",
    )?;

    for &(manifest_path, allowed, subject) in CRATE_ALLOWLISTS {
        let manifest = read_manifest(root, manifest_path)?;
        check_manifest_dependencies(&manifest, allowed, &[], subject)?;
        if manifest_path == DICT_MANIFEST {
            check_optional_dependencies(&manifest, DICT_COMPILER_ONLY, subject)?;
        }
    }
    for component in HOST_COMPONENTS.iter().chain(ENGINE_COMPONENTS) {
        check_source_module_paths(&root.join(component))?;
    }
    check_model_internal_layers(root)?;
    check_tree_platform_neutral(
        root,
        &root.join("engine"),
        Some(&root.join(ENGINE_TARGET_DIR)),
    )?;

    // The UI compiles dictionaries via host and verifies Windows registration.
    // Its manifest also carries non-yivacy dependencies, so only the `yivacy-`
    // entries can be checked against the allowlist here.
    let frontend = read_manifest(root, FRONTEND_MANIFEST)?;
    const FRONTEND_ALLOWED: &[&str] = &[
        "yivacy-logging",
        "yivacy-host",
        "yivacy-ipc",
        "yivacy-winpipe",
        "yivacy-registration",
    ];
    for (section, name) in manifest_dependencies(&frontend) {
        // Test-only dependencies never reach the packaged candidate window.
        if section.ends_with("dev-dependencies") {
            continue;
        }
        if name.starts_with("yivacy-") && !FRONTEND_ALLOWED.contains(&name.as_str()) {
            return Err(format!(
                "the candidate window may only depend on {FRONTEND_ALLOWED:?}, found {name}"
            ));
        }
    }
    check_workspace_config(root)?;
    Ok(())
}

/// A path attribute may organize modules inside a crate, but must not import
/// another component's implementation behind Cargo's dependency graph.
fn check_source_module_paths(crate_root: &Path) -> Result<(), String> {
    let crate_root = crate_root
        .canonicalize()
        .map_err(|error| format!("could not resolve {}: {error}", crate_root.display()))?;
    let mut pending = vec![crate_root.join("src")];
    let tests = crate_root.join("tests");
    if tests.is_dir() {
        pending.push(tests);
    }
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory)
            .map_err(|error| format!("could not read {}: {error}", directory.display()))?
        {
            let path = entry
                .map_err(|error| format!("could not read source entry: {error}"))?
                .path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            if path.extension().is_none_or(|extension| extension != "rs") {
                continue;
            }
            let source = std::fs::read_to_string(&path)
                .map_err(|error| format!("could not read {}: {error}", path.display()))?;
            for line in source.lines().map(str::trim) {
                let Some(attribute) = line.strip_prefix("#[path") else {
                    continue;
                };
                let Some(relative) = attribute.split('"').nth(1) else {
                    continue;
                };
                let target = directory.join(relative).canonicalize().map_err(|error| {
                    format!(
                        "could not resolve {relative} in {}: {error}",
                        path.display()
                    )
                })?;
                if !target.starts_with(&crate_root) {
                    return Err(format!(
                        "{} imports {relative} outside its crate; declare a shared crate dependency instead",
                        path.display()
                    ));
                }
            }
        }
    }
    Ok(())
}

fn check_engine_manifest_neutral(
    manifest: &DocumentMut,
    relative_path: &Path,
) -> Result<(), String> {
    if let Some(target_section) = manifest
        .get("target")
        .and_then(|item| item.as_table())
        .and_then(|targets| {
            targets
                .iter()
                .next()
                .map(|(key, _)| format!("target.{key}"))
        })
    {
        return Err(format!(
            "engine crates must stay platform-neutral: {} contains [{target_section}]",
            relative_path.display()
        ));
    }
    if let Some((section, dependency)) = manifest_dependencies(manifest)
        .into_iter()
        .find(|(_, dependency)| matches!(dependency.as_str(), "windows" | "windows-sys" | "winapi"))
    {
        return Err(format!(
            "engine crates must not depend on platform API {dependency} in [{section}] ({})",
            relative_path.display()
        ));
    }
    Ok(())
}

fn check_tree_platform_neutral(
    root: &Path,
    tree_root: &Path,
    skip_dir: Option<&Path>,
) -> Result<(), String> {
    let mut pending = vec![tree_root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let entries = std::fs::read_dir(&directory)
            .map_err(|error| format!("could not read {}: {error}", directory.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| format!("could not read engine entry: {error}"))?;
            let path = entry.path();
            if path.is_dir() {
                if skip_dir.is_some_and(|skip| path == skip) {
                    continue;
                }
                pending.push(path);
                continue;
            }
            let is_manifest = path.file_name().is_some_and(|name| name == "Cargo.toml");
            let is_rust_source = path.extension().is_some_and(|extension| extension == "rs");
            if !is_manifest && !is_rust_source {
                continue;
            }
            let source = std::fs::read_to_string(&path)
                .map_err(|error| format!("could not read {}: {error}", path.display()))?;
            let relative = path.strip_prefix(root).unwrap_or(&path);
            if let Some(marker) = engine_platform_marker(&source) {
                return Err(format!(
                    "engine source must stay platform-neutral: {} contains {marker}",
                    relative.display()
                ));
            }
            if is_manifest {
                let manifest: DocumentMut = source
                    .parse()
                    .map_err(|error| format!("could not parse {}: {error}", path.display()))?;
                check_engine_manifest_neutral(&manifest, relative)?;
            }
        }
    }
    Ok(())
}

fn engine_platform_marker(source: &str) -> Option<&'static str> {
    [
        "#[cfg(windows)]",
        "#[cfg(not(windows))]",
        "#[cfg(unix)]",
        "#[cfg(not(unix))]",
        "#[cfg(target_os",
        "#[cfg(target_family",
        "std::os::windows",
        "std::os::unix",
        "windows::",
        "windows_core::",
        "winapi::",
    ]
    .into_iter()
    .find(|marker| source.contains(marker))
}

/// Rejects every shipped dependency outside `allowed` and build dependency outside `build_allowed`.
///
/// Test-only sections are skipped: a `[dev-dependencies]` entry never reaches
/// the packaged artifact.
fn check_manifest_dependencies(
    manifest: &DocumentMut,
    allowed: &[&str],
    build_allowed: &[&str],
    subject: &str,
) -> Result<(), String> {
    for (section, dependency) in manifest_dependencies(manifest) {
        if section.ends_with("dev-dependencies") {
            continue;
        }
        let section_allowed = if section.ends_with("build-dependencies") {
            build_allowed
        } else {
            allowed
        };
        if !section_allowed.contains(&dependency.as_str()) {
            return Err(format!(
                "{subject} may only link {section_allowed:?} in [{section}]; found {dependency}"
            ));
        }
    }
    Ok(())
}

fn read_manifest(root: &Path, manifest: &str) -> Result<DocumentMut, String> {
    std::fs::read_to_string(root.join(manifest))
        .map_err(|error| format!("could not read {manifest}: {error}"))?
        .parse()
        .map_err(|error| format!("could not parse {manifest}: {error}"))
}

fn push_table_dependencies(section: &str, table: &Table, out: &mut Vec<(String, String)>) {
    for (name, item) in table.iter() {
        let real_name = item.get("package").and_then(Item::as_str).unwrap_or(name);
        out.push((section.to_owned(), real_name.to_owned()));
    }
}

fn manifest_dependencies(manifest: &DocumentMut) -> Vec<(String, String)> {
    const DEP_KINDS: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];
    let mut deps = Vec::new();
    let root = manifest.as_table();
    for section in DEP_KINDS {
        if let Some(table) = root.get(section).and_then(|item| item.as_table()) {
            push_table_dependencies(section, table, &mut deps);
        }
    }
    if let Some(targets) = root.get("target").and_then(|item| item.as_table()) {
        for (target, item) in targets.iter() {
            let Some(target_table) = item.as_table() else {
                continue;
            };
            for kind in DEP_KINDS {
                if let Some(table) = target_table.get(kind).and_then(|item| item.as_table()) {
                    push_table_dependencies(&format!("target.{target}.{kind}"), table, &mut deps);
                }
            }
        }
    }
    deps
}

fn dependency_tree(root: &Path, manifest: &str, package: &str) -> Result<Vec<String>, String> {
    let output = Command::new("cargo")
        .args([
            "tree",
            "--locked",
            "--offline",
            "--prefix",
            "none",
            "-e",
            "normal",
            "--manifest-path",
            manifest,
            "-p",
            package,
        ])
        .current_dir(root)
        .output()
        .map_err(|error| format!("could not start cargo tree: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "cargo tree failed for {package}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect())
}

/// Verifies that every name in `names` is present (or absent) in `tree`.
fn require_dependency_state(
    tree: &[String],
    names: &[&str],
    expected_present: bool,
    message: impl Fn(&str) -> String,
) -> Result<(), String> {
    for name in names {
        let present = tree
            .iter()
            .any(|line| line.starts_with(&format!("{name} v")));
        if present != expected_present {
            return Err(message(name));
        }
    }
    Ok(())
}

/// Requires every named dependency in `[dependencies]` to remain `optional = true`.
fn check_optional_dependencies(
    manifest: &DocumentMut,
    required_optional: &[&str],
    subject: &str,
) -> Result<(), String> {
    let dependencies = manifest
        .get("dependencies")
        .and_then(|item| item.as_table())
        .ok_or_else(|| format!("{subject} is missing [dependencies]"))?;
    for name in required_optional {
        let is_optional = dependencies
            .get(name)
            .and_then(|item| item.get("optional"))
            .and_then(Item::as_bool)
            == Some(true);
        if !is_optional {
            return Err(format!(
                "{subject} must keep {name} marked optional = true in [dependencies]"
            ));
        }
    }
    Ok(())
}

type CanonicalLints = BTreeMap<String, BTreeMap<String, String>>;

fn canonical_toml_value(value: &Value) -> String {
    match value {
        Value::String(s) => format!("{:?}", s.value()),
        Value::Integer(i) => i.value().to_string(),
        Value::Float(f) => f.value().to_string(),
        Value::Boolean(b) => b.value().to_string(),
        Value::Array(arr) => {
            let items: Vec<String> = arr.iter().map(canonical_toml_value).collect();
            format!("[{}]", items.join(", "))
        }
        Value::InlineTable(table) => {
            let entries: BTreeMap<&str, String> = table
                .iter()
                .map(|(key, val)| (key, canonical_toml_value(val)))
                .collect();
            let pairs: Vec<String> = entries
                .into_iter()
                .map(|(key, val)| format!("{key} = {val}"))
                .collect();
            format!("{{{}}}", pairs.join(", "))
        }
        other => other.to_string().trim().to_owned(),
    }
}

fn canonical_toml_item(item: &Item) -> Result<String, String> {
    if let Some(value) = item.as_value() {
        return Ok(canonical_toml_value(value));
    }
    if let Some(table) = item.as_table_like() {
        let mut entries = BTreeMap::new();
        for (key, child) in table.iter() {
            entries.insert(key.to_owned(), canonical_toml_item(child)?);
        }
        let pairs: Vec<String> = entries
            .into_iter()
            .map(|(key, val)| format!("{key} = {val}"))
            .collect();
        return Ok(format!("{{{}}}", pairs.join(", ")));
    }
    Err(format!(
        "unsupported TOML entry in [workspace.lints]: {item}"
    ))
}

fn canonical_workspace_lints(
    manifest: &DocumentMut,
    label: &str,
) -> Result<CanonicalLints, String> {
    let lints = manifest
        .get("workspace")
        .and_then(|item| item.as_table_like())
        .and_then(|ws| ws.get("lints"))
        .and_then(|item| item.as_table_like())
        .ok_or_else(|| format!("{label} is missing [workspace.lints]"))?;
    let mut out = BTreeMap::new();
    for (group, group_item) in lints.iter() {
        let table = group_item
            .as_table_like()
            .ok_or_else(|| format!("{label} [workspace.lints.{group}] must be a table"))?;
        let mut entries = BTreeMap::new();
        for (name, value) in table.iter() {
            entries.insert(name.to_owned(), canonical_toml_item(value)?);
        }
        out.insert(group.to_owned(), entries);
    }
    Ok(out)
}

fn check_member_inherits_lints(manifest: &DocumentMut, label: &str) -> Result<(), String> {
    let inherits = manifest
        .get("lints")
        .and_then(|item| item.as_table_like())
        .and_then(|table| table.get("workspace"))
        .and_then(Item::as_bool)
        == Some(true);
    if !inherits {
        return Err(format!(
            "{label} must inherit workspace lints with `[lints] workspace = true`"
        ));
    }
    Ok(())
}

fn check_workspace_resolver(manifest: &DocumentMut, label: &str) -> Result<(), String> {
    let resolver = manifest
        .get("workspace")
        .and_then(|item| item.as_table_like())
        .and_then(|ws| ws.get("resolver"))
        .and_then(Item::as_str);
    if resolver != Some("3") {
        return Err(format!(
            "{label} must set [workspace].resolver = \"3\", found {resolver:?}"
        ));
    }
    Ok(())
}

fn check_member_inherits_workspace_metadata(
    manifest: &DocumentMut,
    label: &str,
) -> Result<(), String> {
    let package = manifest
        .get("package")
        .and_then(Item::as_table_like)
        .ok_or_else(|| format!("{label} is missing [package]"))?;
    for key in ["edition", "rust-version", "license"] {
        let inherits = package
            .get(key)
            .and_then(Item::as_table_like)
            .and_then(|table| table.get("workspace"))
            .and_then(Item::as_bool)
            == Some(true);
        if !inherits {
            return Err(format!(
                "{label} must inherit {key} with `{key}.workspace = true`"
            ));
        }
    }
    Ok(())
}

fn read_toolchain_metadata(
    manifest: &DocumentMut,
    table_kind: &str,
    label: &str,
) -> Result<(String, String, String), String> {
    let table = if table_kind == "workspace.package" {
        manifest
            .get("workspace")
            .and_then(Item::as_table_like)
            .and_then(|ws| ws.get("package"))
            .and_then(Item::as_table_like)
    } else {
        manifest.get("package").and_then(Item::as_table_like)
    }
    .ok_or_else(|| format!("{label} is missing [{table_kind}]"))?;
    let edition = table
        .get("edition")
        .and_then(Item::as_str)
        .ok_or_else(|| format!("{label} [{table_kind}] is missing edition"))?
        .to_owned();
    let rust_version = table
        .get("rust-version")
        .and_then(Item::as_str)
        .ok_or_else(|| format!("{label} [{table_kind}] is missing rust-version"))?
        .to_owned();
    let license = table
        .get("license")
        .and_then(Item::as_str)
        .ok_or_else(|| format!("{label} [{table_kind}] is missing license"))?
        .to_owned();
    Ok((edition, rust_version, license))
}

fn check_toolchain_metadata_sync(
    app: &DocumentMut,
    engine: &DocumentMut,
    frontend: &DocumentMut,
) -> Result<(), String> {
    let expected = read_toolchain_metadata(app, "workspace.package", APP_MANIFEST)?;
    for (manifest, table_kind, label) in [
        (engine, "workspace.package", ENGINE_MANIFEST),
        (frontend, "package", FRONTEND_MANIFEST),
    ] {
        let actual = read_toolchain_metadata(manifest, table_kind, label)?;
        if actual != expected {
            return Err(format!(
                "toolchain metadata ({table_kind}: edition/rust-version/license) in {label} does not match {APP_MANIFEST}; expected {expected:?}, found {actual:?}"
            ));
        }
    }
    Ok(())
}

fn collect_explicit_dep_versions_from_table(
    table: &Table,
    source_label: &str,
    out: &mut BTreeMap<String, Vec<(String, String)>>,
) {
    for (alias, item) in table.iter() {
        if item.get("workspace").and_then(Item::as_bool) == Some(true) || item.get("path").is_some()
        {
            continue;
        }
        let version = item
            .as_str()
            .or_else(|| item.get("version").and_then(Item::as_str));
        let Some(version) = version else {
            continue;
        };
        let real_name = item
            .get("package")
            .and_then(Item::as_str)
            .unwrap_or(alias)
            .to_owned();
        out.entry(real_name)
            .or_default()
            .push((source_label.to_owned(), version.to_owned()));
    }
}

fn collect_manifest_explicit_dep_versions(
    manifest: &DocumentMut,
    label: &str,
    include_workspace_deps: bool,
    out: &mut BTreeMap<String, Vec<(String, String)>>,
) {
    const DEP_KINDS: [&str; 3] = ["dependencies", "dev-dependencies", "build-dependencies"];
    let root = manifest.as_table();
    if include_workspace_deps
        && let Some(table) = root
            .get("workspace")
            .and_then(Item::as_table)
            .and_then(|ws| ws.get("dependencies"))
            .and_then(Item::as_table)
    {
        collect_explicit_dep_versions_from_table(
            table,
            &format!("{label} [workspace.dependencies]"),
            out,
        );
    }
    for section in DEP_KINDS {
        if let Some(table) = root.get(section).and_then(Item::as_table) {
            collect_explicit_dep_versions_from_table(table, &format!("{label} [{section}]"), out);
        }
    }
    if let Some(targets) = root.get("target").and_then(Item::as_table) {
        for (target, item) in targets.iter() {
            let Some(target_table) = item.as_table() else {
                continue;
            };
            for kind in DEP_KINDS {
                if let Some(table) = target_table.get(kind).and_then(Item::as_table) {
                    collect_explicit_dep_versions_from_table(
                        table,
                        &format!("{label} [target.{target}.{kind}]"),
                        out,
                    );
                }
            }
        }
    }
}

fn check_explicit_dep_versions_sync(
    decls: &BTreeMap<String, Vec<(String, String)>>,
) -> Result<(), String> {
    for (crate_name, entries) in decls {
        let Some((_, expected)) = entries.first() else {
            continue;
        };
        for (location, version) in &entries[1..] {
            if version != expected {
                return Err(format!(
                    "dependency version drift for '{crate_name}': {} declares \"{expected}\" while {location} declares \"{version}\"",
                    entries[0].0
                ));
            }
        }
    }
    Ok(())
}

fn parse_lockfile_packages(
    lock_text: &str,
    label: &str,
) -> Result<BTreeMap<String, BTreeSet<String>>, String> {
    let doc: DocumentMut = lock_text
        .parse()
        .map_err(|error| format!("could not parse {label}: {error}"))?;
    let mut map: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let Some(packages) = doc.get("package").and_then(Item::as_array_of_tables) else {
        return Ok(map);
    };
    for pkg in packages.iter() {
        let (Some(name), Some(version)) = (
            pkg.get("name").and_then(Item::as_str),
            pkg.get("version").and_then(Item::as_str),
        ) else {
            continue;
        };
        map.entry(name.to_owned())
            .or_default()
            .insert(version.to_owned());
    }
    Ok(map)
}

struct WorkspaceLock<'a> {
    label: &'a str,
    direct_crates: BTreeSet<String>,
    packages: BTreeMap<String, BTreeSet<String>>,
}

fn check_lockfile_direct_deps_sync(locks: &[WorkspaceLock<'_>]) -> Result<(), String> {
    let mut all_direct = BTreeSet::new();
    for lock in locks {
        all_direct.extend(lock.direct_crates.iter().cloned());
    }
    for crate_name in &all_direct {
        let mut seen: Option<(&str, &BTreeSet<String>)> = None;
        for lock in locks {
            if !lock.direct_crates.contains(crate_name) {
                continue;
            }
            let Some(versions) = lock.packages.get(crate_name) else {
                continue;
            };
            if let Some((first_label, first_versions)) = seen {
                if versions != first_versions {
                    return Err(format!(
                        "lockfile version drift for shared direct dependency '{crate_name}': {first_label} resolves {first_versions:?}, {} resolves {versions:?}",
                        lock.label
                    ));
                }
            } else {
                seen = Some((lock.label, versions));
            }
        }
    }
    Ok(())
}

fn check_workspace_config(root: &Path) -> Result<(), String> {
    let app = read_manifest(root, APP_MANIFEST)?;
    let engine = read_manifest(root, ENGINE_MANIFEST)?;
    let frontend = read_manifest(root, FRONTEND_MANIFEST)?;

    for (manifest, label) in [
        (&app, APP_MANIFEST),
        (&engine, ENGINE_MANIFEST),
        (&frontend, FRONTEND_MANIFEST),
    ] {
        check_workspace_resolver(manifest, label)?;
    }
    check_toolchain_metadata_sync(&app, &engine, &frontend)?;

    let expected = canonical_workspace_lints(&app, APP_MANIFEST)?;
    for (manifest, label) in [(&engine, ENGINE_MANIFEST), (&frontend, FRONTEND_MANIFEST)] {
        let actual = canonical_workspace_lints(manifest, label)?;
        if actual != expected {
            return Err(format!(
                "[workspace.lints] in {label} does not match {APP_MANIFEST}; expected {expected:?}, found {actual:?}"
            ));
        }
    }

    let mut dep_decls: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut app_decls: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut engine_decls: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    let mut frontend_decls: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    collect_manifest_explicit_dep_versions(&app, APP_MANIFEST, true, &mut app_decls);
    collect_manifest_explicit_dep_versions(&engine, ENGINE_MANIFEST, true, &mut engine_decls);
    collect_manifest_explicit_dep_versions(
        &frontend,
        FRONTEND_MANIFEST,
        false,
        &mut frontend_decls,
    );

    for (manifest, manifest_path, is_app) in [
        (&app, APP_MANIFEST, true),
        (&engine, ENGINE_MANIFEST, false),
    ] {
        let workspace_dir = root
            .join(manifest_path)
            .parent()
            .ok_or_else(|| format!("{manifest_path} has no parent directory"))?
            .to_path_buf();
        let members = manifest
            .get("workspace")
            .and_then(|item| item.as_table_like())
            .and_then(|ws| ws.get("members"))
            .and_then(Item::as_array)
            .ok_or_else(|| format!("{manifest_path} is missing [workspace].members"))?;
        let target_decls = if is_app {
            &mut app_decls
        } else {
            &mut engine_decls
        };
        for member in members.iter() {
            let rel = member
                .as_str()
                .ok_or_else(|| format!("{manifest_path} has non-string workspace member"))?;
            let member_manifest_path = workspace_dir.join(rel).join("Cargo.toml");
            let relative = member_manifest_path
                .strip_prefix(root)
                .unwrap_or(&member_manifest_path)
                .display()
                .to_string();
            let member_manifest = read_manifest(root, &relative)?;
            check_member_inherits_lints(&member_manifest, &relative)?;
            check_member_inherits_workspace_metadata(&member_manifest, &relative)?;
            collect_manifest_explicit_dep_versions(
                &member_manifest,
                &relative,
                false,
                target_decls,
            );
        }
    }
    check_member_inherits_lints(&frontend, FRONTEND_MANIFEST)?;

    for ws_decls in [&app_decls, &engine_decls, &frontend_decls] {
        for (name, entries) in ws_decls {
            dep_decls
                .entry(name.clone())
                .or_default()
                .extend(entries.iter().cloned());
        }
    }
    check_explicit_dep_versions_sync(&dep_decls)?;

    let mut locks = Vec::with_capacity(3);
    for (lock_path, ws_decls) in [
        ("Cargo.lock", &app_decls),
        ("engine/Cargo.lock", &engine_decls),
        ("app/ui/src-tauri/Cargo.lock", &frontend_decls),
    ] {
        let text = std::fs::read_to_string(root.join(lock_path))
            .map_err(|error| format!("could not read {lock_path}: {error}"))?;
        locks.push(WorkspaceLock {
            label: lock_path,
            direct_crates: ws_decls.keys().cloned().collect(),
            packages: parse_lockfile_packages(&text, lock_path)?,
        });
    }
    check_lockfile_direct_deps_sync(&locks)
}

const MODEL_SRC_DIR: &str = "engine/crates/model/src";

fn model_layer_forbidden(layer: &str) -> Option<&'static [&'static str]> {
    match layer {
        "defaults" | "entry" | "unigram" => Some(&[
            "analysis",
            "scoring",
            "beam",
            "recall",
            "ranking",
            "refresh",
            "DictionaryReranker",
            "BeamStageTimings",
        ]),
        "timings" => Some(&[
            "analysis",
            "scoring",
            "recall",
            "ranking",
            "refresh",
            "DictionaryReranker",
        ]),
        "analysis" => Some(&[
            "scoring",
            "beam",
            "recall",
            "ranking",
            "refresh",
            "DictionaryReranker",
        ]),
        "scoring" => Some(&["beam", "recall", "ranking", "refresh", "DictionaryReranker"]),
        "beam" => Some(&["recall", "ranking", "refresh", "DictionaryReranker"]),
        "recall" => Some(&["beam", "ranking", "refresh", "DictionaryReranker"]),
        "ranking" => Some(&["beam", "recall", "refresh"]),
        _ => None,
    }
}

fn strip_cfg_test_tail(source: &str) -> &str {
    // Strip trailing `#[cfg(test)] mod tests` blocks while leaving non-test code intact.
    for marker in ["#[cfg(test)]\nmod tests", "#[cfg(test)]\r\nmod tests"] {
        if let Some(pos) = source.find(marker) {
            return &source[..pos];
        }
    }
    source
}

fn extract_root_path_idents(after: &str) -> Vec<&str> {
    let trimmed = after.trim_start();
    if let Some(rest) = trimmed.strip_prefix('{') {
        let mut idents = Vec::new();
        let mut depth = 1usize;
        let mut item_start = 0usize;
        for (offset, ch) in rest.char_indices() {
            match ch {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        let segment = rest[item_start..offset].trim_start();
                        let len = segment
                            .bytes()
                            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                            .count();
                        if len > 0 {
                            idents.push(&segment[..len]);
                        }
                        break;
                    }
                }
                ',' if depth == 1 => {
                    let segment = rest[item_start..offset].trim_start();
                    let len = segment
                        .bytes()
                        .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
                        .count();
                    if len > 0 {
                        idents.push(&segment[..len]);
                    }
                    item_start = offset + 1;
                }
                _ => {}
            }
        }
        idents
    } else {
        let ident_len = trimmed
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric() || *b == b'_')
            .count();
        if ident_len > 0 {
            vec![&trimmed[..ident_len]]
        } else {
            Vec::new()
        }
    }
}

fn check_layer_prefix(
    clean: &str,
    prefix: &str,
    layer: &str,
    forbidden: &[&str],
    label: &str,
) -> Result<(), String> {
    let mut offset = 0usize;
    while let Some(rel) = clean[offset..].find(prefix) {
        let pos = offset + rel;
        let prev_is_ident = pos > 0
            && (clean.as_bytes()[pos - 1].is_ascii_alphanumeric()
                || clean.as_bytes()[pos - 1] == b'_');
        let prev_is_path = pos >= 2 && &clean.as_bytes()[pos - 2..pos] == b"::";
        let after = &clean[pos + prefix.len()..];
        if !prev_is_ident && !prev_is_path {
            for ident in extract_root_path_idents(after) {
                if ident != "tests" && ident != "measure_stage" && forbidden.contains(&ident) {
                    return Err(format!(
                        "yivacy-model layer violation in {label}: layer '{layer}' must not reference {prefix}{ident}"
                    ));
                }
            }
        }
        offset = pos + prefix.len();
    }
    Ok(())
}

fn check_model_file_layer_at_depth(
    layer: &str,
    depth: usize,
    source: &str,
    label: &str,
) -> Result<(), String> {
    let Some(forbidden) = model_layer_forbidden(layer) else {
        return Ok(());
    };
    let clean = crate::ffi_contracts::strip_comments(strip_cfg_test_tail(source));
    check_layer_prefix(&clean, "crate::", layer, forbidden, label)?;
    let super_prefix = "super::".repeat(depth + 1);
    check_layer_prefix(&clean, &super_prefix, layer, forbidden, label)
}

#[cfg_attr(not(test), allow(dead_code))]
fn check_model_file_layer(layer: &str, source: &str, label: &str) -> Result<(), String> {
    check_model_file_layer_at_depth(layer, 0, source, label)
}

fn check_model_internal_layers(root: &Path) -> Result<(), String> {
    let model_src = root.join(MODEL_SRC_DIR);
    let mut pending = vec![model_src.clone()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir)
            .map_err(|error| format!("could not read {}: {error}", dir.display()))?
        {
            let path = entry
                .map_err(|error| format!("could not read model entry: {error}"))?
                .path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            if path.extension().is_none_or(|ext| ext != "rs")
                || path.file_name().is_some_and(|name| name == "tests.rs")
            {
                continue;
            }
            let relative = path.strip_prefix(&model_src).unwrap_or(&path);
            let Some(first) = relative.components().next() else {
                continue;
            };
            let first = first.as_os_str().to_string_lossy();
            let layer = first.strip_suffix(".rs").unwrap_or(&first);
            let is_mod_rs = path.file_name().is_some_and(|name| name == "mod.rs");
            let depth = relative
                .components()
                .count()
                .saturating_sub(1 + usize::from(is_mod_rs));
            let source = std::fs::read_to_string(&path)
                .map_err(|error| format!("could not read {}: {error}", path.display()))?;
            let label = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .display()
                .to_string();
            check_model_file_layer_at_depth(layer, depth, &source, &label)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(boundaries);
}
