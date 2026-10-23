use super::{run_cargo, run_in, FRONTEND_MANIFEST};
use std::path::Path;
use std::process::Command;

/// Folder that holds the built product. It is also the single runtime location:
/// the registered bridge DLL, the server process, and the window all run from
/// here, so the registered path never depends on a cargo target directory.
const ARTIFACTS_DIR: &str = "artifacts";
/// Frontend root (Tauri project plus Vite sources).
const FRONTEND_DIR: &str = "packages/ui";
/// Register/install/run script copied into the packaged folder.
const INSTALL_SCRIPT_TEMPLATE: &str = "tools/packaging/install.ps1";
/// Name the install script gets inside the packaged folder.
const INSTALL_SCRIPT_NAME: &str = "install.ps1";
const UNINSTALL_SCRIPT_TEMPLATE: &str = "tools/packaging/uninstall.ps1";
const UNINSTALL_SCRIPT_NAME: &str = "uninstall.ps1";
const DEFAULT_DICTIONARY_SOURCE_DIR: &str = "assets/dictionary";
const DEFAULT_DICTIONARY_PACK_NAME: &str = "yivacyime.yvp";
const DEFAULT_DICTIONARY_LICENSES_NAME: &str = "LICENSES";
/// One built file copied into [`ARTIFACTS_DIR`].
struct Artifact {
    part: &'static str,
    name: &'static str,
    source: Vec<String>,
}

fn stop_on_failure(code: i32) -> Option<i32> {
    (code != 0).then_some(code)
}

/// Builds every part and stages the product into one folder.
///
/// The frontend is always built for production (`custom-protocol`), so the
/// staged window embeds its page and never needs the Vite dev server.
pub(super) fn package(root: &Path, debug: bool) -> Result<i32, String> {
    let versions = super::versions::check(root)?;
    if !cfg!(windows) {
        return Err(
            "packaging builds the Windows TSF bridge and the WebView2 window; run it on Windows"
                .to_owned(),
        );
    }
    ensure_default_dictionary_payload(root)?;
    let profile = if debug { "debug" } else { "release" };
    let frontend = root.join(FRONTEND_DIR);
    if !frontend.join("node_modules").is_dir() {
        return Err(format!(
            "{FRONTEND_DIR}/node_modules is missing; run `npm install` in {FRONTEND_DIR}/ first"
        ));
    }

    let mut backend_args = vec!["build", "--locked", "--offline"];
    if !debug {
        backend_args.push("--release");
    }
    backend_args.extend([
        "-p",
        "yivacy-server",
        "-p",
        "yivacy-cli",
        "-p",
        "yivacy-tsf",
    ]);
    if let Some(code) = stop_on_failure(run_cargo(root, &backend_args)?) {
        return Ok(code);
    }

    // The window embeds `packages/ui/dist`, so the page bundle has to exist first.
    // Windows resolves `npm` through `npm.cmd`, which `Command` does not search.
    let code = run_in(&frontend, "npm.cmd", &["run", "build"]).map_err(|error| {
        format!("{error}; install Node.js so `npm run build` works in {FRONTEND_DIR}/")
    })?;
    if let Some(code) = stop_on_failure(code) {
        return Ok(code);
    }
    let mut window_args = vec![
        "build",
        "--locked",
        "--offline",
        "--features",
        "custom-protocol",
        "--manifest-path",
        FRONTEND_MANIFEST,
    ];
    if !debug {
        window_args.push("--release");
    }
    if let Some(code) = stop_on_failure(run_cargo(root, &window_args)?) {
        return Ok(code);
    }

    let artifacts = packaged_artifacts(profile);

    let output_dir = root.join(ARTIFACTS_DIR);
    std::fs::create_dir_all(&output_dir)
        .map_err(|error| format!("could not create {ARTIFACTS_DIR}/: {error}"))?;
    for stale_name in [
        "logo.ico",
        "yivacy-zh.ico",
        "yivacy-en.ico",
        "assets/models/wanxiang-lts-zh-hans.gram",
    ] {
        let stale_path = output_dir.join(stale_name);
        if stale_path.is_file() {
            std::fs::remove_file(&stale_path).map_err(|error| {
                format!(
                    "could not remove stale packaged asset {}: {error}",
                    stale_path.display()
                )
            })?;
        }
    }
    let mut entries = Vec::with_capacity(artifacts.len());
    for artifact in &artifacts {
        let source = artifact
            .source
            .iter()
            .fold(root.to_path_buf(), |path, part| path.join(part));
        let bytes = std::fs::metadata(&source)
            .map_err(|error| {
                format!(
                    "{} is missing ({error}); the build did not produce it",
                    source.display()
                )
            })?
            .len();
        let destination = output_dir.join(artifact.name);
        if let Some(parent) = destination.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
        }
        std::fs::copy(&source, &destination).map_err(|error| {
            format!(
                "could not write {} ({error}); stop the process that is running it and retry",
                destination.display()
            )
        })?;
        let sha256 = sha256_file(&destination)?;
        println!(
            "packaged {} ({profile}, {bytes} bytes, sha256 {})",
            artifact.name,
            &sha256[..16]
        );
        entries.push(ArtifactEntry {
            part: artifact.part.to_owned(),
            path: artifact.name.to_owned(),
            bytes,
            sha256,
        });
    }

    let (git_head, git_dirty) = git_state(root);
    let built_ms = now_ms();
    let built_utc = utc_timestamp(built_ms);

    let install_bytes = write_install_script(
        root,
        &output_dir,
        profile,
        &built_utc,
        git_head.as_deref(),
        git_dirty,
    )?;
    let install_path = output_dir.join(INSTALL_SCRIPT_NAME);
    println!("wrote {} ({install_bytes} bytes)", install_path.display());
    entries.push(ArtifactEntry {
        part: "installer".to_owned(),
        path: INSTALL_SCRIPT_NAME.to_owned(),
        bytes: install_bytes,
        sha256: sha256_file(&install_path)?,
    });

    let uninstall_path = output_dir.join(UNINSTALL_SCRIPT_NAME);
    let uninstall_source = root.join(UNINSTALL_SCRIPT_TEMPLATE);
    std::fs::copy(&uninstall_source, &uninstall_path)
        .map_err(|error| format!("could not stage {}: {error}", uninstall_path.display()))?;
    let uninstall_bytes = std::fs::metadata(&uninstall_path)
        .map_err(|error| format!("could not inspect {}: {error}", uninstall_path.display()))?
        .len();
    entries.push(ArtifactEntry {
        part: "uninstaller".to_owned(),
        path: UNINSTALL_SCRIPT_NAME.to_owned(),
        bytes: uninstall_bytes,
        sha256: sha256_file(&uninstall_path)?,
    });

    let manifest = manifest_value(
        &versions,
        profile,
        built_ms,
        &built_utc,
        &entries,
        git_head.as_deref(),
        git_dirty,
    );
    let manifest_path = output_dir.join("manifest.json");
    std::fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest)
            .map_err(|error| format!("could not serialize the manifest: {error}"))?,
    )
    .map_err(|error| format!("could not write {}: {error}", manifest_path.display()))?;
    println!("wrote {}", manifest_path.display());
    Ok(0)
}

