use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[cfg(not(test))]
fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");

    let manifest_dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    for path in git_head_inputs(&manifest_dir) {
        println!("cargo:rerun-if-changed={}", path.display());
    }

    let commit = git_path(&manifest_dir, &["rev-parse", "--short=7", "HEAD"])
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=YIVACY_ENGINE_COMMIT={commit}");

    yivacy_winres::embed_version_resource(&yivacy_winres::PackageMetadata {
        target: yivacy_winres::ResourceTarget::Binary("yivacy-server"),
        icon: None,
        file_description: "Yivacy IME Engine Server",
        file_name: "yivacy-server.exe",
    });
}

fn git_path(working_dir: &Path, args: &[&str]) -> Option<String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(working_dir)
        .args(args)
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    String::from_utf8(output.stdout)
        .ok()
        .map(|value| value.trim().to_owned())
}

fn git_head_inputs(working_dir: &Path) -> Vec<PathBuf> {
    let Some(head_path) = git_storage_path(working_dir, "HEAD") else {
        return Vec::new();
    };
    let mut inputs = vec![head_path.clone()];
    let Some(head) = fs::read_to_string(&head_path).ok() else {
        return inputs;
    };
    let Some(reference) = head.trim().strip_prefix("ref: ") else {
        return inputs;
    };
    let Some(reference_path) = git_storage_path(working_dir, reference) else {
        return inputs;
    };
    if reference_path.is_file() {
        inputs.push(reference_path);
    } else {
        // A packed branch has no loose file. Its next commit creates one here.
        if let Some(parent) = reference_path
            .ancestors()
            .skip(1)
            .find(|path| path.is_dir())
        {
            inputs.push(parent.to_path_buf());
        }
        if let Some(packed_refs) =
            git_storage_path(working_dir, "packed-refs").filter(|path| path.is_file())
        {
            inputs.push(packed_refs);
        }
    }
    inputs
}

fn git_storage_path(working_dir: &Path, name: &str) -> Option<PathBuf> {
    git_path(
        working_dir,
        &["rev-parse", "--path-format=absolute", "--git-path", name],
    )
    .map(PathBuf::from)
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
