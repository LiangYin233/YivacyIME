mod boundaries;
mod package;
mod release;
mod versions;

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
/// Cargo workspaces covered by repository-wide Rust checks.
const WORKSPACE_MANIFESTS: &[&str] = &[APP_MANIFEST, ENGINE_MANIFEST];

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
        [command, rest @ ..] if command == "tsf-harness" => {
            let (flag, script) = if let Some(script) = argument_value(rest, "--tsf-script") {
                ("--tsf-script", script)
            } else {
                (
                    "--script",
                    argument_value(rest, "--script")
                        .unwrap_or_else(|| "tests/fixtures/empty.json".to_owned()),
                )
            };
            run_cargo(&root, &[
                "run",
                "--offline",
                "--package",
                "yivacy-harness",
                "--",
                flag,
                &script,
            ])
        }
        [command] if command == "build-pack" => {
            let input = "tests/fixtures/dictionary.jsonl";
            let output = root.join("build").join("base.yvp");
            std::fs::create_dir_all(output.parent().expect("build path has parent"))
                .map_err(|error| format!("could not create build directory: {error}"))?;
            run_cargo(&root, &[
                "run",
                "--offline",
                "--package",
                "yivacy-cli",
                "--",
                "dict",
                "import-jsonl",
                input,
                &output.to_string_lossy(),
            ])
        }
        [command] if command == "build-win" => {
            run_cargo(&root, &[
                "build",
                "--offline",
                "--target",
                "x86_64-pc-windows-msvc",
                "-p",
                "yivacy-tsf",
            ])
        }
        [command, dev_flag] if command == "register" && dev_flag == "--dev" => {
            ensure_windows("TSF registration")?;
            run_cargo(&root, &[
                "run",
                "--offline",
                "--package",
                "yivacy-cli",
                "--",
                "tsf",
                "register",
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
        [command, rest @ ..] if command == "version" => versions::run(&root, rest),
        [command] if command == "verify" => release::verify(&root),
        [command, group] if command == "release" => release::release(&root, versions::Group::parse(group)?),
        [] => Err("expected task name: default-config, version [show|check|<engine|app|both> <patch|minor|major>], verify, release <engine|app|both>, check, check-boundaries, setup-frontend, package [--debug], test-core [--golden], build-pack, tsf-harness, build-win, register --dev, unregister --dev, benchmark".to_owned()),
        [unknown, ..] => Err(format!("unsupported task: {unknown}")),
    }
}

fn check_workspace(root: &Path) -> Result<i32, String> {
    versions::check(root)?;
    check_boundaries_inner(root)?;
    let code = run_workspace_cargo(root, &["fmt", "--all", "--", "--check"])?;
    if code != 0 {
        return Ok(code);
    }
    run_workspace_cargo(
        root,
        &[
            "check",
            "--workspace",
            "--all-targets",
            "--locked",
            "--offline",
        ],
    )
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

fn argument_value(args: &[String], key: &str) -> Option<String> {
    args.windows(2)
        .find(|pair| pair[0] == key)
        .map(|pair| pair[1].clone())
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

fn install_frontend_dependencies(root: &Path) -> Result<i32, String> {
    let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
    run_in(
        &root.join(FRONTEND_DIR),
        npm,
        &["ci", "--no-audit", "--no-fund"],
    )
}

fn run_in(directory: &Path, program: &str, arguments: &[&str]) -> Result<i32, String> {
    let status = Command::new(program)
        .args(arguments)
        .current_dir(directory)
        .status()
        .map_err(|error| format!("could not start {program}: {error}"))?;
    Ok(status.code().unwrap_or(1))
}
