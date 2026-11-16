use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use yivacy_host::package::{
    PackageFile, PackageManifest, DEFAULT_DICTIONARY_SOURCE_PATH, DEFAULT_EMOJI_PATH,
    DEFAULT_RUNTIME_CONFIG_NAME, MANIFEST_FILE, PRODUCT_NAME,
};

pub(crate) struct TempDir(pub(crate) PathBuf);

impl TempDir {
    pub(crate) fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "yivacy-installer-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("installer temp directory should exist");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn create_staged_package(root: &Path) {
    use sha2::{Digest, Sha256};

    std::fs::create_dir_all(root).unwrap();
    let mut files = Vec::with_capacity(crate::payload::REQUIRED_FILES.len());
    for relative in crate::payload::REQUIRED_FILES {
        let target = root.join(relative);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let content: Vec<u8> = match relative {
            x if x == DEFAULT_DICTIONARY_SOURCE_PATH => {
                b"---\nname: bundled\n...\n\xe4\xbd\xa0\xe5\xa5\xbd\tni hao\t10\n".to_vec()
            }
            x if x == DEFAULT_EMOJI_PATH => b"{}".to_vec(),
            x if x == DEFAULT_RUNTIME_CONFIG_NAME => {
                serde_json::to_vec(&yivacy_host::RuntimeConfig::default()).unwrap()
            }
            _ => format!("fixture:{relative}").into_bytes(),
        };
        std::fs::write(&target, &content).unwrap();
        files.push(PackageFile {
            path: relative.to_owned(),
            bytes: content.len() as u64,
            sha256: format!("{:x}", Sha256::digest(&content)),
        });
    }
    let manifest = PackageManifest {
        product: PRODUCT_NAME.to_owned(),
        files,
    };
    std::fs::write(
        root.join(MANIFEST_FILE),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
}

macro_rules! yivacy_tests {
    (plan) => {
        use super::*;
        use std::path::PathBuf;

        fn sample_paths(registered: Option<&str>) -> InstallerPaths {
            InstallerPaths {
                package_dir: PathBuf::from(r"C:\Downloads\YivacyIME"),
                program_files_dir: PathBuf::from(r"C:\Program Files\YivacyIME"),
                data_dir: PathBuf::from(r"C:\Users\demo\AppData\Local\YivacyIME"),
                registered_program_dir: registered.map(PathBuf::from),
            }
        }

        #[test]
        fn install_and_uninstall_plans_reflect_move_data_policy_and_registered_dir() {
            let move_plan = Selection {
                operation: Operation::Install,
                location: InstallLocation::ProgramFiles,
                data_policy: DataPolicy::Clear,
            }
            .plan(&sample_paths(None));
            assert!(move_plan.steps.contains(&PlanStep::ClearData));
            assert!(move_plan.steps.contains(&PlanStep::CopyProgramFiles));
            assert_eq!(move_plan.steps.last(), Some(&PlanStep::FinishMove));

            let inplace_plan = Selection {
                operation: Operation::Install,
                location: InstallLocation::CurrentDirectory,
                data_policy: DataPolicy::Preserve,
            }
            .plan(&sample_paths(None));
            assert!(!inplace_plan.steps.contains(&PlanStep::ClearData));
            assert!(!inplace_plan.steps.contains(&PlanStep::FinishMove));

            let uninstall_plan = Selection {
                operation: Operation::Uninstall,
                location: InstallLocation::ProgramFiles,
                data_policy: DataPolicy::Preserve,
            }
            .plan(&sample_paths(Some(r"D:\Custom\YivacyIME")));
            assert_eq!(
                uninstall_plan.program_dir,
                PathBuf::from(r"D:\Custom\YivacyIME")
            );
            assert!(!uninstall_plan.steps.contains(&PlanStep::CopyProgramFiles));
            assert_eq!(
                uninstall_plan.steps.last(),
                Some(&PlanStep::RefreshInputServices)
            );
        }
    };

    (payload) => {
        use super::*;
        use crate::tests::{create_staged_package, TempDir};
        use yivacy_host::package::DEFAULT_DICTIONARY_SOURCE_PATH;

        #[test]
        fn package_verification_catches_tampering_and_overlapping_destinations() {
            let dir = TempDir::new("pkg");
            let pkg_dir = dir.0.join("pkg");
            create_staged_package(&pkg_dir);

            let package = Package::open(&pkg_dir).unwrap();
            assert!(package.validate_destination(&dir.0.join("target")).is_ok());
            // Destination nested inside source package dir must fail.
            assert!(package
                .validate_destination(&pkg_dir.join("nested"))
                .is_err());

            // Tampering with a required file fails SHA-256 verification.
            std::fs::write(pkg_dir.join(DEFAULT_DICTIONARY_SOURCE_PATH), b"tampered").unwrap();
            assert!(Package::open(&pkg_dir).is_err());
        }

        #[test]
        fn clear_data_protects_ancestors_and_removes_isolated_data_contents() {
            let dir = TempDir::new("clear");
            let pkg_dir = dir.0.join("pkg");
            let data_dir = dir.0.join("data");
            std::fs::create_dir_all(&pkg_dir).unwrap();
            std::fs::create_dir_all(&data_dir).unwrap();
            std::fs::write(data_dir.join("config.json"), "{}").unwrap();
            std::fs::create_dir_all(data_dir.join("dictionary")).unwrap();
            std::fs::write(data_dir.join("dictionary").join("user.txt"), "data").unwrap();

            // Parent directory containing `pkg_dir` must be refused!
            let unsafe_root = DataRoot::from_path(&dir.0).unwrap();
            assert!(validate_data_clear(&unsafe_root, std::slice::from_ref(&pkg_dir)).is_err());

            // Isolated data root succeeds and wipes contents without deleting runtime roots.
            let safe_root = DataRoot::from_path(&data_dir).unwrap();
            let mut tx = safe_root.transaction();
            clear_data(&mut tx, std::slice::from_ref(&pkg_dir)).unwrap();
            assert!(!data_dir.join("config.json").exists());
            assert!(!data_dir.join("dictionary").exists());
            assert!(pkg_dir.is_dir());
        }
    };

    (execution) => {
        use super::*;
        use crate::plan::InstallLocation;
        use crate::tests::{create_staged_package, TempDir};

        struct FakeSession {
            log: Vec<&'static str>,
            fail_on: Option<&'static str>,
        }

        impl FakeSession {
            fn record(&mut self, op: &'static str) -> io::Result<()> {
                self.log.push(op);
                if self.fail_on == Some(op) {
                    return Err(io::Error::other(format!("simulated {op} error")));
                }
                Ok(())
            }
        }

        impl Session for FakeSession {
            fn check_resources(
                &mut self,
                _files: &[PathBuf],
                _roots: &[PathBuf],
            ) -> io::Result<()> {
                self.record("check_resources")
            }
            fn stop_runtime(&mut self, _roots: &[PathBuf]) -> io::Result<()> {
                self.record("stop_runtime")
            }
            fn unregister(&mut self) -> io::Result<()> {
                self.record("unregister")
            }
            fn deploy_program_files(&mut self, _source: &Path, _dest: &Path) -> io::Result<()> {
                self.record("deploy_program_files")
            }
            fn register(&mut self, _dll: &Path) -> io::Result<()> {
                self.record("register")
            }
            fn enable(&mut self) -> io::Result<()> {
                self.record("enable")
            }
            fn verify(&mut self, _dll: &Path) -> io::Result<()> {
                self.record("verify")
            }
            fn refresh(&mut self) -> io::Result<()> {
                self.record("refresh")
            }
            fn finish(&mut self) -> io::Result<()> {
                self.record("finish")
            }
        }

        #[test]
        fn execute_inner_drives_install_dictionary_build_and_uninstall_flows() {
            let dir = TempDir::new("exec");
            let pkg_dir = dir.0.join("pkg");
            let prog_dir = dir.0.join("ProgramFiles").join("YivacyIME");
            let data_dir = dir.0.join("AppData");
            create_staged_package(&pkg_dir);

            let paths = InstallerPaths {
                package_dir: pkg_dir.clone(),
                program_files_dir: prog_dir.clone(),
                data_dir: data_dir.clone(),
                registered_program_dir: None,
            };

            let mut steps = Vec::new();
            let outcome = execute_inner(
                paths.clone(),
                Selection::default(),
                || {
                    Ok(FakeSession {
                        log: Vec::new(),
                        fail_on: None,
                    })
                },
                &mut |progress| steps.push(progress.step),
            )
            .unwrap();
            assert!(matches!(outcome, ExecutionOutcome::MoveToTarget(_)));
            assert_eq!(steps.last(), Some(&PlanStep::FinishMove));

            let data_root = DataRoot::from_path(&data_dir).unwrap();
            assert!(data_root.dictionary_cache().is_file());
            assert!(data_root.dictionary_manifest().is_file());

            // In-place install returns Completed (no MoveToTarget) and uninstall executes clean unregister.
            let inplace = execute_inner(
                paths.clone(),
                Selection {
                    operation: Operation::Install,
                    location: InstallLocation::CurrentDirectory,
                    data_policy: DataPolicy::Preserve,
                },
                || {
                    Ok(FakeSession {
                        log: Vec::new(),
                        fail_on: None,
                    })
                },
                &mut |_| {},
            )
            .unwrap();
            assert!(matches!(inplace, ExecutionOutcome::Completed(_)));

            let mut uninstall_steps = Vec::new();
            let uninstall = execute_inner(
                paths.clone(),
                Selection {
                    operation: Operation::Uninstall,
                    location: InstallLocation::ProgramFiles,
                    data_policy: DataPolicy::Clear,
                },
                || {
                    Ok(FakeSession {
                        log: Vec::new(),
                        fail_on: None,
                    })
                },
                &mut |progress| uninstall_steps.push(progress.step),
            )
            .unwrap();
            assert!(matches!(uninstall, ExecutionOutcome::Completed(_)));
            assert!(uninstall_steps.contains(&PlanStep::ClearData));
            assert!(!data_dir.join("dictionary").exists());

            // Failure inside a step preserves the UI step label context.
            let failed = execute_inner(
                paths,
                Selection::default(),
                || {
                    Ok(FakeSession {
                        log: Vec::new(),
                        fail_on: Some("register"),
                    })
                },
                &mut |_| {},
            )
            .unwrap_err();
            assert!(failed.to_string().contains(PlanStep::RegisterTsf.label()));
        }
    };
}

pub(crate) use yivacy_tests;
