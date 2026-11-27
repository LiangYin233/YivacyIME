use super::{
    npm_command, parallel_jobs, run_cargo_for_manifest, run_in, run_parallel_branches,
    APP_MANIFEST, ENGINE_MANIFEST, ENGINE_TARGET_DIR, FRONTEND_DIR, FRONTEND_MANIFEST,
};
use std::path::{Path, PathBuf};
use yivacy_host::package::{
    PackageFile, DEFAULT_DICTIONARY_LICENSES_PATH, DEFAULT_DICTIONARY_SOURCE_PATH,
    DEFAULT_RUNTIME_CONFIG_NAME, MANIFEST_FILE, PRODUCT_NAME, REQUIRED_FILES,
};
use yivacy_rime_import::DiagnosticSeverity;

/// Folder that holds the built product. It is also the single runtime location:
/// the registered bridge DLL, the server process, and the window all run from
/// here, so the registered path never depends on a cargo target directory.
const ARTIFACTS_DIR: &str = "artifacts";
/// Files removed from an existing artifact folder when it is repackaged.
const RETIRED_ARTIFACTS: [&str; 7] = [
    "install.ps1",
    "uninstall.ps1",
    "installer.exe",
    "yivacyime.yvp",
    "LICENSES",
    "assets/dictionary/yivacyime.yvp",
    "assets/dictionary/metadata.json",
];
/// Directories removed from an existing artifact folder when it is repackaged.
const RETIRED_ARTIFACT_DIRS: [&str; 1] = ["assets/dictionaries"];
const DEFAULT_RUNTIME_CONFIG_SOURCE: &str = "target/xtask/config.default.json";
const DEFAULT_DICTIONARY_STAMP_SOURCE: &str = "target/xtask/default-dictionary-verified.sha256";
/// One built file copied into [`ARTIFACTS_DIR`].
struct Artifact {
    part: &'static str,
    name: &'static str,
    source: PathBuf,
}

pub(super) fn installer(root: &Path) -> Result<i32, String> {
    let versions = super::versions::check(root)?;
    build_installer(root, &versions)
}

pub(super) fn build_installer(
    root: &Path,
    versions: &super::versions::Versions,
) -> Result<i32, String> {
    super::ensure_windows("installer build")?;
    let artifacts_dir = root.join(ARTIFACTS_DIR);
    let manifest_path = artifacts_dir.join(MANIFEST_FILE);
    if !manifest_path.is_file() {
        return Err(format!(
            "{} is missing; run `cargo xtask package` before building the installer",
            manifest_path.display()
        ));
    }
    let script = root.join("tools/packaging/yivacyime.iss");
    if !script.is_file() {
        return Err(format!("installer script is missing: {}", script.display()));
    }
    let iscc = find_inno_setup_compiler()?;
    let version_define = format!("/DAppVersion={}", versions.app);
    let source_define = format!("/DSourceDir={}", artifacts_dir.display());
    let output_define = format!("/DOutputDir={}", artifacts_dir.display());
    let script_arg = script.to_string_lossy().into_owned();
    let status = std::process::Command::new(&iscc)
        .args([&version_define, &source_define, &output_define, &script_arg])
        .current_dir(root)
        .status()
        .map_err(|error| format!("could not start {}: {error}", iscc.display()))?;
    let code = status.code().unwrap_or(1);
    if code == 0 {
        println!(
            "built installer {}/YivacyIME-Setup-{}.exe",
            ARTIFACTS_DIR, versions.app
        );
    }
    Ok(code)
}

fn find_inno_setup_compiler() -> Result<PathBuf, String> {
    if let Some(explicit) = std::env::var_os("INNO_SETUP_ISCC").filter(|value| !value.is_empty()) {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Ok(path);
        }
        return Err(format!(
            "INNO_SETUP_ISCC points to a missing file: {}",
            path.display()
        ));
    }
    let mut candidates = Vec::new();
    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        candidates.push(PathBuf::from(local_app_data).join(r"Programs\Inno Setup 6\ISCC.exe"));
    }
    candidates.push(PathBuf::from(
        r"C:\Program Files (x86)\Inno Setup 6\ISCC.exe",
    ));
    candidates.push(PathBuf::from(r"C:\Program Files\Inno Setup 6\ISCC.exe"));
    if let Some(found) = candidates.into_iter().find(|path| path.is_file()) {
        return Ok(found);
    }
    if let Ok(status) = std::process::Command::new("ISCC.exe")
        .arg("/?")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
    {
        if status.success() || status.code().is_some() {
            return Ok(PathBuf::from("ISCC.exe"));
        }
    }
    Err(
        "Inno Setup 6.5+ compiler (ISCC.exe) not found; install with `winget install --id JRSoftware.InnoSetup --scope user` or set INNO_SETUP_ISCC"
            .to_owned(),
    )
}

