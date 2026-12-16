mod boundaries;
mod key_codes;
mod licenses;
mod package;
mod release;
mod versions;

#[cfg(test)]
mod tests;

use boundaries::check_boundaries_inner;
use package::package;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// Application workspace manifest.
const APP_MANIFEST: &str = "Cargo.toml";
/// Independent engine workspace manifest.
const ENGINE_MANIFEST: &str = "packages/engine/Cargo.toml";
/// Default output directory for the independent engine workspace.
const ENGINE_TARGET_DIR: &str = "packages/engine/target";
/// Frontend manifest checked by the dependency boundary guard.
const FRONTEND_MANIFEST: &str = "packages/ui/src-tauri/Cargo.toml";
const FRONTEND_DIR: &str = "packages/ui";
const FRONTEND_LOCK_MARKER: &str = "packages/ui/node_modules/.package-lock.json";
const FRONTEND_DEPS_STAMP: &str = "packages/ui/node_modules/.yivacy-deps-stamp.sha256";
/// 32-bit Windows target triple for the WOW64 TSF bridge DLL.
const X86_WINDOWS_TARGET: &str = "i686-pc-windows-msvc";
/// Workspaces driven together by `run_workspace_cargo`. The window is its own
/// workspace with its own feature set, so `check_workspace` runs it separately.
const WORKSPACE_MANIFESTS: &[&str] = &[APP_MANIFEST, ENGINE_MANIFEST];

type BranchTask<'a> = Box<dyn FnOnce() -> Result<i32, String> + Send + 'a>;

fn main() -> ExitCode {
    match run(std::env::args().skip(1).collect()) {
        Ok(code) => ExitCode::from(code as u8),
        Err(message) => {
            eprintln!("xtask: {message}");
            ExitCode::from(2)
        }
    }
}