fn ensure_default_dictionary_payload(root: &Path) -> Result<(), String> {
    let source_dir = root.join(DEFAULT_DICTIONARY_SOURCE_DIR);
    for name in [
        DEFAULT_DICTIONARY_PACK_NAME,
        DEFAULT_DICTIONARY_LICENSES_NAME,
    ] {
        let path = source_dir.join(name);
        if !path.is_file() {
            return Err(format!(
                "the default dictionary payload is incomplete: {name} is missing from {}",
                source_dir.display()
            ));
        }
    }
    let pack_path = source_dir.join(DEFAULT_DICTIONARY_PACK_NAME);
    yivacy_pack::load_file(&pack_path).map_err(|error| {
        format!(
            "the default dictionary payload must be a valid YVP pack (error {}): {}",
            error.code().as_u32(),
            pack_path.display()
        )
    })?;
    Ok(())
}

/// The files every package stages into [`ARTIFACTS_DIR`].
///
/// `tools/packaging/install.ps1` declares the files it needs and refuses to run
/// when one is absent, so this list is a contract rather than an implementation
/// detail: `every_file_the_installer_requires_is_packaged` checks the two sides
/// against each other.
fn packaged_artifacts(profile: &str) -> Vec<Artifact> {
    vec![
        Artifact {
            part: "server",
            name: "yivacy-server.exe",
            source: vec!["target".into(), profile.into(), "yivacy-server.exe".into()],
        },
        Artifact {
            part: "dictionary",
            name: DEFAULT_DICTIONARY_PACK_NAME,
            source: vec![
                "assets".into(),
                "dictionary".into(),
                DEFAULT_DICTIONARY_PACK_NAME.into(),
            ],
        },
        Artifact {
            part: "dictionary-license",
            name: DEFAULT_DICTIONARY_LICENSES_NAME,
            source: vec![
                "assets".into(),
                "dictionary".into(),
                DEFAULT_DICTIONARY_LICENSES_NAME.into(),
            ],
        },
        Artifact {
            part: "tsf",
            name: "yivacy_tsf.dll",
            source: vec!["target".into(), profile.into(), "yivacy_tsf.dll".into()],
        },
        Artifact {
            part: "ui",
            name: "yivacy-ui.exe",
            source: vec![
                FRONTEND_DIR.into(),
                "src-tauri".into(),
                "target".into(),
                profile.into(),
                "yivacy-ui.exe".into(),
            ],
        },
        Artifact {
            part: "tool",
            name: "yivacy.exe",
            source: vec!["target".into(), profile.into(), "yivacy.exe".into()],
        },
        Artifact {
            part: "asset",
            name: "assets/logoWithoutBg.svg",
            source: vec!["assets".into(), "logoWithoutBg.svg".into()],
        },
        Artifact {
            part: "asset",
            name: "assets/logoWithBg.svg",
            source: vec!["assets".into(), "logoWithBg.svg".into()],
        },
        Artifact {
            part: "asset",
            name: "assets/yivacy-zh.svg",
            source: vec!["assets".into(), "yivacy-zh.svg".into()],
        },
        Artifact {
            part: "asset",
            name: "assets/yivacy-en.svg",
            source: vec!["assets".into(), "yivacy-en.svg".into()],
        },
        Artifact {
            part: "asset",
            name: "assets/yivacy-zh.png",
            source: vec!["assets".into(), "yivacy-zh.png".into()],
        },
        Artifact {
            part: "asset",
            name: "assets/yivacy-en.png",
            source: vec!["assets".into(), "yivacy-en.png".into()],
        },
        Artifact {
            part: "asset",
            name: "assets/logo.png",
            source: vec!["assets".into(), "logo.png".into()],
        },
        Artifact {
            part: "asset",
            name: "assets/logo.ico",
            source: vec!["assets".into(), "logo.ico".into()],
        },
        Artifact {
            part: "asset",
            name: "assets/yivacy-zh.ico",
            source: vec!["assets".into(), "yivacy-zh.ico".into()],
        },
        Artifact {
            part: "asset",
            name: "assets/yivacy-en.ico",
            source: vec!["assets".into(), "yivacy-en.ico".into()],
        },
    ]
}

