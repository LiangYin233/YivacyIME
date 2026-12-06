use super::{APP_MANIFEST, ENGINE_MANIFEST, ENGINE_TARGET_DIR, FRONTEND_MANIFEST};
use std::path::Path;
use std::process::Command;
use toml_edit::{Document, Table};

/// Windows engine server manifest: engine, IPC, and shared host services.
const SERVER_MANIFEST: &str = "packages/server/Cargo.toml";
/// Shared host service dependency surface.
const HOST_MANIFEST: &str = "packages/shared/host/Cargo.toml";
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
    "yivacy-rime-import",
    "yivacy-rules",
    "windows",
];

/// Host component source roots whose modules stay inside their owning crates.
const HOST_COMPONENTS: &[&str] = &[
    "packages/server",
    "packages/tsf",
    "packages/ui/src-tauri",
    "packages/shared/host",
    "packages/shared/winres",
    "tools/yivacy-cli",
    "tools/yivacy-harness",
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
const EXTENSIONS_MANIFEST: &str = "packages/engine/src/yivacy-extensions/Cargo.toml";
const EXTENSIONS_ALLOWED: &[&str] = &[
    "opencc-fmmseg",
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
const LM_MANIFEST: &str = "packages/engine/src/yivacy-lm/Cargo.toml";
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
const FFI_MANIFEST: &str = "packages/ffi/Cargo.toml";
const FFI_ALLOWED: &[&str] = &[
    "serde",
    "serde_json",
    "yivacy-dict",
    "yivacy-engine",
    "yivacy-rime-import",
    "yivacy-user",
];

/// Verifies the dependency seams before anything is built.
pub(super) fn check_boundaries_inner(root: &Path) -> Result<(), String> {
    let bridge = dependency_tree(root, APP_MANIFEST, "yivacy-tsf")?;
    require_absent(&bridge, BRIDGE_FORBIDDEN, |forbidden| {
        format!(
            "the TSF bridge must not depend on {forbidden}; publish the value through yivacy-ipc instead"
        )
    })?;
    require_present(&bridge, &["yivacy-ipc"], |_| {
        "the TSF bridge must depend on yivacy-ipc".to_owned()
    })?;

    let server = dependency_tree(root, ENGINE_MANIFEST, "yivacy-server")?;
    require_absent(&server, SERVER_FORBIDDEN, |forbidden| {
        format!("the engine server must not depend on {forbidden}")
    })?;
    require_present(&server, SERVER_ALLOWED, |dependency| {
        format!("the engine server must link {dependency} through its public boundary")
    })?;

    // The server is a process, not a library: nothing may link it.
    let server_manifest = read_manifest(root, SERVER_MANIFEST)?;
    if manifest_sections(&server_manifest).any(|section| section == "lib") {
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
    let engine_root_manifest = root.join(ENGINE_MANIFEST);
    let library_manifest_source = std::fs::read_to_string(&engine_root_manifest)
        .map_err(|error| format!("could not read {ENGINE_MANIFEST}: {error}"))?;
    if let Some(marker) = engine_platform_marker(&library_manifest_source) {
        return Err(format!(
            "engine source must stay platform-neutral: {ENGINE_MANIFEST} contains {marker}"
        ));
    }
    let library_manifest: Document = library_manifest_source
        .parse()
        .map_err(|error| format!("could not parse {ENGINE_MANIFEST}: {error}"))?;
    check_engine_manifest_neutral(&library_manifest, Path::new(ENGINE_MANIFEST))?;
    check_manifest_dependencies(&library_manifest, CORE_ALLOWED, &[], "the engine facade")?;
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
    check_tree_platform_neutral(
        root,
        &root.join("packages/engine"),
        Some(&root.join(ENGINE_TARGET_DIR)),
        Some(&engine_root_manifest),
    )?;

    // The C FFI crate bridges the portable engine and must stay platform-neutral too.
    let ffi_manifest = read_manifest(root, FFI_MANIFEST)?;
    check_manifest_dependencies(&ffi_manifest, FFI_ALLOWED, &[], "the engine C FFI crate")?;
    check_tree_platform_neutral(root, &root.join("packages/ffi"), None, None)?;
    check_source_module_paths(&root.join("packages/ffi"))?;

    // The window uses the wire contract and shared host services. Dictionary
    // compilation runs in the CLI, so only test builds link the parser.
    // Its manifest also carries non-yivacy dependencies, so only the `yivacy-`
    // entries can be checked against the allowlist here.
    let frontend = read_manifest(root, FRONTEND_MANIFEST)?;
    const FRONTEND_ALLOWED: &[&str] = &["yivacy-host", "yivacy-ipc", "yivacy-winpipe"];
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
    skip_manifest: Option<&Path>,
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
            if skip_manifest.is_some_and(|skip| path == skip) {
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

fn manifest_sections(manifest: &Document) -> impl Iterator<Item = &str> {
    manifest
        .as_table()
        .iter()
        .filter(|(_, item)| item.is_table())
        .map(|(name, _)| name)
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

/// Rejects a dependency tree that contains any of `names`.
fn require_absent(
    tree: &[String],
    names: &[&str],
    message: impl Fn(&str) -> String,
) -> Result<(), String> {
    for name in names {
        if tree
            .iter()
            .any(|line| line.starts_with(&format!("{name} v")))
        {
            return Err(message(name));
        }
    }
    Ok(())
}

/// Rejects a dependency tree that lacks any of `names`.
fn require_present(
    tree: &[String],
    names: &[&str],
    message: impl Fn(&str) -> String,
) -> Result<(), String> {
    for name in names {
        if !tree
            .iter()
            .any(|line| line.starts_with(&format!("{name} v")))
        {
            return Err(message(name));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(boundaries);
}