fn run(args: Vec<String>) -> Result<i32, String> {
    let root = workspace_root()?;
    match args.as_slice() {
        [command] if command == "default-config" => {
            let config = serde_json::to_string(&yivacy_host::RuntimeConfig::default())
                .map_err(|error| format!("could not serialize default configuration: {error}"))?;
            println!("{config}");
            Ok(0)
        }
        [command] if command == "check" => check_workspace(&root),
        [command] if command == "licenses" => {
            licenses::run(&root, false)?;
            Ok(0)
        }
        [command, flag] if command == "licenses" && flag == "--check" => {
            licenses::run(&root, true)?;
            Ok(0)
        }
        [command] if command == "key-codes" => {
            key_codes::run(&root, false)?;
            Ok(0)
        }
        [command, flag] if command == "key-codes" && flag == "--check" => {
            key_codes::run(&root, true)?;
            Ok(0)
        }
        [command] if command == "check-boundaries" => {
            check_boundaries_inner(&root)?;
            println!("dependency boundaries hold: hosts share yivacy-host, source modules stay inside their crates, and the engine stays platform-neutral");
            Ok(0)
        }
        [command] if command == "test-core" => {
            run_workspace_cargo(&root, &["test", "--workspace", "--locked", "--offline"])
        }
        [command, flag] if command == "test-core" && flag == "--golden" => run_cargo(
            &root,
            &[
                "test",
                "--offline",
                "--package",
                "yivacy-harness",
                "golden_fixture_matches_final_snapshot_contract",
            ],
        ),
        [command, rest @ ..] if command == "build-dictionary" => build_dictionary(&root, rest),
        [command] if command == "build-win" => {
            let code = run_cargo(&root, &[
                "build",
                "--offline",
                "--target",
                "x86_64-pc-windows-msvc",
                "-p",
                "yivacy-tsf",
            ])?;
            if code != 0 {
                return Ok(code);
            }
            run_cargo(&root, &[
                "build",
                "--offline",
                "--target",
                X86_WINDOWS_TARGET,
                "-p",
                "yivacy-tsf",
            ])
        }
        [command, dev_flag] if command == "register" && dev_flag == "--dev" => {
            ensure_windows("TSF registration")?;
            let code = run_cargo(&root, &["build", "--offline", "-p", "yivacy-tsf"])?;
            if code != 0 {
                return Ok(code);
            }
            let code = run_cargo(&root, &[
                "build",
                "--offline",
                "--target",
                X86_WINDOWS_TARGET,
                "-p",
                "yivacy-tsf",
            ])?;
            if code != 0 {
                return Ok(code);
            }
            let dll_path = root.join("target").join("debug").join("yivacy_tsf.dll");
            let dll_x86_path = root
                .join("target")
                .join(X86_WINDOWS_TARGET)
                .join("debug")
                .join("yivacy_tsf.dll");
            let dll_arg = dll_path.to_string_lossy().into_owned();
            let dll_x86_arg = dll_x86_path.to_string_lossy().into_owned();
            run_cargo(&root, &[
                "run",
                "--offline",
                "--package",
                "yivacy-cli",
                "--",
                "tsf",
                "register",
                &dll_arg,
                "--dll-x86",
                &dll_x86_arg,
            ])
        }
        [command, dev_flag] if command == "unregister" && dev_flag == "--dev" => {
            ensure_windows("TSF unregistration")?;
            run_cargo(&root, &[
                "run",
                "--offline",
                "--package",
                "yivacy-cli",
                "--",
                "tsf",
                "unregister",
            ])
        }
        [command, flag, sizes] if command == "benchmark" && flag == "--sizes" => {
            run_cargo(&root, &[
                "run",
                "--offline",
                "--package",
                "yivacy-cli",
                "--",
                "benchmark",
                "--sizes",
                sizes,
            ])
        }
        [command] if command == "setup-frontend" => install_frontend_dependencies(&root),
        [command] if command == "package" => package(&root, false),
        [command, flag] if command == "package" && flag == "--debug" => package(&root, true),
        [command] if command == "installer" => package::installer(&root),
        [command, rest @ ..] if command == "version" => versions::run(&root, rest),
        [command] if command == "verify" => release::verify(&root),
        [command, group] if command == "release" => release::release(&root, versions::Group::parse(group)?),
        [] => Err("expected task name: default-config, key-codes [--check], licenses [--check], version [show|check|<engine|app|both> <patch|minor|major>|set <engine|app> <x.x.x>], verify, release <engine|app|both>, check, check-boundaries, setup-frontend, package [--debug], installer, test-core [--golden], build-dictionary [--source <dir|file> --out <file>], build-win, register --dev, unregister --dev, benchmark".to_owned()),
        [unknown, ..] => Err(format!("unsupported task: {unknown}")),
    }
}

/// Compiles a dictionary image from one source file or a source directory.
///
/// `cargo xtask build-dictionary` builds `tests/fixtures/dictionary.dict.yaml`
/// into `build/base.bin`. The explicit form compiles a merged directory of
/// `*.dict.yaml` sources, for example
/// `--source "<dictionary-source-dir>" --out build/dictionary.bin`.
fn build_dictionary(root: &Path, args: &[String]) -> Result<i32, String> {
    let (source, out) = match args {
        [] => (
            PathBuf::from("tests/fixtures/dictionary.dict.yaml"),
            PathBuf::from("build").join("base.bin"),
        ),
        [flag, source, out_flag, out] if flag == "--source" && out_flag == "--out" => {
            (PathBuf::from(source), PathBuf::from(out))
        }
        _ => return Err("usage: build-dictionary [--source <dir|file> --out <file>]".to_owned()),
    };
    let source = root.join(source);
    let out = root.join(out);
    let report = if source.is_dir() {
        yivacy_host::files::build_dictionary_directory(&source).map_err(|error| match error {
            yivacy_host::files::DictionaryBuildError::Read(error) => {
                format!("failed to read dictionary sources: {error}")
            }
            yivacy_host::files::DictionaryBuildError::Build(code) => {
                format!(
                    "dictionary build failed (error {code}): {}",
                    source.display()
                )
            }
        })?
    } else {
        let name = source
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or_else(|| format!("invalid source filename: {}", source.display()))?;
        let bytes = std::fs::read(&source)
            .map_err(|error| format!("failed to read {}: {error}", source.display()))?;
        yivacy_rime_import::build_source(name, &bytes).map_err(|error| {
            format!(
                "dictionary build failed (error {}): {}",
                error.code().as_u32(),
                source.display()
            )
        })?
    };
    if let Some(diagnostic) = report
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.severity == yivacy_rime_import::DiagnosticSeverity::Error)
    {
        return Err(format!(
            "dictionary build failed at {}:{}: {}",
            diagnostic.file, diagnostic.line, diagnostic.message
        ));
    }
    yivacy_host::files::write_atomic(&out, report.dictionary.to_image_bytes())
        .map_err(|error| format!("could not write {}: {error}", out.display()))?;
    println!(
        "wrote {} ({} rows from {})",
        out.display(),
        report.manifest.total_rows,
        source.display()
    );
    Ok(0)
}

