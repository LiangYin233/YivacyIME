use super::versions::{self, Group};
use super::{
    check_workspace, install_frontend_dependencies, package, run_cargo, run_in,
    run_workspace_cargo, FRONTEND_DIR, FRONTEND_MANIFEST,
};
use std::path::Path;
use std::process::Command;

/// Runs the repository's complete local checks before packaging a release.
pub(super) fn verify(root: &Path) -> Result<i32, String> {
    let code = check_workspace(root)?;
    if code != 0 {
        return Ok(code);
    }
    let code = run_workspace_cargo(
        root,
        &[
            "clippy",
            "--workspace",
            "--all-targets",
            "--locked",
            "--offline",
        ],
    )?;
    if code != 0 {
        return Ok(code);
    }
    let code = run_workspace_cargo(root, &["test", "--workspace", "--locked", "--offline"])?;
    if code != 0 {
        return Ok(code);
    }
    for script in ["tests/fixtures/empty.json", "tests/fixtures/basic.json"] {
        let code = run_cargo(
            root,
            &[
                "run",
                "--locked",
                "--offline",
                "-p",
                "yivacy-harness",
                "--",
                "--script",
                script,
            ],
        )?;
        if code != 0 {
            return Ok(code);
        }
    }
    let npm = if cfg!(windows) { "npm.cmd" } else { "npm" };
    let code = install_frontend_dependencies(root)?;
    if code != 0 {
        return Ok(code);
    }
    for task in ["typecheck", "test", "build"] {
        let code = run_in(&root.join(FRONTEND_DIR), npm, &["run", task])?;
        if code != 0 {
            return Ok(code);
        }
    }
    for arguments in [
        &["fmt", "--manifest-path", FRONTEND_MANIFEST, "--", "--check"][..],
        &[
            "clippy",
            "--manifest-path",
            FRONTEND_MANIFEST,
            "--all-targets",
            "--features",
            "custom-protocol",
            "--locked",
            "--offline",
        ],
        &[
            "test",
            "--manifest-path",
            FRONTEND_MANIFEST,
            "--features",
            "custom-protocol",
            "--locked",
            "--offline",
        ],
    ] {
        let code = run_cargo(root, arguments)?;
        if code != 0 {
            return Ok(code);
        }
    }
    if cfg!(windows) {
        return run_in(
            root,
            "powershell.exe",
            &[
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
                "tools/packaging/tests.ps1",
            ],
        );
    }
    Ok(0)
}

pub(super) fn release(root: &Path, group: Group) -> Result<i32, String> {
    super::ensure_windows("release packaging")?;
    let tags = release_tags(root, group)?;
    let code = verify(root)?;
    if code != 0 {
        return Ok(code);
    }
    // Verification already installed the locked frontend dependencies.
    let code = package(root, false, false)?;
    if code != 0 {
        return Ok(code);
    }
    for tag in &tags {
        git(root, &["tag", "-a", tag, "-m", &format!("Release {tag}")])?;
        println!("created local tag {tag}");
    }
    println!("release staged in artifacts/; ENGINE and APP versions are recorded in manifest.json");
    Ok(0)
}

fn release_tags(root: &Path, group: Group) -> Result<Vec<String>, String> {
    let versions = versions::check(root)?;
    if !git(root, &["status", "--porcelain"])?.is_empty() {
        return Err("commit the release changes before running `cargo xtask release`".to_owned());
    }
    let tags = group.tags(&versions);
    for tag in &tags {
        if !git(root, &["tag", "--list", tag])?.is_empty() {
            return Err(format!(
                "tag {tag} already exists; bump that version before releasing"
            ));
        }
    }
    Ok(tags)
}

fn git(root: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .args(args)
        .current_dir(root)
        .output()
        .map_err(|error| format!("could not start git: {error}"))?;
    if !output.status.success() {
        return Err(String::from_utf8_lossy(&output.stderr).trim().to_owned());
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    tests!(release);
}
