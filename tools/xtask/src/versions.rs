use super::{ENGINE_MANIFEST, FRONTEND_MANIFEST};
use semver::Version;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use toml_edit::{value, Document, Item};

const ENGINE_SERVER_MANIFEST: &str = "packages/server/Cargo.toml";

pub(super) struct Versions {
    pub app: Version,
    pub engine: Version,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Group {
    Engine,
    App,
    Both,
}

impl Group {
    pub fn parse(input: &str) -> Result<Self, String> {
        match input {
            "engine" => Ok(Self::Engine),
            "app" => Ok(Self::App),
            "both" => Ok(Self::Both),
            _ => Err("version group must be engine, app, or both".to_owned()),
        }
    }

    fn engine(self) -> bool {
        matches!(self, Self::Engine | Self::Both)
    }

    fn app(self) -> bool {
        matches!(self, Self::App | Self::Both)
    }

    pub fn tags(self, versions: &Versions) -> Vec<String> {
        let mut tags = Vec::new();
        if self.engine() {
            tags.push(format!("engine-v{}", versions.engine));
        }
        if self.app() {
            tags.push(format!("app-v{}", versions.app));
        }
        tags
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Owner {
    App,
    Engine,
}

impl Owner {
    fn parse(input: &str) -> Result<Self, String> {
        match input {
            "engine" => Ok(Self::Engine),
            "app" => Ok(Self::App),
            _ => Err("set requires one version group: engine or app".to_owned()),
        }
    }

    fn group(self) -> Group {
        match self {
            Self::App => Group::App,
            Self::Engine => Group::Engine,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::App => "APP",
            Self::Engine => "ENGINE",
        }
    }

    fn version(self, versions: &Versions) -> &Version {
        match self {
            Self::App => &versions.app,
            Self::Engine => &versions.engine,
        }
    }
}

struct Workspace {
    root: PathBuf,
    manifest: PathBuf,
    document: Document,
    owner: Owner,
    members: Vec<Member>,
}

struct Member {
    manifest: PathBuf,
    name: String,
}

pub(super) fn run(root: &Path, args: &[String]) -> Result<i32, String> {
    let versions = match args {
        [] => read(root)?,
        [command] if command == "show" => read(root)?,
        [command] if command == "check" => check(root)?,
        [command, group, version] if command == "set" => {
            set(root, Owner::parse(group)?, version)?
        }
        [group, increment] => bump(root, Group::parse(group)?, increment)?,
        _ => {
            return Err(
                "usage: cargo xtask version [show|check|<engine|app|both> <patch|minor|major>|set <engine|app> <x.x.x>]"
                    .to_owned(),
            )
        }
    };
    println!("ENGINE {}\nAPP {}", versions.engine, versions.app);
    Ok(0)
}

pub(super) fn read(root: &Path) -> Result<Versions, String> {
    let app = read_toml(&root.join(super::APP_MANIFEST))?;
    let engine = read_toml(&root.join(ENGINE_MANIFEST))?;
    Ok(Versions {
        app: parse_version(app["workspace"]["package"]["version"].as_str(), "APP")?,
        engine: parse_version(engine["workspace"]["package"]["version"].as_str(), "ENGINE")?,
    })
}

fn parse_version(input: Option<&str>, label: &str) -> Result<Version, String> {
    let input = input.ok_or_else(|| format!("{label} needs an explicit x.x.x version"))?;
    let version =
        Version::parse(input).map_err(|error| format!("invalid {label} version: {error}"))?;
    if !version.pre.is_empty() || !version.build.is_empty() {
        return Err(format!("{label} version must use x.x.x: {input}"));
    }
    Ok(version)
}

fn load_workspace(root: &Path, relative_manifest: &str, owner: Owner) -> Result<Workspace, String> {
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
        validate_member_owner(&member_manifest, &member, &workspace_root, owner)?;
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
                "{name} must inherit {} via version.workspace = true",
                owner.label()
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
        owner,
        members,
    })
}

fn validate_member_owner(
    manifest: &Path,
    document: &Document,
    workspace_root: &Path,
    owner: Owner,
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
                "{} belongs to {}, but {} points to {}",
                document["package"]["name"].as_str().unwrap_or("package"),
                owner.label(),
                manifest.display(),
                declared_root.display()
            ));
        }
    } else if !package_dir.starts_with(workspace_root) {
        return Err(format!(
            "{} is outside the {} workspace and must declare package.workspace",
            manifest.display(),
            owner.label()
        ));
    }
    Ok(())
}