pub(super) fn package(root: &Path, debug: bool) -> Result<i32, String> {
    let versions = super::versions::check(root)?;
    super::key_codes::run(root, true)?;
    package_with_versions(root, debug, &versions, true)
}

pub(super) fn package_with_versions(
    root: &Path,
    debug: bool,
    versions: &super::versions::Versions,
    build_frontend_assets: bool,
) -> Result<i32, String> {
    if !cfg!(windows) {
        return Err(
            "packaging builds the Windows TSF bridge and the WebView2 window; run it on Windows"
                .to_owned(),
        );
    }
    ensure_default_dictionary_payload(root)?;
    let profile = if debug { "debug" } else { "release" };
    let code = build_components(root, debug, build_frontend_assets)?;
    if code != 0 {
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
            file: PackageFile {
                path: artifact.name.to_owned(),
                bytes,
                sha256,
            },
        });
    }

    remove_retired_artifacts(&output_dir)?;

    let (git_head, git_dirty) = git_state(root);
    let built_ms = now_ms();
    let built_utc = utc_timestamp(built_ms);

    let manifest = manifest_value(
        versions,
        profile,
        built_ms,
        &built_utc,
        &entries,
        git_head.as_deref(),
        git_dirty,
    );
    let manifest_path = output_dir.join(MANIFEST_FILE);
    std::fs::write(
        &manifest_path,
        serde_json::to_vec_pretty(&manifest)
            .map_err(|error| format!("could not serialize the manifest: {error}"))?,
    )
    .map_err(|error| format!("could not write {}: {error}", manifest_path.display()))?;
    println!("wrote {}", manifest_path.display());
    Ok(0)
}

fn remove_retired_artifacts(output_dir: &Path) -> Result<(), String> {
    for name in RETIRED_ARTIFACTS {
        let path = output_dir.join(name);
        match std::fs::remove_file(&path) {
            Ok(()) => println!("removed retired package file {}", path.display()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "could not remove retired package file {}: {error}",
                    path.display()
                ));
            }
        }
    }
    for name in RETIRED_ARTIFACT_DIRS {
        let path = output_dir.join(name);
        match std::fs::remove_dir_all(&path) {
            Ok(()) => println!("removed retired package directory {}", path.display()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(format!(
                    "could not remove retired package directory {}: {error}",
                    path.display()
                ));
            }
        }
    }
    Ok(())
}

