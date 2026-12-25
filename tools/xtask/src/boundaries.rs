use super::{APP_MANIFEST, ENGINE_MANIFEST, ENGINE_TARGET_DIR, FRONTEND_MANIFEST};
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use toml_edit::{Document, Item, Table, Value};

/// Portable engine facade crate manifest.
const ENGINE_FACADE_MANIFEST: &str = "engine/crates/engine/Cargo.toml";
/// Windows engine server manifest: engine, IPC, and shared host services.
const SERVER_MANIFEST: &str = "app/windows/server/Cargo.toml";
/// Shared host service dependency surface.
const HOST_MANIFEST: &str = "app/shared/host/Cargo.toml";
const HOST_ALLOWED: &[&str] = &[
    "chrono",
    "garde",
    "memmap2",
    "serde",
    "serde_json",
    "serde_path_to_error",
    "sha2", // Package file digests and stable database ownership keys.
    "tempfile",
    "yivacy-ipc",
    "yivacy-dict",
    "yivacy-rules",
    "windows",
];

/// Host component source roots whose modules stay inside their owning crates.
const HOST_COMPONENTS: &[&str] = &[
    "app/windows/server",
    "app/windows/tsf",
    "app/ui/src-tauri",
    "app/shared/host",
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
    "garde",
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
const SERVER_FORBIDDEN: &[&str] = &["serde_yaml", "yivacy-ffi", "yivacy-tsf", "yivacy-harness"];

/// Crates the engine server links directly for runtime orchestration, persistence, transport, and host services.
const SERVER_ALLOWED: &[&str] = &[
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

/// Rules crate manifest and its allowed dependencies.
const RULES_MANIFEST: &str = "engine/crates/rules/Cargo.toml";
const RULES_ALLOWED: &[&str] = &["serde"];

/// Core types crate manifest and its allowed dependencies.
const TYPES_MANIFEST: &str = "engine/crates/types/Cargo.toml";
const TYPES_ALLOWED: &[&str] = &["serde", "yivacy-rules"];

/// Pinyin crate manifest and its allowed dependencies.
const PINYIN_MANIFEST: &str = "engine/crates/pinyin/Cargo.toml";
const PINYIN_ALLOWED: &[&str] = &["pinyin", "yivacy-rules", "yivacy-types"];

/// Dictionary crate manifest, allowed dependencies, and compiler-only optional dependencies.
const DICT_MANIFEST: &str = "engine/crates/dict/Cargo.toml";
const DICT_ALLOWED: &[&str] = &[
    "ferrous-opencc",
    "pinyin",
    "rustc-hash",
    "serde",
    "serde_yaml",
    "sha2",
    "yivacy-pinyin",
    "yivacy-rules",
    "yivacy-types",
];
const DICT_COMPILER_ONLY: &[&str] = &["ferrous-opencc", "pinyin", "serde_yaml", "sha2"];

/// User-learning crate manifest and its allowed dependencies.
const USER_MANIFEST: &str = "engine/crates/user/Cargo.toml";
const USER_ALLOWED: &[&str] = &[
    "rusqlite",
    "serde",
    "serde_json",
    "yivacy-pinyin",
    "yivacy-rules",
    "yivacy-types",
];

/// Decoder/ranking model crate manifest and its allowed dependencies.
const MODEL_MANIFEST: &str = "engine/crates/model/Cargo.toml";
const MODEL_ALLOWED: &[&str] = &[
    "rustc-hash",
    "yivacy-dict",
    "yivacy-lm",
    "yivacy-pinyin",
    "yivacy-rules",
    "yivacy-types",
];

/// Portable crates the engine orchestration facade links directly.
const CORE_ALLOWED: &[&str] = &[
    "yivacy-dict",
    "yivacy-extensions",
    "yivacy-lm",
    "yivacy-model",
    "yivacy-pinyin",
    "yivacy-rules",
    "yivacy-types",
];

/// Extension subsystem manifest and its allowed dependencies.
const EXTENSIONS_MANIFEST: &str = "engine/crates/extensions/Cargo.toml";
const EXTENSIONS_ALLOWED: &[&str] = &[
    "ferrous-opencc",
    "serde",
    "serde_json",
    "yivacy-pinyin",
    "yivacy-rules",
    "yivacy-types",
];

/// Language-model crate manifest and its allowed dependencies.
///
/// `yivacy-lm` reads models that are trained outside this repository. It must
/// stay below the decoder: no dictionary, pinyin, user or model crate.
const LM_MANIFEST: &str = "engine/crates/lm/Cargo.toml";
const LM_ALLOWED: &[&str] = &[
    "ort",
    "pinyin",
    "rustc-hash",
    "serde",
    "serde_json",
    "yivacy-rules",
    "yivacy-types",
];

/// Portable C FFI crate manifest and its allowed dependencies.
const FFI_MANIFEST: &str = "engine/ffi/Cargo.toml";
const FFI_ALLOWED: &[&str] = &[
    "serde",
    "serde_json",
    "yivacy-engine",
    "yivacy-dict",
    "yivacy-user",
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

    let host_manifest = read_manifest(root, HOST_MANIFEST)?;
    check_manifest_dependencies(&host_manifest, HOST_ALLOWED, &[], "shared host services")?;
    for component in HOST_COMPONENTS {
        check_source_module_paths(&root.join(component))?;
    }

    // The engine facade is the library, so it carries no platform-specific part.
    let library_manifest = read_manifest(root, ENGINE_FACADE_MANIFEST)?;
    check_manifest_dependencies(&library_manifest, CORE_ALLOWED, &[], "the engine facade")?;
    let rules_manifest = read_manifest(root, RULES_MANIFEST)?;
    check_manifest_dependencies(
        &rules_manifest,
        RULES_ALLOWED,
        &[],
        "the engine rules crate",
    )?;
    let types_manifest = read_manifest(root, TYPES_MANIFEST)?;
    check_manifest_dependencies(
        &types_manifest,
        TYPES_ALLOWED,
        &[],
        "the engine types crate",
    )?;
    let pinyin_manifest = read_manifest(root, PINYIN_MANIFEST)?;
    check_manifest_dependencies(
        &pinyin_manifest,
        PINYIN_ALLOWED,
        &[],
        "the engine pinyin crate",
    )?;
    let dict_manifest = read_manifest(root, DICT_MANIFEST)?;
    check_manifest_dependencies(
        &dict_manifest,
        DICT_ALLOWED,
        &[],
        "the engine dictionary crate",
    )?;
    check_optional_dependencies(
        &dict_manifest,
        DICT_COMPILER_ONLY,
        "the engine dictionary crate",
    )?;
    let user_manifest = read_manifest(root, USER_MANIFEST)?;
    check_manifest_dependencies(&user_manifest, USER_ALLOWED, &[], "the engine user crate")?;
    let model_manifest = read_manifest(root, MODEL_MANIFEST)?;
    check_manifest_dependencies(
        &model_manifest,
        MODEL_ALLOWED,
        &[],
        "the engine model crate",
    )?;
    let lm_manifest = read_manifest(root, LM_MANIFEST)?;
    check_manifest_dependencies(
        &lm_manifest,
        LM_ALLOWED,
        &[],
        "the engine language models crate",
    )?;
    let extensions_manifest = read_manifest(root, EXTENSIONS_MANIFEST)?;
    check_manifest_dependencies(
        &extensions_manifest,
        EXTENSIONS_ALLOWED,
        &[],
        "the engine extensions crate",
    )?;
    for component in ENGINE_COMPONENTS {
        check_source_module_paths(&root.join(component))?;
    }
    check_tree_platform_neutral(
        root,
        &root.join("engine"),
        Some(&root.join(ENGINE_TARGET_DIR)),
    )?;

    // The C FFI crate bridges the portable engine and must stay platform-neutral too.
    let ffi_manifest = read_manifest(root, FFI_MANIFEST)?;
    check_manifest_dependencies(&ffi_manifest, FFI_ALLOWED, &[], "the engine C FFI crate")?;

    // The UI compiles dictionaries via host and verifies Windows registration.
    // Its manifest also carries non-yivacy dependencies, so only the `yivacy-`
    // entries can be checked against the allowlist here.
    let frontend = read_manifest(root, FRONTEND_MANIFEST)?;
    const FRONTEND_ALLOWED: &[&str] = &[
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

fn check_engine_manifest_neutral(manifest: &Document, relative_path: &Path) -> Result<(), String> {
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
                let manifest: Document = source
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
    manifest: &Document,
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

fn read_manifest(root: &Path, manifest: &str) -> Result<Document, String> {
    std::fs::read_to_string(root.join(manifest))
        .map_err(|error| format!("could not read {manifest}: {error}"))?
        .parse()
        .map_err(|error| format!("could not parse {manifest}: {error}"))
}

fn push_table_dependencies(section: &str, table: &Table, out: &mut Vec<(String, String)>) {
    for (name, _) in table.iter() {
        out.push((section.to_owned(), name.to_owned()));
    }
}

fn manifest_dependencies(manifest: &Document) -> Vec<(String, String)> {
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
    manifest: &Document,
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

fn canonical_workspace_lints(manifest: &Document, label: &str) -> Result<CanonicalLints, String> {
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

fn check_member_inherits_lints(manifest: &Document, label: &str) -> Result<(), String> {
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

fn check_workspace_resolver(manifest: &Document, label: &str) -> Result<(), String> {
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

fn check_workspace_resolvers(manifests: &[(&Document, &str)]) -> Result<(), String> {
    for (manifest, label) in manifests {
        check_workspace_resolver(manifest, label)?;
    }
    Ok(())
}

fn check_workspace_config(root: &Path) -> Result<(), String> {
    let app = read_manifest(root, APP_MANIFEST)?;
    let engine = read_manifest(root, ENGINE_MANIFEST)?;
    let frontend = read_manifest(root, FRONTEND_MANIFEST)?;

    check_workspace_resolvers(&[
        (&app, APP_MANIFEST),
        (&engine, ENGINE_MANIFEST),
        (&frontend, FRONTEND_MANIFEST),
    ])?;

    let expected = canonical_workspace_lints(&app, APP_MANIFEST)?;
    for (manifest, label) in [(&engine, ENGINE_MANIFEST), (&frontend, FRONTEND_MANIFEST)] {
        let actual = canonical_workspace_lints(manifest, label)?;
        if actual != expected {
            return Err(format!(
                "[workspace.lints] in {label} does not match {APP_MANIFEST}; expected {expected:?}, found {actual:?}"
            ));
        }
    }

    for (manifest, manifest_path) in [(&app, APP_MANIFEST), (&engine, ENGINE_MANIFEST)] {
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
        for member in members.iter() {
            let rel = member
                .as_str()
                .ok_or_else(|| format!("{manifest_path} has non-string workspace member"))?;
            let member_manifest_path = workspace_dir.join(rel).join("Cargo.toml");
            let label = member_manifest_path
                .strip_prefix(root)
                .unwrap_or(&member_manifest_path)
                .display()
                .to_string();
            let member_manifest: Document = std::fs::read_to_string(&member_manifest_path)
                .map_err(|error| format!("could not read {label}: {error}"))?
                .parse()
                .map_err(|error| format!("could not parse {label}: {error}"))?;
            check_member_inherits_lints(&member_manifest, &label)?;
        }
    }
    check_member_inherits_lints(&frontend, FRONTEND_MANIFEST)
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(boundaries);
}