pub(super) fn check(root: &Path) -> Result<Versions, String> {
    let versions = read(root)?;
    let app = load_workspace(root, super::APP_MANIFEST, Owner::App)?;
    let engine = load_workspace(root, ENGINE_MANIFEST, Owner::Engine)?;
    let server = canonicalize(&root.join(ENGINE_SERVER_MANIFEST))?;
    if !engine
        .members
        .iter()
        .any(|member| member.manifest == server)
    {
        return Err(format!(
            "{ENGINE_SERVER_MANIFEST} must belong to the ENGINE workspace"
        ));
    }

    let mut expected = BTreeMap::new();
    let local_owners = local_owners(&app, &engine);
    for workspace in [&app, &engine] {
        let expected_version = workspace.owner.version(&versions).to_string();
        for member in &workspace.members {
            expected.insert(member.name.clone(), expected_version.clone());
        }
    }
    check_workspace_dependencies(&app, &local_owners, &versions)?;
    check_workspace_dependencies(&engine, &local_owners, &versions)?;

    let ui = read_toml(&root.join(FRONTEND_MANIFEST))?;
    let app_version = versions.app.to_string();
    expect_version(
        ui["package"]["version"].as_str(),
        &app_version,
        FRONTEND_MANIFEST,
    )?;
    for path in [
        "packages/ui/package.json",
        "packages/ui/package-lock.json",
        "packages/ui/src-tauri/tauri.conf.json",
    ] {
        let document: serde_json::Value = serde_json::from_str(&read_text(&root.join(path))?)
            .map_err(|error| format!("could not parse {path}: {error}"))?;
        expect_version(document["version"].as_str(), &app_version, path)?;
        if path.ends_with("package-lock.json") {
            expect_version(
                document["packages"][""]["version"].as_str(),
                &app_version,
                "npm root package",
            )?;
        }
    }
    expected.insert("yivacy-ui".to_owned(), app_version);

    for workspace in [&app, &engine] {
        let required = workspace
            .members
            .iter()
            .map(|member| member.name.as_str())
            .collect::<Vec<_>>();
        check_lock(&workspace.root.join("Cargo.lock"), &expected, &required)?;
    }
    check_lock(
        &root.join("packages/ui/src-tauri/Cargo.lock"),
        &expected,
        &["yivacy-ui"],
    )?;
    Ok(versions)
}

