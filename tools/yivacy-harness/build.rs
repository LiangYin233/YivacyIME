use std::path::Path;
use std::process::Command;

fn git(root: &Path, args: &[&str]) -> Option<String> {
    let result = Command::new("git")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env_remove("GIT_COMMON_DIR")
        .arg("--no-optional-locks")
        .arg("-C")
        .arg(root)
        .args(args)
        .output()
        .ok()?;
    result.status.success().then_some(())?;
    String::from_utf8(result.stdout).ok()
}

fn tracked_dirty(root: &Path) -> Option<bool> {
    // The index covers staging, but an unstaged edit can leave it untouched.
    let files = git(root, &["ls-files", "-z"])?;
    if files.contains(['\r', '\n']) {
        return None; // Cargo's line-oriented directives cannot track these paths.
    }
    for file in files.split_terminator('\0') {
        println!("cargo:rerun-if-changed={}", root.join(file).display());
    }
    git(root, &["status", "--porcelain", "--untracked-files=no"]).map(|s| !s.is_empty())
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    // A source archive unpacked inside an unrelated checkout has no revision.
    if !root.join(".git").exists()
        || !git(&root, &["rev-parse", "--show-prefix"])
            .is_some_and(|prefix| prefix.trim().is_empty())
    {
        return;
    }
    // Resolve Git's storage paths for linked worktrees and packed branches.
    // Watching the refs directory also catches a packed branch gaining a loose ref.
    for name in ["HEAD", "index", "refs", "packed-refs"] {
        if let Some(path) = git(
            &root,
            &["rev-parse", "--path-format=absolute", "--git-path", name],
        ) {
            if Path::new(path.trim()).exists() {
                println!("cargo:rerun-if-changed={}", path.trim());
            }
        }
    }
    if let Some(head) = git(&root, &["rev-parse", "--verify", "HEAD"]) {
        println!("cargo:rustc-env=YIVACY_HARNESS_REVISION={}", head.trim());
        if let Some(dirty) = tracked_dirty(&root) {
            println!("cargo:rustc-env=YIVACY_HARNESS_DIRTY={dirty}");
        }
    }
}
