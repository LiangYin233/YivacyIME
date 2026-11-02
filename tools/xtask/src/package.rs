use super::{
    run_cargo_for_manifest, run_in, APP_MANIFEST, ENGINE_MANIFEST, ENGINE_TARGET_DIR, FRONTEND_DIR,
    FRONTEND_MANIFEST,
};
use std::path::{Path, PathBuf};
use std::process::Command;

/// Folder that holds the built product. It is also the single runtime location:
/// the registered bridge DLL, the server process, and the window all run from
/// here, so the registered path never depends on a cargo target directory.
const ARTIFACTS_DIR: &str = "artifacts";
/// Script files removed from an existing artifact folder when it is repackaged.
const RETIRED_SETUP_SCRIPTS: [&str; 2] = ["install.ps1", "uninstall.ps1"];
const RETIRED_DICTIONARY_ARTIFACTS: [&str; 4] = [
    "yivacyime.yvp",
    "LICENSES",
    "assets/dictionary/yivacyime.yvp",
    "assets/dictionary/LICENSES",
];
const DEFAULT_RUNTIME_CONFIG_NAME: &str = "config.default.json";
const DEFAULT_RUNTIME_CONFIG_SOURCE: &str = "target/xtask/config.default.json";
const DEFAULT_DICTIONARY_SOURCE_DIR: &str = "assets/dictionary";
const DEFAULT_DICTIONARY_PACK_NAME: &str = "yivacyime.yvp";
const DEFAULT_DICTIONARY_LICENSES_NAME: &str = "LICENSES";
const DEFAULT_DICTIONARY_METADATA_NAME: &str = "metadata.json";
const DEFAULT_DICTIONARY_PACK_ASSET_PATH: &str =
    "assets/dictionaries/import-yivacyime/yivacyime.yvp";
const DEFAULT_DICTIONARY_LICENSES_ASSET_PATH: &str =
    "assets/dictionaries/import-yivacyime/LICENSES";
const DEFAULT_DICTIONARY_METADATA_ASSET_PATH: &str =
    "assets/dictionaries/import-yivacyime/metadata.json";
/// One built file copied into [`ARTIFACTS_DIR`].
struct Artifact {
    part: &'static str,
    name: &'static str,
    source: PathBuf,
}

fn stop_on_failure(code: i32) -> Option<i32> {
    (code != 0).then_some(code)
}

/// Builds every part and stages the product into one folder.
///
/// The frontend is always built for production (`custom-protocol`), so the
/// staged window embeds its page and never needs the Vite dev server.
/// Install frontend dependencies separately with `cargo xtask setup-frontend`.
pub(super) fn package(root: &Path, debug: bool) -> Result<i32, String> {
    let versions = super::versions::check(root)?;
    super::key_codes::run(root, true)?;
    if !cfg!(windows) {
        return Err(
            "packaging builds the Windows TSF bridge and the WebView2 window; run it on Windows"
                .to_owned(),
        );
    }
    ensure_default_dictionary_payload(root)?;
    let profile = if debug { "debug" } else { "release" };
    if let Some(code) = stop_on_failure(build_components(root, debug)?) {
        return Ok(code);
    }
    write_default_runtime_config(root)?;

    let artifacts = packaged_artifacts(profile);

    let output_dir = root.join(ARTIFACTS_DIR);
    std::fs::create_dir_all(&output_dir)
        .map_err(|error| format!("could not create {ARTIFACTS_DIR}/: {error}"))?;
    let mut entries = Vec::with_capacity(artifacts.len());
    for artifact in &artifacts {
        let source = root.join(&artifact.source);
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

    remove_stale_setup_scripts(&output_dir)?;
    remove_relocated_dictionary_artifacts(&output_dir)?;

    let (git_head, git_dirty) = git_state(root);
    let built_ms = now_ms();
    let built_utc = utc_timestamp(built_ms);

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

fn remove_stale_setup_scripts(output_dir: &Path) -> Result<(), String> {
    for name in RETIRED_SETUP_SCRIPTS {
        let path = output_dir.join(name);
        match std::fs::remove_file(&path) {
            Ok(()) => println!("removed stale package file {}", path.display()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "could not remove stale package file {}: {error}",
                    path.display()
                ));
            }
        }
    }
    Ok(())
}