fn check_workspace_dependencies(
    workspace: &Workspace,
    local_owners: &BTreeMap<PathBuf, Owner>,
    versions: &Versions,
) -> Result<(), String> {
    let dependencies = workspace.document["workspace"]["dependencies"]
        .as_table_like()
        .ok_or_else(|| {
            format!(
                "[workspace.dependencies] missing in {}",
                workspace.manifest.display()
            )
        })?;
    let app_version = versions.app.to_string();
    for (name, dependency) in dependencies.iter() {
        let Some(owner) = dependency_owner(workspace, dependency, local_owners)? else {
            continue;
        };
        let version = dependency.get("version").and_then(Item::as_str);
        if owner == Owner::Engine && version.is_some() {
            return Err(format!(
                "{}: local ENGINE dependency {name} must be path-only",
                workspace.manifest.display()
            ));
        }
        if owner == Owner::App {
            if let Some(version) = version {
                expect_version(
                    Some(version),
                    &app_version,
                    &format!("{} dependency {name}", workspace.manifest.display()),
                )?;
            }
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

fn increment(version: &Version, increment: &str) -> Result<Version, String> {
    match increment {
        "patch" => Ok(Version::new(
            version.major,
            version.minor,
            version.patch + 1,
        )),
        "minor" => Ok(Version::new(version.major, version.minor + 1, 0)),
        "major" => Ok(Version::new(version.major + 1, 0, 0)),
        _ => Err("version increment must be patch, minor, or major".to_owned()),
    }
}

fn bump(root: &Path, group: Group, level: &str) -> Result<Versions, String> {
    let mut versions = check(root)?;
    if group.engine() {
        versions.engine = increment(&versions.engine, level)?;
    }
    if group.app() {
        versions.app = increment(&versions.app, level)?;
    }

    synchronize(root, group, versions)
}

fn set(root: &Path, owner: Owner, target: &str) -> Result<Versions, String> {
    let mut versions = check(root)?;
    match owner {
        Owner::Engine => versions.engine = parse_version(Some(target), "ENGINE")?,
        Owner::App => versions.app = parse_version(Some(target), "APP")?,
    }
    synchronize(root, owner.group(), versions)
}

fn synchronize(root: &Path, group: Group, versions: Versions) -> Result<Versions, String> {
    let app_manifest_path = root.join(super::APP_MANIFEST);
    let engine_manifest_path = root.join(ENGINE_MANIFEST);

    let app_member_dirs = if group.app() {
        let app_root = canonicalize(root)?;
        let mut document = read_toml(&app_manifest_path)?;
        document["workspace"]["package"]["version"] = value(versions.app.to_string());
        let member_dirs = workspace_member_dirs(&app_root, &document)?;
        update_member_dependency_versions(
            &app_root,
            &app_manifest_path,
            &mut document,
            &member_dirs,
            &versions.app,
        )?;
        write_toml(&app_manifest_path, &document)?;

        let path = root.join(FRONTEND_MANIFEST);
        let mut ui = read_toml(&path)?;
        ui["package"]["version"] = value(versions.app.to_string());
        write_toml(&path, &ui)?;
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("src/versions-ui.mjs");
        let status = Command::new("node")
            .arg(script)
            .arg(root)
            .arg(versions.app.to_string())
            .status()
            .map_err(|error| format!("could not start node: {error}"))?;
        if !status.success() {
            return Err("could not synchronize UI versions".to_owned());
        }
        Some(member_dirs)
    } else {
        None
    };

    if group.engine() || group.app() {
        let engine_root = canonicalize(engine_manifest_path.parent().ok_or_else(|| {
            format!("{} has no parent directory", engine_manifest_path.display())
        })?)?;
        let mut document = read_toml(&engine_manifest_path)?;
        let mut changed = false;
        if group.engine() {
            document["workspace"]["package"]["version"] = value(versions.engine.to_string());
            changed = true;
        }
        if let Some(member_dirs) = app_member_dirs.as_deref() {
            changed |= update_member_dependency_versions(
                &engine_root,
                &engine_manifest_path,
                &mut document,
                member_dirs,
                &versions.app,
            )?;
        }
        if changed {
            write_toml(&engine_manifest_path, &document)?;
        }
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

fn local_owners(app: &Workspace, engine: &Workspace) -> BTreeMap<PathBuf, Owner> {
    [app, engine]
        .into_iter()
        .flat_map(|workspace| {
            workspace.members.iter().map(move |member| {
                (
                    member.manifest.parent().unwrap().to_path_buf(),
                    workspace.owner,
                )
            })
        })
        .collect()
}

fn dependency_owner(
    workspace: &Workspace,
    dependency: &Item,
    local_owners: &BTreeMap<PathBuf, Owner>,
) -> Result<Option<Owner>, String> {
    let Some(path) = dependency.get("path").and_then(Item::as_str) else {
        return Ok(None);
    };
    let target = canonicalize(&workspace.root.join(path))?;
    Ok(local_owners.get(&target).copied())
}

fn workspace_member_dirs(
    workspace_root: &Path,
    document: &Document,
) -> Result<Vec<PathBuf>, String> {
    let members = document["workspace"]["members"].as_array().ok_or_else(|| {
        format!(
            "[workspace].members missing in {}",
            workspace_root.display()
        )
    })?;
    members
        .iter()
        .map(|item| {
            item.as_str()
                .ok_or_else(|| {
                    format!(
                        "workspace member must be a path in {}",
                        workspace_root.display()
                    )
                })
                .and_then(|path| canonicalize(&workspace_root.join(path)))
        })
        .collect()
}

fn update_member_dependency_versions(
    workspace_root: &Path,
    manifest_path: &Path,
    document: &mut Document,
    app_member_dirs: &[PathBuf],
    version: &Version,
) -> Result<bool, String> {
    let dependencies = document["workspace"]["dependencies"]
        .as_table_like_mut()
        .ok_or_else(|| {
            format!(
                "[workspace.dependencies] missing in {}",
                manifest_path.display()
            )
        })?;
    let mut updated = false;
    for (_, dependency) in dependencies.iter_mut() {
        let Some(path) = dependency.get("path").and_then(Item::as_str) else {
            continue;
        };
        if dependency.get("version").is_some()
            && app_member_dirs.contains(&canonicalize(&workspace_root.join(path))?)
        {
            dependency["version"] = value(version.to_string());
            updated = true;
        }
    }
    Ok(updated)
}

fn canonicalize(path: &Path) -> Result<PathBuf, String> {
    path.canonicalize()
        .map_err(|error| format!("could not resolve {}: {error}", path.display()))
}

fn read_text(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))
}

fn read_toml(path: &Path) -> Result<Document, String> {
    read_text(path)?
        .parse()
        .map_err(|error| format!("could not parse {}: {error}", path.display()))
}

fn write_toml(path: &Path, document: &Document) -> Result<(), String> {
    std::fs::write(path, document.to_string())
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(versions);
}
