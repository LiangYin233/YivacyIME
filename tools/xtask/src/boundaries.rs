use super::{APP_MANIFEST, ENGINE_MANIFEST, ENGINE_TARGET_DIR, FRONTEND_MANIFEST};
use std::path::Path;
use std::process::Command;

/// Windows engine server manifest: engine, IPC, shared host services, and JSON.
const SERVER_MANIFEST: &str = "packages/server/Cargo.toml";
/// Shared host service dependency surface.
const HOST_MANIFEST: &str = "packages/shared/host/Cargo.toml";
const HOST_ALLOWED: &[&str] = &[
    "garde",
    "serde",
    "serde_json",
    "serde_path_to_error",
    "yivacy-ipc",
    "yivacy-rules",
    "windows",
];

/// Host component source roots whose modules stay inside their owning crates.
const HOST_COMPONENTS: &[&str] = &[
    "packages/server",
    "packages/tsf",
    "packages/ui/src-tauri",
    "packages/shared/host",
    "tools/yivacy-cli",
    "tools/yivacy-harness",
];
/// Engine crates that must never enter the TSF bridge binary.
///
/// The bridge is loaded by ctfmon and by every TSF host process, so linking an
/// engine crate — the facade or any crate it composes — would force a host
/// restart for every backend change.
const BRIDGE_FORBIDDEN: &[&str] = &[
    "yivacy-runtime",
    "yivacy-types",
    "yivacy-dict",
    "yivacy-model",
    "yivacy-pack",
    "yivacy-pinyin",
    "yivacy-user",
    "yivacy-engine",
    "yivacy-server",
    "yivacy-harness",
];

/// Bridge crates that must never enter the engine server.
const SERVER_FORBIDDEN: &[&str] = &["yivacy-tsf", "yivacy-harness"];

/// Crates the engine server links directly for runtime, transport, and storage.
const SERVER_ALLOWED: &[&str] = &[
    "serde",
    "serde_json",
    "yivacy-engine",
    "yivacy-ipc",
    "yivacy-host",
    "yivacy-winpipe",
];

/// Portable crates the engine facade exposes to its hosts.
const CORE_ALLOWED: &[&str] = &[
    "yivacy-dict",
    "yivacy-model",
    "yivacy-pack",
    "yivacy-runtime",
    "yivacy-types",
    "yivacy-user",
];