fn remove_relocated_dictionary_artifacts(output_dir: &Path) -> Result<(), String> {
    for name in RETIRED_DICTIONARY_ARTIFACTS {
        let path = output_dir.join(name);
        match std::fs::remove_file(&path) {
            Ok(()) => println!("removed relocated package file {}", path.display()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "could not remove relocated package file {}: {error}",
                    path.display()
                ));
            }
        }
    }
    Ok(())
}

fn build_components(root: &Path, debug: bool) -> Result<i32, String> {
    let parallelism = std::thread::available_parallelism()
        .map_err(|error| format!("could not determine Cargo build parallelism: {error}"))?
        .get();
    let jobs = (parallelism / 3).max(1).to_string();
    println!("building ENGINE, APP and UI in parallel ({jobs} Cargo jobs each)");
    run_build_branches(
        || {
            build_rust(
                root,
                ENGINE_MANIFEST,
                debug,
                &jobs,
                &["-p", "yivacy-server"],
            )
        },
        || {
            build_rust(
                root,
                APP_MANIFEST,
                debug,
                &jobs,
                &[
                    "-p",
                    "yivacy-cli",
                    "-p",
                    "yivacy-installer",
                    "-p",
                    "yivacy-tsf",
                ],
            )
        },
        || build_frontend(root, debug, &jobs),
    )
}

fn run_build_branches(
    engine: impl FnOnce() -> Result<i32, String> + Send,
    app: impl FnOnce() -> Result<i32, String> + Send,
    frontend: impl FnOnce() -> Result<i32, String>,
) -> Result<i32, String> {
    std::thread::scope(|scope| {
        let engine = scope.spawn(engine);
        let app = scope.spawn(app);
        let frontend = frontend();
        // Every branch must finish before returning or staging any artifacts.
        let engine = engine.join().expect("ENGINE build worker panicked");
        let app = app.join().expect("APP build worker panicked");
        for result in [engine, app, frontend] {
            if let Some(code) = stop_on_failure(result?) {
                return Ok(code);
            }
        }
        Ok(0)
    })
}

fn build_rust(
    root: &Path,
    manifest: &str,
    debug: bool,
    jobs: &str,
    options: &[&str],
) -> Result<i32, String> {
    let mut arguments = vec!["build", "--locked", "--offline", "--jobs", jobs];
    if !debug {
        arguments.push("--release");
    }
    arguments.extend_from_slice(options);
    run_cargo_for_manifest(root, manifest, &arguments)
}

fn build_frontend(root: &Path, debug: bool, jobs: &str) -> Result<i32, String> {
    // The window embeds `packages/ui/dist`, so the page bundle has to exist first.
    let frontend = root.join(FRONTEND_DIR);
    let build_dir = root.join("target/xtask/frontend-dist");
    let build_dir_arg = build_dir.to_string_lossy();
    // Windows resolves `npm` through `npm.cmd`, which `Command` does not search.
    let code = run_in(
        &frontend,
        "npm.cmd",
        &[
            "run",
            "build",
            "--",
            "--outDir",
            &build_dir_arg,
            "--emptyOutDir",
        ],
    )
    .map_err(|error| {
        format!("{error}; install Node.js so `npm run build` works in {FRONTEND_DIR}/")
    })?;
    if let Some(code) = stop_on_failure(code) {
        return Ok(code);
    }
    sync_frontend_dist(&build_dir, &frontend.join("dist"))
        .map_err(|error| format!("could not refresh {FRONTEND_DIR}/dist: {error}"))?;
    build_rust(
        root,
        FRONTEND_MANIFEST,
        debug,
        jobs,
        &["--features", "custom-protocol"],
    )
}

/// Preserve the mtimes Cargo tracks for unchanged embedded frontend assets.
fn sync_frontend_dist(source: &Path, destination: &Path) -> std::io::Result<()> {
    use std::fs;
    use std::io::ErrorKind;

    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            sync_frontend_dist(&entry.path(), &target)?;
        } else {
            let contents = fs::read(entry.path())?;
            let unchanged = match fs::read(&target) {
                Ok(previous) => previous == contents,
                Err(error) if error.kind() == ErrorKind::NotFound => false,
                Err(error) => return Err(error),
            };
            if !unchanged {
                fs::write(target, contents)?;
            }
        }
    }
    for entry in fs::read_dir(destination)? {
        let entry = entry?;
        if !source.join(entry.file_name()).try_exists()? {
            if entry.file_type()?.is_dir() {
                fs::remove_dir_all(entry.path())?;
            } else {
                fs::remove_file(entry.path())?;
            }
        }
    }
    Ok(())
}

