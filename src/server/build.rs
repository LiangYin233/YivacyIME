use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let manifest_dir = env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let repo_root = git_path(&manifest_dir, &["rev-parse", "--show-toplevel"])
        .map(PathBuf::from)
        .unwrap_or_else(|| manifest_dir.clone());

    track_git_head(&manifest_dir, &repo_root);

    let commit = git_path(&manifest_dir, &["rev-parse", "--short=7", "HEAD"])
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "unknown".to_owned());
    println!("cargo:rustc-env=YIVACY_ENGINE_COMMIT={commit}");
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

fn track_git_head(working_dir: &Path, repo_root: &Path) {
    let Some(head_path) = git_path(working_dir, &["rev-parse", "--git-path", "HEAD"]) else {
        return;
    };
    let head_path = resolve_git_path(repo_root, &head_path);
    println!("cargo:rerun-if-changed={}", head_path.display());

    let Some(head) = fs::read_to_string(&head_path).ok() else {
        return;
    };
    if let Some(reference) = head.trim().strip_prefix("ref: ") {
        if let Some(reference_path) = git_path(working_dir, &["rev-parse", "--git-path", reference])
        {
            println!(
                "cargo:rerun-if-changed={}",
                resolve_git_path(repo_root, &reference_path).display()
            );
        }
    }
    if let Some(packed_refs) = git_path(working_dir, &["rev-parse", "--git-path", "packed-refs"]) {
        println!(
            "cargo:rerun-if-changed={}",
            resolve_git_path(repo_root, &packed_refs).display()
        );
    }
}

fn resolve_git_path(repo_root: &Path, path: &str) -> PathBuf {
    let path = PathBuf::from(path);
    if path.is_absolute() {
        path
    } else {
        repo_root.join(path)
    }
}
