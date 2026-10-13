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
            check_boundaries_inner(&root)?;
            run_cargo(
                &root,
                &["check", "--workspace", "--all-targets", "--locked", "--offline"],
            )
        }
        [command] if command == "check-boundaries" => {
            check_boundaries_inner(&root)?;
            println!("dependency boundaries hold: the server links yivacy-engine and yivacy-ipc, and engine crates stay platform-neutral");
            Ok(0)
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
        [command] if command == "package" => package(&root, false),
        [command, flag] if command == "package" && flag == "--debug" => package(&root, true),
        [] => Err("expected task name: check, check-boundaries, package [--debug], test-core [--golden], build-pack, tsf-harness, build-win, register --dev, unregister --dev, benchmark".to_owned()),
        [unknown, ..] => Err(format!("unsupported task: {unknown}")),
    }
}

/// Folder that holds the built product. It is also the single runtime location:
/// the registered bridge DLL, the server process, and the window all run from
/// here, so the registered path never depends on a cargo target directory.
const ARTIFACTS_DIR: &str = "artifacts";
/// Frontend root (Tauri project plus Vite sources).
const FRONTEND_DIR: &str = "src/ui";
/// Frontend manifest checked by the dependency boundary guard.
const FRONTEND_MANIFEST: &str = "src/ui/src-tauri/Cargo.toml";
/// Windows engine server manifest: the engine and IPC facades only.
const SERVER_MANIFEST: &str = "src/server/Cargo.toml";
/// Engine facade manifest: portable runtime and host-facing components.
const CORE_MANIFEST: &str = "src/engine/Cargo.toml";
/// Versioned register/install/run script copied into the packaged folder.
const INSTALL_SCRIPT_TEMPLATE: &str = "tools/packaging/install.ps1";
/// Name the install script gets inside the packaged folder.
const INSTALL_SCRIPT_NAME: &str = "install.ps1";
const UNINSTALL_SCRIPT_TEMPLATE: &str = "tools/packaging/uninstall.ps1";
const UNINSTALL_SCRIPT_NAME: &str = "uninstall.ps1";
/// Contract sources that declare one protocol version per channel.
const IPC_CHANNEL_SOURCES: &[(&str, &str)] = &[
    ("candidate", "src/shared/ipc/src/candidate.rs"),
    ("engine", "src/shared/ipc/src/engine.rs"),
    ("ui", "src/shared/ipc/src/ui.rs"),
];

/// One built file copied into [`ARTIFACTS_DIR`].
struct Artifact {
    part: &'static str,
    name: &'static str,
    source: Vec<String>,
}