/// Validates version ownership, key code constants, and crate boundaries before building.
fn preflight_checks(root: &Path) -> Result<versions::Versions, String> {
    let versions = versions::check(root)?;
    key_codes::run(root, true)?;
    licenses::run(root, true)?;
    check_boundaries_inner(root)?;
    Ok(versions)
}

fn npm_command() -> &'static str {
    if cfg!(windows) {
        "npm.cmd"
    } else {
        "npm"
    }
}

fn parallel_jobs(branch_count: usize) -> Result<String, String> {
    let parallelism = std::thread::available_parallelism()
        .map_err(|error| format!("could not determine Cargo build parallelism: {error}"))?
        .get();
    Ok((parallelism / branch_count.max(1)).max(1).to_string())
}

/// Runs independent command branches concurrently and waits for every branch to finish.
fn run_parallel_branches(branches: Vec<BranchTask<'_>>) -> Result<i32, String> {
    let mut branches = branches.into_iter();
    let Some(current) = branches.next() else {
        return Ok(0);
    };
    std::thread::scope(|scope| {
        let handles: Vec<_> = branches.map(|branch| scope.spawn(branch)).collect();
        let first_result = current();
        let mut results = Vec::with_capacity(1 + handles.len());
        results.push(first_result);
        for handle in handles {
            results.push(handle.join().expect("xtask worker thread panicked"));
        }
        for result in results {
            let code = result?;
            if code != 0 {
                return Ok(code);
            }
        }
        Ok(0)
    })
}

fn check_rust_workspace(
    root: &Path,
    manifest: &str,
    workspace_scope: bool,
    jobs: &str,
) -> Result<i32, String> {
    let fmt_args = if workspace_scope {
        &["fmt", "--all", "--", "--check"][..]
    } else {
        &["fmt", "--", "--check"][..]
    };
    let code = run_cargo_for_manifest(root, manifest, fmt_args)?;
    if code != 0 {
        return Ok(code);
    }
    let mut clippy_args = vec!["clippy"];
    if workspace_scope {
        clippy_args.push("--workspace");
    }
    clippy_args.extend(["--all-targets", "--locked", "--offline", "--jobs", jobs]);
    run_cargo_for_manifest(root, manifest, &clippy_args)
}

fn check_workspace(root: &Path) -> Result<i32, String> {
    preflight_checks(root)?;
    let jobs = parallel_jobs(3)?;
    // Clippy subsumes `cargo check`, so all three workspace lint tables run here.
    // The window uses default features here so `check` does not require a frontend `dist/` build.
    run_parallel_branches(vec![
        Box::new(|| check_rust_workspace(root, APP_MANIFEST, true, &jobs)),
        Box::new(|| check_rust_workspace(root, ENGINE_MANIFEST, true, &jobs)),
        Box::new(|| check_rust_workspace(root, FRONTEND_MANIFEST, false, &jobs)),
    ])
}

fn run_cargo_for_manifest(root: &Path, manifest: &str, arguments: &[&str]) -> Result<i32, String> {
    let mut cargo_arguments = vec![arguments[0], "--manifest-path", manifest];
    cargo_arguments.extend_from_slice(&arguments[1..]);
    run_cargo(root, &cargo_arguments)
}

fn run_workspace_cargo(root: &Path, arguments: &[&str]) -> Result<i32, String> {
    for manifest in WORKSPACE_MANIFESTS {
        let code = run_cargo_for_manifest(root, manifest, arguments)?;
        if code != 0 {
            return Ok(code);
        }
    }
    Ok(0)
}