/// Verifies the dependency seams before anything is built.
pub(super) fn check_boundaries_inner(root: &Path) -> Result<(), String> {
    let bridge = dependency_tree(root, APP_MANIFEST, "yivacy-tsf")?;
    for forbidden in BRIDGE_FORBIDDEN {
        if bridge
            .iter()
            .any(|line| line.starts_with(&format!("{forbidden} v")))
        {
            return Err(format!(
                "the TSF bridge must not depend on {forbidden}; publish the value through yivacy-ipc instead"
            ));
        }
    }
    if !bridge.iter().any(|line| line.starts_with("yivacy-ipc v")) {
        return Err("the TSF bridge must depend on yivacy-ipc".to_owned());
    }

    let server = dependency_tree(root, ENGINE_MANIFEST, "yivacy-server")?;
    for forbidden in SERVER_FORBIDDEN {
        if server
            .iter()
            .any(|line| line.starts_with(&format!("{forbidden} v")))
        {
            return Err(format!("the engine server must not depend on {forbidden}"));
        }
    }
    for dependency in SERVER_ALLOWED {
        if !server
            .iter()
            .any(|line| line.starts_with(&format!("{dependency} v")))
        {
            return Err(format!(
                "the engine server must link {dependency} through its public boundary"
            ));
        }
    }

    // The server is a process, not a library: nothing may link it.
    let server_manifest = read_manifest(root, SERVER_MANIFEST)?;
    if manifest_sections(&server_manifest).any(|section| section == "lib") {
        return Err(format!(
            "the engine server must stay a binary; remove the [lib] target from {SERVER_MANIFEST}"
        ));
    }
    check_manifest_dependencies(&server_manifest, SERVER_ALLOWED, "the engine server")?;

    let host_manifest = read_manifest(root, HOST_MANIFEST)?;
    check_manifest_dependencies(&host_manifest, HOST_ALLOWED, "shared host services")?;
    for component in HOST_COMPONENTS {
        check_source_module_paths(&root.join(component))?;
    }

    // The engine facade is the library, so it carries no platform-specific part.
    let library_manifest = read_manifest(root, ENGINE_MANIFEST)?;
    if let Some(section) =
        manifest_sections(&library_manifest).find(|section| section.starts_with("target."))
    {
        return Err(format!(
            "the engine facade must stay platform-neutral; remove [{section}] from {ENGINE_MANIFEST}"
        ));
    }
    check_manifest_dependencies(&library_manifest, CORE_ALLOWED, "the engine facade")?;
    check_engine_platform_neutral(root)?;

    // The window uses the wire contract and shared host services. Pack parsing
    // is needed for dictionary import; engine execution stays in the server.
    // Its manifest also carries non-yivacy dependencies, so only the `yivacy-`
    // entries can be checked against the allowlist here.
    let frontend = std::fs::read_to_string(root.join(FRONTEND_MANIFEST))
        .map_err(|error| format!("could not read the candidate window manifest: {error}"))?;
    const FRONTEND_ALLOWED: &[&str] =
        &["yivacy-host", "yivacy-ipc", "yivacy-pack", "yivacy-winpipe"];
    for line in frontend.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        if let Some((name, _)) = line.split_once('=') {
            let name = name.trim();
            if name.starts_with("yivacy-") && !FRONTEND_ALLOWED.contains(&name) {
                return Err(format!(
                    "the candidate window may only depend on {FRONTEND_ALLOWED:?}, found {name}"
                ));
            }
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

fn check_engine_platform_neutral(root: &Path) -> Result<(), String> {
    let engine_root = root.join("packages/engine");
    let engine_target = root.join(ENGINE_TARGET_DIR);
    let mut pending = vec![engine_root.clone()];
    while let Some(directory) = pending.pop() {
        let entries = std::fs::read_dir(&directory)
            .map_err(|error| format!("could not read {}: {error}", directory.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| format!("could not read engine entry: {error}"))?;
            let path = entry.path();
            if path.is_dir() {
                if path == engine_target {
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
            if let Some(marker) = engine_platform_marker(&source) {
                return Err(format!(
                    "engine source must stay platform-neutral: {} contains {marker}",
                    path.strip_prefix(root).unwrap_or(&path).display()
                ));
            }
            if is_manifest {
                if let Some(section) =
                    manifest_sections(&source).find(|section| section.starts_with("target."))
                {
                    return Err(format!(
                        "engine crates must stay platform-neutral: {} contains [{section}]",
                        path.strip_prefix(root).unwrap_or(&path).display()
                    ));
                }
                if let Some((section, dependency)) = manifest_dependencies(&source)
                    .into_iter()
                    .find(|(_, dependency)| {
                        matches!(dependency.as_str(), "windows" | "windows-sys" | "winapi")
                    })
                {
                    return Err(format!(
                        "engine crates must not depend on platform API {dependency} in [{section}] ({})",
                        path.strip_prefix(root).unwrap_or(&path).display()
                    ));
                }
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

/// Rejects every shipped dependency outside `allowed`.
///
/// Test-only sections are skipped: a `[dev-dependencies]` entry never reaches
/// the packaged artifact.
fn check_manifest_dependencies(
    manifest: &str,
    allowed: &[&str],
    subject: &str,
) -> Result<(), String> {
    for (section, dependency) in manifest_dependencies(manifest) {
        if section.ends_with("dev-dependencies") {
            continue;
        }
        if !allowed.contains(&dependency.as_str()) {
            return Err(format!(
                "{subject} may only link {allowed:?}; {dependency} is declared in [{section}]"
            ));
        }
    }
    Ok(())
}

fn read_manifest(root: &Path, manifest: &str) -> Result<String, String> {
    std::fs::read_to_string(root.join(manifest))
        .map_err(|error| format!("could not read {manifest}: {error}"))
}

/// Section headers a manifest declares, in file order.
fn manifest_sections(manifest: &str) -> impl Iterator<Item = String> + '_ {
    manifest.lines().filter_map(|line| {
        line.trim()
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
            .map(|section| section.trim().to_owned())
    })
}

/// Every dependency a manifest declares, as `(section, crate)`.
///
/// A key may carry an inline table (`yivacy-ipc.workspace = true`), so only the
/// text before the first dot is the crate name.
fn manifest_dependencies(manifest: &str) -> Vec<(String, String)> {
    let mut section = String::new();
    let mut dependencies = Vec::new();
    for line in manifest.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(header) = line
            .strip_prefix('[')
            .and_then(|line| line.strip_suffix(']'))
        {
            section = header.trim().to_owned();
            continue;
        }
        if !section.ends_with("dependencies") || section == "workspace.dependencies" {
            continue;
        }
        if let Some((key, _)) = line.split_once('=') {
            let crate_name = key.trim().split('.').next().unwrap_or_default().trim();
            if !crate_name.is_empty() {
                dependencies.push((section.clone(), crate_name.to_owned()));
            }
        }
    }
    dependencies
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

#[cfg(test)]
mod tests {
    include!("tests.rs");
    tests!(boundaries);
}