/// Builds every part and stages the product into one folder.
///
/// The frontend is always built for production (`custom-protocol`), so the
/// staged window embeds its page and never needs the Vite dev server.
fn package(root: &Path, debug: bool) -> Result<i32, String> {
    if !cfg!(windows) {
        return Err(
            "packaging builds the Windows TSF bridge and the WebView2 window; run it on Windows"
                .to_owned(),
        );
    }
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
    let mut server_args = backend_args.clone();
    server_args.extend(["-p", "yivacy-server", "-p", "yivacy-cli"]);
    let code = run_cargo(root, &server_args)?;
    if code != 0 {
        return Ok(code);
    }
    let mut bridge_args = backend_args.clone();
    bridge_args.extend(["-p", "yivacy-tsf"]);
    let code = run_cargo(root, &bridge_args)?;
    if code != 0 {
        return Ok(code);
    }

    // The window embeds `src/ui/dist`, so the page bundle has to exist first.
    // Windows resolves `npm` through `npm.cmd`, which `Command` does not search.
    let code = run_in(&frontend, "npm.cmd", &["run", "build"]).map_err(|error| {
        format!("{error}; install Node.js so `npm run build` works in {FRONTEND_DIR}/")
    })?;
    if code != 0 {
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
    let code = run_cargo(root, &window_args)?;
    if code != 0 {
        return Ok(code);
    }

    let artifacts = packaged_artifacts(profile);

    let output_dir = root.join(ARTIFACTS_DIR);
    std::fs::create_dir_all(&output_dir)
        .map_err(|error| format!("could not create {ARTIFACTS_DIR}/: {error}"))?;
    for stale_name in ["logo.ico", "yivacy-zh.ico", "yivacy-en.ico"] {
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

    let protocols = IPC_CHANNEL_SOURCES
        .iter()
        .map(|(channel, source)| {
            Ok((
                (*channel).to_owned(),
                protocol_version(root, channel, source)?,
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let manifest = manifest_value(
        profile,
        built_ms,
        &built_utc,
        &protocols,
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
    profile: &str,
    built_ms: u64,
    built_utc: &str,
    protocols: &[(String, u16)],
    entries: &[ArtifactEntry],
    git_head: Option<&str>,
    git_dirty: bool,
) -> serde_json::Value {
    serde_json::json!({
        "product": "Yivacy IME",
        "profile": profile,
        "built_ms": built_ms,
        "built_utc": built_utc,
        "git_head": git_head,
        "git_dirty": git_dirty,
        "protocols": protocols
            .iter()
            .map(|(channel, version)| (channel.clone(), serde_json::Value::from(*version)))
            .collect::<serde_json::Map<String, serde_json::Value>>(),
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

/// Reads one channel's wire version from the contract source.
///
/// Recording the constants instead of restating them keeps the manifest honest:
/// a renamed or removed constant fails packaging instead of drifting silently.
fn protocol_version(root: &Path, channel: &str, source: &str) -> Result<u16, String> {
    let path = root.join(source);
    let text = std::fs::read_to_string(&path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    let constant = format!(
        "pub const {}_PROTOCOL_VERSION: u16 =",
        channel.to_uppercase()
    );
    for line in text.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix(&constant) {
            let digits: String = rest
                .trim_start()
                .chars()
                .take_while(char::is_ascii_digit)
                .collect();
            return digits
                .parse()
                .map_err(|_| format!("{source}: could not parse the {channel} protocol version"));
        }
    }
    Err(format!(
        "{source}: no `pub const {}_PROTOCOL_VERSION` declaration",
        channel.to_uppercase()
    ))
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

/// Engine crates that must never enter the TSF bridge binary.
///
/// The bridge is loaded by ctfmon and by every TSF host process, so linking an
/// engine crate — the facade or any crate it composes — would force a host
/// restart for every backend change.
const BRIDGE_FORBIDDEN: &[&str] = &[
    "yivacy-runtime",
    "yivacy-types",
    "yivacy-data",
    "yivacy-ffi",
    "yivacy-dict",
    "yivacy-model",
    "yivacy-pack",
    "yivacy-input",
    "yivacy-profile",
    "yivacy-user",
    "yivacy-compile",
    "yivacy-engine",
    "yivacy-server",
    "yivacy-harness",
];

/// Bridge crates that must never enter the engine server.
const SERVER_FORBIDDEN: &[&str] = &["yivacy-tsf", "yivacy-harness"];

/// Crates the engine server links directly: its engine and IPC facades.
const SERVER_ALLOWED: &[&str] = &["yivacy-engine", "yivacy-ipc"];

/// Portable crates the engine facade exposes to its hosts.
const CORE_ALLOWED: &[&str] = &[
    "yivacy-data",
    "yivacy-dict",
    "yivacy-model",
    "yivacy-pack",
    "yivacy-runtime",
    "yivacy-types",
    "yivacy-user",
];

/// Verifies the dependency seams before anything is built.
fn check_boundaries_inner(root: &Path) -> Result<(), String> {
    let bridge = dependency_tree(root, "yivacy-tsf")?;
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

    let server = dependency_tree(root, "yivacy-server")?;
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

    // The engine facade is the library, so it carries no platform-specific part.
    let library_manifest = read_manifest(root, CORE_MANIFEST)?;
    if let Some(section) =
        manifest_sections(&library_manifest).find(|section| section.starts_with("target."))
    {
        return Err(format!(
            "the engine facade must stay platform-neutral; remove [{section}] from {CORE_MANIFEST}"
        ));
    }
    check_manifest_dependencies(&library_manifest, CORE_ALLOWED, "the engine facade")?;
    check_engine_platform_neutral(root)?;

    // The window is a second front end, so it reaches the engine through the
    // facade and the wire contract and never through an inner engine crate.
    // Its manifest also carries non-yivacy dependencies, so only the `yivacy-`
    // entries can be checked against the allowlist here.
    let frontend = std::fs::read_to_string(root.join(FRONTEND_MANIFEST))
        .map_err(|error| format!("could not read the candidate window manifest: {error}"))?;
    const FRONTEND_ALLOWED: &[&str] =
        &["yivacy-data", "yivacy-ipc", "yivacy-pack", "yivacy-winpipe"];
    for line in frontend.lines() {
        let line = line.trim();
        if line.starts_with('#') {
            continue;
        }
        if let Some((name, _)) = line.split_once('=') {
            let name = name.trim();
            if name.starts_with("yivacy-") && !FRONTEND_ALLOWED.contains(&name) {
                return Err(format!(
                    "the candidate window may only depend on yivacy-ipc, yivacy-data, and yivacy-pack, found {name}"
                ));
            }
        }
    }
    Ok(())
}

fn check_engine_platform_neutral(root: &Path) -> Result<(), String> {
    let engine_root = root.join("src/engine");
    let mut pending = vec![engine_root.clone()];
    while let Some(directory) = pending.pop() {
        let entries = std::fs::read_dir(&directory)
            .map_err(|error| format!("could not read {}: {error}", directory.display()))?;
        for entry in entries {
            let entry = entry.map_err(|error| format!("could not read engine entry: {error}"))?;
            let path = entry.path();
            if path.is_dir() {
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
        if !section.ends_with("dependencies") {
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

fn dependency_tree(root: &Path, package: &str) -> Result<Vec<String>, String> {
    let output = Command::new("cargo")
        .args([
            "tree",
            "--locked",
            "--offline",
            "--prefix",
            "none",
            "-e",
            "normal",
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
    let status = Command::new("cargo")
        .args(arguments)
        .current_dir(root)
        .status()
        .map_err(|error| format!("could not start cargo: {error}"))?;
    Ok(status.code().unwrap_or(1))
}

fn run_in(directory: &Path, program: &str, arguments: &[&str]) -> Result<i32, String> {
    let status = Command::new(program)
        .args(arguments)
        .current_dir(directory)
        .status()
        .map_err(|error| format!("could not start {program}: {error}"))?;
    Ok(status.code().unwrap_or(1))
}

#[cfg(test)]
mod tests;
