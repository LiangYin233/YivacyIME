use super::versions::{self, Group};
use super::{
    check_rust_workspace, ensure_frontend_dependencies, git, npm_command, package, parallel_jobs,
    preflight_checks, run_cargo, run_cargo_for_manifest, run_in, run_parallel_branches,
    APP_MANIFEST, ENGINE_MANIFEST, FRONTEND_DIR, FRONTEND_MANIFEST,
};
use std::path::Path;

/// Runs the repository's complete local checks before packaging a release.
pub(super) fn verify(root: &Path) -> Result<i32, String> {
    preflight_checks(root)?;
    verify_checked(root)
}

fn verify_checked(root: &Path) -> Result<i32, String> {
    let jobs = parallel_jobs(3)?;
    run_parallel_branches(vec![
        Box::new(|| verify_workspace(root, ENGINE_MANIFEST, &jobs)),
        Box::new(|| {
            let code = verify_workspace(root, APP_MANIFEST, &jobs)?;
            if code != 0 {
                return Ok(code);
            }
            run_harness_fixtures(root, &jobs)
        }),
        Box::new(|| verify_frontend_and_ui(root, &jobs)),
    ])
}

fn verify_workspace(root: &Path, manifest: &str, jobs: &str) -> Result<i32, String> {
    let code = check_rust_workspace(root, manifest, true, jobs)?;
    if code != 0 {
        return Ok(code);
    }
    run_cargo_for_manifest(
        root,
        manifest,
        &[
            "test",
            "--workspace",
            "--locked",
            "--offline",
            "--jobs",
            jobs,
        ],
    )
}

fn run_harness_fixtures(root: &Path, jobs: &str) -> Result<i32, String> {
    run_cargo(
        root,
        &[
            "run",
            "--locked",
            "--offline",
            "--jobs",
            jobs,
            "-p",
            "yivacy-harness",
            "--",
            "--script",
            "tests/fixtures/golden.json",
        ],
    )
}

fn verify_frontend_and_ui(root: &Path, jobs: &str) -> Result<i32, String> {
    let code = run_parallel_branches(vec![
        Box::new(|| run_cargo_for_manifest(root, FRONTEND_MANIFEST, &["fmt", "--", "--check"])),
        Box::new(|| ensure_frontend_dependencies(root)),
    ])?;
    if code != 0 {
        return Ok(code);
    }

    let frontend = root.join(FRONTEND_DIR);
    let npm = npm_command();
    let code = run_parallel_branches(vec![
        Box::new(|| run_in(&frontend, npm, &["run", "typecheck"])),
        Box::new(|| run_in(&frontend, npm, &["run", "test"])),
        Box::new(|| run_in(&frontend, npm, &["run", "build"])),
    ])?;
    if code != 0 {
        return Ok(code);
    }

    for arguments in [
        &[
            "clippy",
            "--all-targets",
            "--features",
            "custom-protocol",
            "--locked",
            "--offline",
            "--jobs",
            jobs,
        ][..],
        &[
            "test",
            "--features",
            "custom-protocol",
            "--locked",
            "--offline",
            "--jobs",
            jobs,
        ][..],
    ] {
        let code = run_cargo_for_manifest(root, FRONTEND_MANIFEST, arguments)?;
        if code != 0 {
            return Ok(code);
        }
    }
    Ok(0)
}

pub(super) fn release(root: &Path, group: Group) -> Result<i32, String> {
    super::ensure_windows("release packaging")?;
    let (tags, versions) = release_tags(root, group)?;
    super::key_codes::run(root, true)?;
    super::check_boundaries_inner(root)?;
    let code = verify_checked(root)?;
    if code != 0 {
        return Ok(code);
    }
    let code = package::package_with_versions(root, false, &versions, false)?;
    if code != 0 {
        return Ok(code);
    }
    let code = package::build_installer(root, &versions)?;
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

fn release_tags(root: &Path, group: Group) -> Result<(Vec<String>, versions::Versions), String> {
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
    Ok((tags, versions))
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(release);
}