fn build_components(root: &Path, debug: bool, build_frontend_assets: bool) -> Result<i32, String> {
    let jobs = parallel_jobs(3)?;
    println!("building ENGINE, APP and UI in parallel ({jobs} Cargo jobs each)");
    run_parallel_branches(vec![
        Box::new(|| {
            build_rust(
                root,
                ENGINE_MANIFEST,
                debug,
                &jobs,
                &["-p", "yivacy-server"],
            )
        }),
        Box::new(|| {
            build_rust(
                root,
                APP_MANIFEST,
                debug,
                &jobs,
                &["-p", "yivacy-cli", "-p", "yivacy-tsf"],
            )
        }),
        Box::new(|| build_frontend(root, debug, &jobs, build_frontend_assets)),
    ])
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

fn build_frontend(
    root: &Path,
    debug: bool,
    jobs: &str,
    build_frontend_assets: bool,
) -> Result<i32, String> {
    if build_frontend_assets {
        // The window embeds `packages/ui/dist`, so the page bundle has to exist first.
        let frontend = root.join(FRONTEND_DIR);
        let build_dir = root.join("target/xtask/frontend-dist");
        let build_dir_arg = build_dir.to_string_lossy();
        // Windows resolves `npm` through `npm.cmd`, which `Command` does not search.
        let code = run_in(
            &frontend,
            npm_command(),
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
        if code != 0 {
            return Ok(code);
        }
        sync_frontend_dist(&build_dir, &frontend.join("dist"))
            .map_err(|error| format!("could not refresh {FRONTEND_DIR}/dist: {error}"))?;
    }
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

/// Verifies the bundled dictionary source set, rebuilding and stamping if needed.
fn ensure_default_dictionary_payload(root: &Path) -> Result<(), String> {
    let source = root.join(DEFAULT_DICTIONARY_SOURCE_PATH);
    let directory = source.parent().ok_or_else(|| {
        format!(
            "the default dictionary source has no directory: {}",
            source.display()
        )
    })?;
    let licenses = root.join(DEFAULT_DICTIONARY_LICENSES_PATH);
    let stamp_path = root.join(DEFAULT_DICTIONARY_STAMP_SOURCE);
    let digest = yivacy_rime_import::source_digest(directory).map_err(|error| {
        format!(
            "the default dictionary sources must compile (error {}): {}",
            error.code().as_u32(),
            directory.display()
        )
    })?;
    if licenses.is_file()
        && std::fs::read_to_string(&stamp_path)
            .ok()
            .is_some_and(|recorded| recorded.trim() == digest)
    {
        return Ok(());
    }
    let report = yivacy_rime_import::build_directory(directory).map_err(|error| {
        format!(
            "the default dictionary sources must compile (error {}): {}",
            error.code().as_u32(),
            directory.display()
        )
    })?;
    if let Some(diagnostic) = report
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error)
    {
        return Err(format!(
            "the default dictionary source {}:{} is invalid: {}",
            diagnostic.file, diagnostic.line, diagnostic.message
        ));
    }
    if report.manifest.total_rows == 0 {
        return Err(format!(
            "the default dictionary sources produced no rows: {}",
            directory.display()
        ));
    }
    if !licenses.is_file() {
        return Err(format!(
            "the default dictionary license is missing: {}",
            licenses.display()
        ));
    }
    yivacy_host::files::write_atomic(&stamp_path, report.manifest.source_digest.as_bytes())
        .map_err(|error| format!("could not write {}: {error}", stamp_path.display()))?;
    Ok(())
}

fn write_default_runtime_config(root: &Path) -> Result<(), String> {
    let path = root.join(DEFAULT_RUNTIME_CONFIG_SOURCE);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
    }
    let config = yivacy_host::RuntimeConfig::default();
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
    REQUIRED_FILES
        .into_iter()
        .map(|name| {
            let (part, source) = match name {
                "yivacy-server.exe" => ("server", engine_target.join(name)),
                DEFAULT_DICTIONARY_SOURCE_PATH => ("dictionary", PathBuf::from(name)),
                DEFAULT_DICTIONARY_LICENSES_PATH => ("dictionary-license", PathBuf::from(name)),
                "yivacy_tsf.dll" => ("tsf", target.join(name)),
                "yivacy-ui.exe" => (
                    "ui",
                    Path::new(FRONTEND_DIR)
                        .join("src-tauri")
                        .join(&target)
                        .join(name),
                ),
                "yivacy.exe" => ("tool", target.join(name)),
                DEFAULT_RUNTIME_CONFIG_NAME => {
                    ("config", PathBuf::from(DEFAULT_RUNTIME_CONFIG_SOURCE))
                }
                _ => ("asset", PathBuf::from(name)),
            };
            Artifact { part, name, source }
        })
        .collect()
}

/// One manifest row for a staged file.
struct ArtifactEntry {
    part: String,
    file: PackageFile,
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
        "product": PRODUCT_NAME,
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
                "path": entry.file.path,
                "bytes": entry.file.bytes,
                "sha256": entry.file.sha256,
            }))
            .collect::<Vec<_>>(),
    })
}

/// Formats epoch milliseconds as `YYYY-MM-DDTHH:MM:SSZ` for the manifest.
fn utc_timestamp(epoch_ms: u64) -> String {
    i64::try_from(epoch_ms)
        .ok()
        .and_then(chrono::DateTime::from_timestamp_millis)
        .unwrap_or_default()
        .format("%Y-%m-%dT%H:%M:%SZ")
        .to_string()
}

fn sha256_file(path: &Path) -> Result<String, String> {
    yivacy_host::files::sha256_file(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))
}

fn git_state(root: &Path) -> (Option<String>, bool) {
    let head = super::git(root, &["rev-parse", "--short", "HEAD"])
        .ok()
        .filter(|head| !head.is_empty());
    // Without a readable git state the tree is treated as dirty, which is the
    // conservative outcome for the packaged provenance.
    let dirty = super::git(root, &["status", "--porcelain"])
        .map(|status| !status.is_empty())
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
    crate::tests::yivacy_tests!(package);
}
