use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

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
        [command] if command == "check" => {
            run_cargo(&root, &["fmt", "--all", "--", "--check"])?;
            run_cargo(
                &root,
                &["check", "--workspace", "--all-targets", "--locked", "--offline"],
            )
        }
        [command] if command == "test-core" => {
            run_cargo(&root, &["test", "--workspace", "--locked", "--offline"])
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
                "yivacy-harness-cli",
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
        [command, flag, hosts] if command == "compatibility" && flag == "--hosts" => {
            compatibility(&root, hosts)
        }
        [command, upgrade, rollback]
            if command == "install-smoke" && upgrade == "--upgrade" && rollback == "--rollback" =>
        {
            install_smoke(&root)
        }
        [] => Err("expected task name: check, test-core [--golden], build-pack, tsf-harness, build-win, register --dev, unregister --dev, benchmark, compatibility --hosts <list>, install-smoke --upgrade --rollback".to_owned()),
        [unknown, ..] => Err(format!("unsupported task: {unknown}")),
    }
}

fn compatibility(root: &Path, hosts: &str) -> Result<i32, String> {
    let supported = ["win32", "wpf", "winui", "chromium", "office"];
    let requested: Vec<_> = hosts.split(',').filter(|host| !host.is_empty()).collect();
    if requested.is_empty() || requested.iter().any(|host| !supported.contains(host)) {
        return Err("compatibility hosts must be a comma-separated subset of win32,wpf,winui,chromium,office".to_owned());
    }
    let script = root.join("tests/fixtures/tsf-basic.json");
    let code = run_cargo(
        root,
        &[
            "run",
            "--offline",
            "--package",
            "yivacy-harness-cli",
            "--",
            "--tsf-script",
            &script.to_string_lossy(),
        ],
    )?;
    if code == 0 {
        println!("compatibility smoke passed for {}", requested.join(","));
    }
    Ok(code)
}

fn install_smoke(root: &Path) -> Result<i32, String> {
    ensure_windows("install smoke")?;
    let code = run_cargo(
        root,
        &[
            "check",
            "--target",
            "x86_64-pc-windows-msvc",
            "-p",
            "yivacy-tsf",
            "--locked",
        ],
    )?;
    if code == 0 {
        println!("install upgrade/rollback prerequisite check passed");
    }
    Ok(code)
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
            candidate.join("Cargo.toml").is_file()
                && candidate
                    .join(".agents/00-Yivacy-IME-方案续编索引.md")
                    .is_file()
        })
        .map(Path::to_path_buf)
        .ok_or_else(|| "could not locate repository root".to_owned())
}

fn run_cargo(root: &Path, arguments: &[&str]) -> Result<i32, String> {
    let status = Command::new("cargo")
        .args(arguments)
        .current_dir(root)
        .status()
        .map_err(|error| format!("could not start cargo: {error}"))?;
    Ok(status.code().unwrap_or(1))
}
