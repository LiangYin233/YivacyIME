use super::{ENGINE_MANIFEST, FRONTEND_MANIFEST};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use toml_edit::{DocumentMut, Item, value};

const APP_SERVER_MANIFEST: &str = "app/windows/server/Cargo.toml";
const BUILD_VERSION_ENV: &str = "YIVACY_BUILD_VERSION";

struct Workspace {
    root: PathBuf,
    manifest: PathBuf,
    document: DocumentMut,
    members: Vec<Member>,
}

struct Member {
    manifest: PathBuf,
    name: String,
}

pub(super) fn run(root: &Path, args: &[String]) -> Result<i32, String> {
    let version = match args {
        [] => read(root)?,
        [command] if command == "show" => read(root)?,
        [command] if command == "check" => check(root)?,
        [command, target] if command == "set" => set(root, target)?,
        _ => return Err("usage: cargo xtask version [show|check|set <x.x.x>]".to_owned()),
    };
    println!("VERSION {}", effective_version(&version));
    Ok(0)
}

/// Returns the build-time version override (`YIVACY_BUILD_VERSION`) when set,
/// otherwise the unified workspace semantic version.
pub(super) fn effective_version(package_version: &str) -> String {
    std::env::var(BUILD_VERSION_ENV)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| package_version.to_owned())
}

pub(super) fn read(root: &Path) -> Result<String, String> {
    let app = read_toml(&root.join(super::APP_MANIFEST))?;
    let engine = read_toml(&root.join(ENGINE_MANIFEST))?;
    let app_version = parse_version(app["workspace"]["package"]["version"].as_str(), "APP")?;
    let engine_version =
        parse_version(engine["workspace"]["package"]["version"].as_str(), "ENGINE")?;
    if app_version != engine_version {
        return Err(format!(
            "ENGINE ({engine_version}) and APP ({app_version}) must share one unified version"
        ));
    }
    Ok(app_version)
}

fn parse_version(input: Option<&str>, label: &str) -> Result<String, String> {
    let input = input.ok_or_else(|| format!("{label} needs an explicit x.x.x version"))?;
    let mut parts = input.split('.');
    let strict = (0..3).all(|_| {
        parts.next().is_some_and(|part| {
            !part.is_empty()
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && (part == "0" || !part.starts_with('0'))
        })
    }) && parts.next().is_none();
    if !strict {
        return Err(format!("{label} version must use x.x.x: {input}"));
    }
    Ok(input.to_owned())
}