fn ensure_windows(task: &str) -> Result<(), String> {
    if cfg!(windows) {
        Ok(())
    } else {
        Err(format!("{task} requires a Windows host"))
    }
}

fn workspace_root() -> Result<PathBuf, String> {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest
        .ancestors()
        .find(|candidate| {
            candidate.join("Cargo.toml").is_file() && candidate.join("AGENTS.md").is_file()
        })
        .map(Path::to_path_buf)
        .ok_or_else(|| "could not locate repository root".to_owned())
}

fn run_cargo(root: &Path, arguments: &[&str]) -> Result<i32, String> {
    run_in(root, "cargo", arguments)
}

fn git(root: &Path, arguments: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .args(arguments)
        .current_dir(root)
        .output()
        .map_err(|error| format!("could not start git: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn read_normalized_json(path: &Path, strip_root_package_version: bool) -> Result<Vec<u8>, String> {
    let contents = std::fs::read(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    let mut document: serde_json::Value = serde_json::from_slice(&contents)
        .map_err(|error| format!("could not parse {}: {error}", path.display()))?;
    if let Some(object) = document.as_object_mut() {
        object.remove("version");
        if strip_root_package_version {
            if let Some(root_package) = object
                .get_mut("packages")
                .and_then(|packages| packages.get_mut(""))
                .and_then(serde_json::Value::as_object_mut)
            {
                root_package.remove("version");
            }
        }
    }
    serde_json::to_vec(&document)
        .map_err(|error| format!("could not normalize {}: {error}", path.display()))
}

fn frontend_dependency_digest(root: &Path) -> Result<String, String> {
    let frontend = root.join(FRONTEND_DIR);
    let manifest = read_normalized_json(&frontend.join("package.json"), false)?;
    let lockfile = read_normalized_json(&frontend.join("package-lock.json"), true)?;
    let mut payload = Vec::with_capacity(manifest.len() + lockfile.len() + 32);
    payload.extend_from_slice(b"package.json\n");
    payload.extend_from_slice(&manifest);
    payload.extend_from_slice(b"\npackage-lock.json\n");
    payload.extend_from_slice(&lockfile);
    Ok(yivacy_host::files::sha256_bytes(&payload))
}

fn frontend_dependencies_current(root: &Path, expected_digest: &str) -> bool {
    if !root.join(FRONTEND_LOCK_MARKER).is_file() {
        return false;
    }
    std::fs::read_to_string(root.join(FRONTEND_DEPS_STAMP))
        .ok()
        .is_some_and(|recorded| recorded.trim() == expected_digest)
}

fn install_frontend_dependencies_with_digest(root: &Path, digest: &str) -> Result<i32, String> {
    let code = run_in(
        &root.join(FRONTEND_DIR),
        npm_command(),
        &["ci", "--no-audit", "--no-fund"],
    )?;
    if code == 0 {
        yivacy_host::files::write_atomic(&root.join(FRONTEND_DEPS_STAMP), digest.as_bytes())
            .map_err(|error| {
                format!(
                    "could not write {}: {error}",
                    root.join(FRONTEND_DEPS_STAMP).display()
                )
            })?;
    }
    Ok(code)
}

fn ensure_frontend_dependencies(root: &Path) -> Result<i32, String> {
    let digest = frontend_dependency_digest(root)?;
    if frontend_dependencies_current(root, &digest) {
        println!("frontend dependencies are up to date; skipping npm ci");
        return Ok(0);
    }
    install_frontend_dependencies_with_digest(root, &digest)
}

fn install_frontend_dependencies(root: &Path) -> Result<i32, String> {
    let digest = frontend_dependency_digest(root)?;
    install_frontend_dependencies_with_digest(root, &digest)
}

fn run_in(directory: &Path, program: &str, arguments: &[&str]) -> Result<i32, String> {
    let status = Command::new(program)
        .args(arguments)
        .current_dir(directory)
        .status()
        .map_err(|error| format!("could not start {program}: {error}"))?;
    Ok(status.code().unwrap_or(1))
}
