use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

struct TempDir(PathBuf);
impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "yivacy-build-{label}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn git_metadata_helpers_resolve_repo_inputs_and_fall_back_outside_git() {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let non_repo = TempDir::new("nonrepo");

    // Inside the workspace repository, git HEAD inputs resolve when .git exists.
    if manifest_dir.ancestors().any(|p| p.join(".git").exists()) {
        assert!(
            git_path(&manifest_dir, &["rev-parse", "--is-inside-work-tree"]).as_deref()
                == Some("true")
        );
        assert!(git_storage_path(&manifest_dir, "HEAD").is_some());
        assert!(!git_head_inputs(&manifest_dir).is_empty());
    }

    // Outside a git repository, helpers return None / empty instead of failing the build.
    assert_eq!(git_path(non_repo.path(), &["rev-parse", "HEAD"]), None);
    assert_eq!(git_storage_path(non_repo.path(), "HEAD"), None);
    assert!(git_head_inputs(non_repo.path()).is_empty());
}