fn ensure_default_dictionary_payload(root: &Path) -> Result<(), String> {
    let source_dir = root.join(DEFAULT_DICTIONARY_SOURCE_DIR);
    for name in [
        DEFAULT_DICTIONARY_PACK_NAME,
        DEFAULT_DICTIONARY_LICENSES_NAME,
        DEFAULT_DICTIONARY_METADATA_NAME,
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
    yivacy_dict::pack::load_file(&pack_path).map_err(|error| {
        format!(
            "the default dictionary payload must be a valid YVP pack (error {}): {}",
            error.code().as_u32(),
            pack_path.display()
        )
    })?;
    Ok(())
}

fn write_default_runtime_config(root: &Path) -> Result<(), String> {
    let path = root.join(DEFAULT_RUNTIME_CONFIG_SOURCE);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let mut config = yivacy_host::RuntimeConfig::default();
    config
        .dictionary_ids
        .push(yivacy_host::PRESET_DICTIONARY_ID.to_owned());
    let contents = serde_json::to_vec_pretty(&config)
        .map_err(|error| format!("could not serialize the default runtime config: {error}"))?;
    std::fs::write(&path, contents)
        .map_err(|error| format!("could not write {}: {error}", path.display()))
}

/// The files every package stages into [`ARTIFACTS_DIR`].
///
/// This list names the runtime files staged for the engine, TSF bridge, and UI.
fn packaged_artifacts(profile: &str) -> Vec<Artifact> {
    let target = Path::new("target").join(profile);
    let engine_target = Path::new(ENGINE_TARGET_DIR).join(profile);
    let mut artifacts = vec![
        Artifact {
            part: "installer",
            name: "installer.exe",
            source: target.join("installer.exe"),
        },
        Artifact {
            part: "server",
            name: "yivacy-server.exe",
            source: engine_target.join("yivacy-server.exe"),
        },
        Artifact {
            part: "dictionary",
            name: DEFAULT_DICTIONARY_PACK_ASSET_PATH,
            source: Path::new(DEFAULT_DICTIONARY_SOURCE_DIR).join(DEFAULT_DICTIONARY_PACK_NAME),
        },
        Artifact {
            part: "dictionary-license",
            name: DEFAULT_DICTIONARY_LICENSES_ASSET_PATH,
            source: Path::new(DEFAULT_DICTIONARY_SOURCE_DIR).join(DEFAULT_DICTIONARY_LICENSES_NAME),
        },
        Artifact {
            part: "dictionary-metadata",
            name: DEFAULT_DICTIONARY_METADATA_ASSET_PATH,
            source: Path::new(DEFAULT_DICTIONARY_SOURCE_DIR).join(DEFAULT_DICTIONARY_METADATA_NAME),
        },
        Artifact {
            part: "tsf",
            name: "yivacy_tsf.dll",
            source: target.join("yivacy_tsf.dll"),
        },
        Artifact {
            part: "ui",
            name: "yivacy-ui.exe",
            source: Path::new(FRONTEND_DIR)
                .join("src-tauri")
                .join(&target)
                .join("yivacy-ui.exe"),
        },
        Artifact {
            part: "tool",
            name: "yivacy.exe",
            source: target.join("yivacy.exe"),
        },
        Artifact {
            part: "config",
            name: DEFAULT_RUNTIME_CONFIG_NAME,
            source: PathBuf::from(DEFAULT_RUNTIME_CONFIG_SOURCE),
        },
    ];
    artifacts.extend(
        [
            "assets/logo.ico",
            "assets/yivacy-zh.ico",
            "assets/yivacy-en.ico",
            "assets/extensions/emoji.json",
            "assets/extensions/LICENSES",
        ]
        .into_iter()
        .map(|name| Artifact {
            part: "asset",
            name,
            source: PathBuf::from(name),
        }),
    );
    artifacts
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

/// Formats epoch milliseconds as `YYYY-MM-DDTHH:MM:SSZ` for the manifest.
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
    Ok(format!("{:x}", Sha256::digest(&bytes)))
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
