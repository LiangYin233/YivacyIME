use std::sync::atomic::{AtomicU64, Ordering};

struct GitBuildFixture(PathBuf);

impl GitBuildFixture {
    fn new() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "yivacy-server-build-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let fixture = Self(root);
        let package = fixture.package();
        fs::create_dir_all(package.join("src")).unwrap();
        fs::write(
            package.join("Cargo.toml"),
            "[package]\nname = \"git-build-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .unwrap();
        fs::write(package.join("build.rs"), include_str!("build.rs")).unwrap();
        fs::write(
            package.join("src/main.rs"),
            "fn main() { println!(\"{}\", env!(\"YIVACY_ENGINE_COMMIT\")); }\n",
        )
        .unwrap();
        fixture.git(&["init", "--quiet", "--initial-branch=main"]);
        fixture.git(&["config", "user.name", "Yivacy build tests"]);
        fixture.git(&["config", "user.email", "build-tests@example.invalid"]);
        fixture.commit();
        fixture
    }

    fn package(&self) -> PathBuf {
        self.0.join("packages/server")
    }

    fn git(&self, args: &[&str]) -> String {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.0)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    fn commit(&self) -> String {
        self.git(&[
            "commit",
            "--quiet",
            "--allow-empty",
            "--no-gpg-sign",
            "-m",
            "Build fixture",
        ]);
        self.git(&["rev-parse", "--short=7", "HEAD"])
    }

    fn build(&self, fresh: bool, expected_commit: &str) {
        let target = self.0.join("target");
        let output = Command::new(env!("CARGO"))
            .current_dir(self.package())
            .args([
                "build",
                "--offline",
                "--message-format=json",
                "--target-dir",
            ])
            .arg(&target)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let artifact = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .find(|message| {
                message["reason"] == "compiler-artifact"
                    && message["target"]["name"] == "git-build-fixture"
            })
            .expect("Cargo reports the fixture binary");
        assert_eq!(
            artifact["fresh"],
            fresh,
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let executable = target
            .join("debug")
            .join(format!("git-build-fixture{}", std::env::consts::EXE_SUFFIX));
        let result = Command::new(executable).output().unwrap();
        assert!(result.status.success());
        assert_eq!(
            String::from_utf8(result.stdout).unwrap().trim(),
            expected_commit
        );
    }
}

impl Drop for GitBuildFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn nested_package_tracks_absolute_existing_git_inputs() {
    let fixture = GitBuildFixture::new();
    let inputs = git_head_inputs(&fixture.package());
    assert_eq!(inputs.len(), 2);
    assert!(inputs
        .iter()
        .all(|path| path.is_absolute() && path.is_file()));
    assert_eq!(
        fs::read_to_string(&inputs[0]).unwrap().trim(),
        "ref: refs/heads/main"
    );
    assert_eq!(
        fs::read_to_string(&inputs[1]).unwrap().trim(),
        fixture.git(&["rev-parse", "HEAD"])
    );
}

#[test]
fn builds_reuse_cache_and_refresh_commit_across_git_reference_transitions() {
    let fixture = GitBuildFixture::new();
    let first_commit = fixture.git(&["rev-parse", "--short=7", "HEAD"]);
    fixture.build(false, &first_commit);
    fixture.build(true, &first_commit);

    fixture.git(&["pack-refs", "--all", "--prune"]);
    let inputs = git_head_inputs(&fixture.package());
    assert!(inputs
        .iter()
        .all(|path| path.is_absolute() && path.exists()));
    assert!(inputs.iter().any(|path| path.is_dir()));
    assert!(inputs
        .iter()
        .any(|path| path.file_name().unwrap() == "packed-refs"));
    fixture.build(false, &first_commit);
    fixture.build(true, &first_commit);

    let second_commit = fixture.commit();
    assert_ne!(first_commit, second_commit);
    fixture.build(false, &second_commit);
    fixture.build(true, &second_commit);

    fixture.git(&["checkout", "--quiet", "--detach", &first_commit]);
    assert_eq!(git_head_inputs(&fixture.package()).len(), 1);
    fixture.build(false, &first_commit);
    fixture.build(true, &first_commit);
}