fn load_workspace(
    root: &Path,
    relative_manifest: &str,
    label: &'static str,
) -> Result<Workspace, String> {
    let manifest = canonicalize(&root.join(relative_manifest))?;
    let workspace_root = manifest
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", manifest.display()))?
        .to_path_buf();
    let document = read_toml(&manifest)?;
    let member_paths = document["workspace"]["members"]
        .as_array()
        .ok_or_else(|| format!("[workspace].members missing in {}", manifest.display()))?;

    let mut paths = member_paths
        .iter()
        .map(|item| {
            item.as_str()
                .map(|path| workspace_root.join(path).join("Cargo.toml"))
                .ok_or_else(|| format!("workspace member must be a path in {}", manifest.display()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if document.as_table().contains_key("package") {
        paths.push(manifest.clone());
    }

    let mut members = Vec::with_capacity(paths.len());
    for path in paths {
        let member_manifest = canonicalize(&path)?;
        let member = read_toml(&member_manifest)?;
        validate_member_owner(&member_manifest, &member, &workspace_root, label)?;
        let name = member["package"]["name"]
            .as_str()
            .ok_or_else(|| format!("package name missing in {}", member_manifest.display()))?
            .to_owned();
        if member["package"]["version"]
            .get("workspace")
            .and_then(Item::as_bool)
            != Some(true)
        {
            return Err(format!(
                "{name} must inherit {label} via version.workspace = true"
            ));
        }
        members.push(Member {
            manifest: member_manifest,
            name,
        });
    }
    Ok(Workspace {
        root: workspace_root,
        manifest,
        document,
        members,
    })
}

fn validate_member_owner(
    manifest: &Path,
    document: &DocumentMut,
    workspace_root: &Path,
    label: &str,
) -> Result<(), String> {
    let package_dir = manifest
        .parent()
        .ok_or_else(|| format!("{} has no parent directory", manifest.display()))?;
    if let Some(declared) = document["package"]
        .get("workspace")
        .and_then(|item| item.as_str())
    {
        let declared_root = canonicalize(&package_dir.join(declared))?;
        if declared_root != workspace_root {
            return Err(format!(
                "{} belongs to {label}, but {} points to {}",
                document["package"]["name"].as_str().unwrap_or("package"),
                manifest.display(),
                declared_root.display()
            ));
        }
    } else if !package_dir.starts_with(workspace_root) {
        return Err(format!(
            "{} is outside the {label} workspace and must declare package.workspace",
            manifest.display()
        ));
    }
    Ok(())
}

pub(super) fn check(root: &Path) -> Result<String, String> {
    let version = read(root)?;
    let app = load_workspace(root, super::APP_MANIFEST, "APP")?;
    let engine = load_workspace(root, ENGINE_MANIFEST, "ENGINE")?;
    let server = canonicalize(&root.join(APP_SERVER_MANIFEST))?;
    if !app.members.iter().any(|member| member.manifest == server) {
        return Err(format!(
            "{APP_SERVER_MANIFEST} must belong to the APP workspace"
        ));
    }

    let version_str = version.to_string();
    let mut expected = BTreeMap::new();
    let local_member_dirs = [&app, &engine]
        .into_iter()
        .flat_map(|workspace| &workspace.members)
        .map(|member| member.manifest.parent().unwrap())
        .collect::<BTreeSet<_>>();
    for workspace in [&app, &engine] {
        for member in &workspace.members {
            expected.insert(member.name.clone(), version_str.clone());
        }
    }
    check_workspace_dependencies(&app, &local_member_dirs)?;
    check_workspace_dependencies(&engine, &local_member_dirs)?;

    let ui = read_toml(&root.join(FRONTEND_MANIFEST))?;
    expect_version(
        ui["package"]["version"].as_str(),
        &version_str,
        FRONTEND_MANIFEST,
    )?;
    for path in [
        "app/ui/package.json",
        "app/ui/package-lock.json",
        "app/ui/src-tauri/tauri.conf.json",
    ] {
        let document: serde_json::Value = serde_json::from_str(&read_text(&root.join(path))?)
            .map_err(|error| format!("could not parse {path}: {error}"))?;
        expect_version(document["version"].as_str(), &version_str, path)?;
        if path.ends_with("package-lock.json") {
            expect_version(
                document["packages"][""]["version"].as_str(),
                &version_str,
                "npm root package",
            )?;
        }
    }
    expected.insert("yivacy-ui".to_owned(), version_str);

    for workspace in [&app, &engine] {
        let required = workspace
            .members
            .iter()
            .map(|member| member.name.as_str())
            .collect::<Vec<_>>();
        check_lock(&workspace.root.join("Cargo.lock"), &expected, &required)?;
    }
    check_lock(
        &root.join("app/ui/src-tauri/Cargo.lock"),
        &expected,
        &["yivacy-ui"],
    )?;
    Ok(version)
}

fn check_workspace_dependencies(
    workspace: &Workspace,
    local_member_dirs: &BTreeSet<&Path>,
) -> Result<(), String> {
    let dependencies = workspace.document["workspace"]["dependencies"]
        .as_table_like()
        .ok_or_else(|| {
            format!(
                "[workspace.dependencies] missing in {}",
                workspace.manifest.display()
            )
        })?;
    for (name, dependency) in dependencies.iter() {
        let Some(path) = dependency.get("path").and_then(Item::as_str) else {
            continue;
        };
        let target = canonicalize(&workspace.root.join(path))?;
        if local_member_dirs.contains(target.as_path()) && dependency.get("version").is_some() {
            return Err(format!(
                "{}: local workspace dependency {name} must be path-only",
                workspace.manifest.display()
            ));
        }
    }
    Ok(())
}

fn check_lock(
    path: &Path,
    expected: &BTreeMap<String, String>,
    required: &[&str],
) -> Result<(), String> {
    let document = read_toml(path)?;
    let packages = document["package"]
        .as_array_of_tables()
        .ok_or_else(|| format!("no packages in {}", path.display()))?;
    for package in packages {
        if package.contains_key("source") {
            continue;
        }
        let name = package["name"]
            .as_str()
            .ok_or("locked package has no name")?;
        if let Some(version) = expected.get(name) {
            expect_version(
                package["version"].as_str(),
                version,
                &format!("{}: {name}", path.display()),
            )?;
        }
    }
    for name in required {
        if !packages.iter().any(|package| {
            !package.contains_key("source") && package["name"].as_str() == Some(name)
        }) {
            return Err(format!(
                "{}: missing workspace package {name}",
                path.display()
            ));
        }
    }
    Ok(())
}

fn expect_version(actual: Option<&str>, expected: &str, label: &str) -> Result<(), String> {
    if actual == Some(expected) {
        Ok(())
    } else {
        Err(format!(
            "{label}: expected version {expected}, found {actual:?}"
        ))
    }
}

fn set(root: &Path, target: &str) -> Result<String, String> {
    let version = parse_version(Some(target), "VERSION")?;
    let version_str = version.to_string();

    for manifest in [super::APP_MANIFEST, ENGINE_MANIFEST] {
        let path = root.join(manifest);
        let mut document = read_toml(&path)?;
        document["workspace"]["package"]["version"] = value(version_str.as_str());
        write_toml(&path, &document)?;
    }

    let ui_manifest_path = root.join(FRONTEND_MANIFEST);
    let mut ui = read_toml(&ui_manifest_path)?;
    ui["package"]["version"] = value(version_str.as_str());
    write_toml(&ui_manifest_path, &ui)?;

    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/versions-ui.mjs");
    let status = Command::new("node")
        .arg(script)
        .arg(root)
        .arg(&version_str)
        .status()
        .map_err(|error| format!("could not start node: {error}"))?;
    if !status.success() {
        return Err("could not synchronize UI versions".to_owned());
    }

    for manifest in [super::APP_MANIFEST, ENGINE_MANIFEST, FRONTEND_MANIFEST] {
        let code = super::run_cargo(
            root,
            &[
                "update",
                "--workspace",
                "--offline",
                "--manifest-path",
                manifest,
            ],
        )?;
        if code != 0 {
            return Err(format!("could not update lockfile for {manifest}"));
        }
    }
    check(root)
}

fn canonicalize(path: &Path) -> Result<PathBuf, String> {
    path.canonicalize()
        .map_err(|error| format!("could not resolve {}: {error}", path.display()))
}

fn read_text(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))
}

fn read_toml(path: &Path) -> Result<DocumentMut, String> {
    read_text(path)?
        .parse()
        .map_err(|error| format!("could not parse {}: {error}", path.display()))
}

fn write_toml(path: &Path, document: &DocumentMut) -> Result<(), String> {
    std::fs::write(path, document.to_string())
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(versions);
}