/// Writes the register/install/run script next to the built files.
///
/// The script itself is versioned in the repository; the generated copy gets a
/// header naming the build it belongs to, so a folder that was copied elsewhere
/// still says which build it holds.
fn write_install_script(
    root: &Path,
    output_dir: &Path,
    profile: &str,
    built_utc: &str,
    git_head: Option<&str>,
    git_dirty: bool,
) -> Result<u64, String> {
    let template_path = root.join(INSTALL_SCRIPT_TEMPLATE);
    let template = std::fs::read_to_string(&template_path)
        .map_err(|error| format!("could not read {}: {error}", template_path.display()))?;
    let git = match git_head {
        Some(head) if git_dirty => format!("{head} (with uncommitted changes)"),
        Some(head) => head.to_owned(),
        None => "unknown".to_owned(),
    };
    let header = format!(
        "# Generated by `cargo xtask package` ({profile}) at {built_utc}.\n\
         # Build under git {git}.\n\
         # Do not edit this copy: the source is {INSTALL_SCRIPT_TEMPLATE}.\n\n"
    );
    let destination = output_dir.join(INSTALL_SCRIPT_NAME);
    let contents = format!("{header}{template}");
    std::fs::write(&destination, contents)
        .map_err(|error| format!("could not write {}: {error}", destination.display()))?;
    Ok(std::fs::metadata(&destination)
        .map(|metadata| metadata.len())
        .unwrap_or(0))
}

/// One manifest row for a staged file.
struct ArtifactEntry {
    part: String,
    path: String,
    bytes: u64,
    sha256: String,
}

fn manifest_value(
    versions: &super::versions::Versions,
    profile: &str,
    built_ms: u64,
    built_utc: &str,
    entries: &[ArtifactEntry],
    git_head: Option<&str>,
    git_dirty: bool,
) -> serde_json::Value {
    serde_json::json!({
        "product": "Yivacy IME",
        "app_version": versions.app.to_string(),
        "engine_version": versions.engine.to_string(),
        "profile": profile,
        "built_ms": built_ms,
        "built_utc": built_utc,
        "git_head": git_head,
        "git_dirty": git_dirty,
        "files": entries
            .iter()
            .map(|entry| serde_json::json!({
                "part": entry.part,
                "path": entry.path,
                "bytes": entry.bytes,
                "sha256": entry.sha256,
            }))
            .collect::<Vec<_>>(),
    })
}

/// Formats epoch milliseconds as `YYYY-MM-DDTHH:MM:SSZ`.
///
/// std has no calendar formatting, and the build stamp is worth having both in
/// the manifest and in the generated installer header.
fn utc_timestamp(epoch_ms: u64) -> String {
    let seconds = epoch_ms / 1_000;
    let days = i64::try_from(seconds / 86_400).unwrap_or(i64::MAX);
    let seconds_of_day = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        seconds_of_day / 3_600,
        (seconds_of_day % 3_600) / 60,
        seconds_of_day % 60
    )
}

/// Days since 1970-01-01 to a civil date, after Howard Hinnant's algorithm.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    (if month <= 2 { year + 1 } else { year }, month, day)
}

fn sha256_file(path: &Path) -> Result<String, String> {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    let digest = Sha256::digest(&bytes);
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    Ok(hex)
}

fn git_state(root: &Path) -> (Option<String>, bool) {
    let head = Command::new("git")
        .args(["rev-parse", "--short", "HEAD"])
        .current_dir(root)
        .output()
        .ok()
        .filter(|output| output.status.success())
        .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_owned())
        .filter(|head| !head.is_empty());
    let dirty = Command::new("git")
        .args(["status", "--porcelain"])
        .current_dir(root)
        .output()
        .map(|output| !String::from_utf8_lossy(&output.stdout).trim().is_empty())
        .unwrap_or(true);
    (head, dirty)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    tests!(package);
}
