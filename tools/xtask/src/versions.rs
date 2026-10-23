use super::FRONTEND_MANIFEST;
use semver::Version;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use toml_edit::{value, Document};

const ENGINE_MANIFEST: &str = "packages/engine/Cargo.toml";

pub(super) struct Versions {
    pub app: Version,
    pub engine: Version,
}

#[derive(Clone, Copy)]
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

struct Member {
    manifest: PathBuf,
    name: String,
    engine: bool,
}

pub(super) fn run(root: &Path, args: &[String]) -> Result<i32, String> {
    let versions = match args {
        [] => read(root)?,
        [command] if command == "show" => read(root)?,
        [command] if command == "check" => check(root)?,
        [group, increment] => bump(root, Group::parse(group)?, increment)?,
        _ => {
            return Err(
                "usage: cargo xtask version [show|check|<engine|app|both> <patch|minor|major>]"
                    .to_owned(),
            )
        }
    };
    println!("ENGINE {}\nAPP {}", versions.engine, versions.app);
    Ok(0)
}

pub(super) fn read(root: &Path) -> Result<Versions, String> {
    let workspace = read_toml(&root.join("Cargo.toml"))?;
    let engine = read_toml(&root.join(ENGINE_MANIFEST))?;
    Ok(Versions {
        app: parse_version(workspace["workspace"]["package"]["version"].as_str(), "APP")?,
        engine: parse_version(engine["package"]["version"].as_str(), "ENGINE")?,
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

fn members(root: &Path, workspace: &Document) -> Result<Vec<Member>, String> {
    workspace["workspace"]["members"]
        .as_array()
        .ok_or("workspace.members is missing")?
        .iter()
        .map(|item| {
            let path = item.as_str().ok_or("workspace member must be a path")?;
            let manifest = root.join(path).join("Cargo.toml");
            let document = read_toml(&manifest)?;
            let name = document["package"]["name"]
                .as_str()
                .ok_or_else(|| format!("package name missing in {}", manifest.display()))?
                .to_owned();
            Ok(Member {
                manifest,
                name,
                engine: path == "packages/server" || Path::new(path).starts_with("packages/engine"),
            })
        })
        .collect()
}

pub(super) fn check(root: &Path) -> Result<Versions, String> {
    let versions = read(root)?;
    let workspace = read_toml(&root.join("Cargo.toml"))?;
    let members = members(root, &workspace)?;
    let mut expected = BTreeMap::new();
    for member in &members {
        let version = if member.engine {
            &versions.engine
        } else {
            &versions.app
        }
        .to_string();
        let document = read_toml(&member.manifest)?;
        if member.engine {
            expect_version(
                document["package"]["version"].as_str(),
                &version,
                &member.name,
            )?;
        } else if document["package"]["version"]
            .get("workspace")
            .and_then(|item| item.as_bool())
            != Some(true)
        {
            return Err(format!(
                "{} must inherit APP via version.workspace = true",
                member.name
            ));
        }
        if let Some(dependency) = workspace["workspace"]["dependencies"].get(&member.name) {
            expect_version(
                dependency["version"].as_str(),
                &version,
                &format!("workspace dependency {}", member.name),
            )?;
        }
        expected.insert(member.name.clone(), version);
    }
    let ui = read_toml(&root.join(FRONTEND_MANIFEST))?;
    let app = versions.app.to_string();
    expect_version(ui["package"]["version"].as_str(), &app, FRONTEND_MANIFEST)?;
    for path in [
        "packages/ui/package.json",
        "packages/ui/package-lock.json",
        "packages/ui/src-tauri/tauri.conf.json",
    ] {
        let document: serde_json::Value = serde_json::from_str(&read_text(&root.join(path))?)
            .map_err(|error| format!("could not parse {path}: {error}"))?;
        expect_version(document["version"].as_str(), &app, path)?;
        if path.ends_with("package-lock.json") {
            expect_version(
                document["packages"][""]["version"].as_str(),
                &app,
                "npm root package",
            )?;
        }
    }
    let required: Vec<_> = members.iter().map(|member| member.name.as_str()).collect();
    check_lock(&root.join("Cargo.lock"), &expected, &required)?;
    expected.insert("yivacy-ui".to_owned(), app);
    check_lock(
        &root.join("packages/ui/src-tauri/Cargo.lock"),
        &expected,
        &["yivacy-ui"],
    )?;
    Ok(versions)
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
    let path = root.join("Cargo.toml");
    let mut workspace = read_toml(&path)?;
    let members = members(root, &workspace)?;
    if group.app() {
        workspace["workspace"]["package"]["version"] = value(versions.app.to_string());
    }
    for member in &members {
        let version = if member.engine {
            &versions.engine
        } else {
            &versions.app
        }
        .to_string();
        if member.engine && group.engine() {
            let mut document = read_toml(&member.manifest)?;
            document["package"]["version"] = value(version.clone());
            write_toml(&member.manifest, &document)?;
        }
        if workspace["workspace"]["dependencies"]
            .get(&member.name)
            .is_some()
        {
            workspace["workspace"]["dependencies"][&member.name]["version"] = value(version);
        }
    }
    write_toml(&path, &workspace)?;
    if group.app() {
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
    }
    for manifest in ["Cargo.toml", FRONTEND_MANIFEST] {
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
    include!("tests.rs");
    tests!(versions);
}
