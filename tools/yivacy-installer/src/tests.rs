use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use yivacy_host::package::{
    PackageFile, PackageManifest, DEFAULT_DICTIONARY_SOURCE_PATH, DEFAULT_EMOJI_PATH,
    DEFAULT_RUNTIME_CONFIG_NAME, DEFAULT_SYMBOL_PATH, MANIFEST_FILE, PRODUCT_NAME,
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
            x if x == DEFAULT_SYMBOL_PATH => b"{}".to_vec(),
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
            let stop_pos = move_plan
                .steps
                .iter()
                .position(|step| *step == PlanStep::StopRuntime)
                .unwrap();
            let check_pos = move_plan
                .steps
                .iter()
                .position(|step| *step == PlanStep::CheckResources)
                .unwrap();
            assert!(stop_pos < check_pos);
            assert_eq!(
                move_plan
                    .steps
                    .iter()
                    .filter(|step| **step == PlanStep::CheckResources)
                    .count(),
                1
            );

            let inplace_plan = Selection {
                operation: Operation::Install,
                location: InstallLocation::CurrentDirectory,
                data_policy: DataPolicy::Preserve,
            }
            .plan(&sample_paths(None));
            assert!(!inplace_plan.steps.contains(&PlanStep::ClearData));
            assert!(!inplace_plan.steps.contains(&PlanStep::CheckResources));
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
            assert!(!uninstall_plan.steps.contains(&PlanStep::CheckResources));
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

        #[cfg(windows)]
        #[test]
        fn deploy_to_handles_transient_lock_and_renames_read_locked_files_aside() {
            use std::os::windows::fs::OpenOptionsExt;

            let dir = TempDir::new("deploy-lock");
            let pkg_dir = dir.0.join("pkg");
            let target_dir = dir.0.join("target");
            create_staged_package(&pkg_dir);

            let package = Package::open(&pkg_dir).unwrap();
            package.deploy_to(&target_dir).unwrap();

            // Simulate a mapped DLL/read-locked file that allows rename/delete-share
            // but blocks in-place replacement (FILE_SHARE_READ | FILE_SHARE_DELETE).
            let locked_dll = target_dir.join("yivacy_tsf.dll");
            let handle = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1 | 4)
                .open(&locked_dll)
                .unwrap();

            let summary = package.deploy_to(&target_dir).unwrap();
            assert_eq!(summary.deferred_cleanup, 0);
            drop(handle);

            // Simulate an exclusive transient lock released shortly after deployment starts.
            let exclusive_target = target_dir.join("yivacy.exe");
            let exclusive = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&exclusive_target)
                .unwrap();
            let releaser = std::thread::spawn(move || {
                std::thread::sleep(std::time::Duration::from_millis(150));
                drop(exclusive);
            });
            package.deploy_to(&target_dir).unwrap();
            releaser.join().unwrap();
            assert!(!target_dir.join(".yivacy-pending-delete").exists());
        }
    };

    (execution) => {
        use super::*;
        use crate::plan::InstallLocation;
        use crate::tests::{create_staged_package, TempDir};
        use std::sync::{Arc, Mutex};

        #[derive(Default)]
        struct FakeState {
            log: Vec<&'static str>,
            authorize_calls: usize,
            check_attempts: usize,
            deploy_attempts: usize,
        }

        struct FakeSession {
            state: Arc<Mutex<FakeState>>,
            fail_on: Option<&'static str>,
            block_check_once: bool,
            block_deploy_once: bool,
        }

        impl FakeSession {
            fn record(&mut self, op: &'static str) -> io::Result<()> {
                self.state.lock().unwrap().log.push(op);
                if self.fail_on == Some(op) {
                    return Err(io::Error::other(format!("simulated {op} error")));
                }
                Ok(())
            }
        }

        impl Session for FakeSession {
            fn begin_runtime_suppression(&mut self) {
                self.state
                    .lock()
                    .unwrap()
                    .log
                    .push("begin_runtime_suppression");
            }
            fn lock_stopped_runtime(&mut self) {
                self.state.lock().unwrap().log.push("lock_stopped_runtime");
            }
            fn release_runtime_suppression(&mut self) {
                self.state
                    .lock()
                    .unwrap()
                    .log
                    .push("release_runtime_suppression");
            }
            fn check_resources(
                &mut self,
                _files: &[PathBuf],
                _roots: &[PathBuf],
            ) -> io::Result<Vec<String>> {
                self.record("check_resources")?;
                let mut state = self.state.lock().unwrap();
                state.check_attempts += 1;
                if self.block_check_once && state.check_attempts == 1 {
                    return Ok(vec!["notepad.exe (PID 42)".to_owned()]);
                }
                Ok(Vec::new())
            }
            fn stop_runtime(&mut self, _roots: &[PathBuf]) -> io::Result<()> {
                self.record("stop_runtime")
            }
            fn disable_user_profile(&mut self) -> io::Result<()> {
                self.record("disable_user_profile")
            }
            fn enable_user_profile(&mut self) -> io::Result<()> {
                self.record("enable_user_profile")
            }
            fn unregister_machine(&mut self) -> io::Result<()> {
                self.record("unregister_machine")
            }
            fn deploy_program_files(
                &mut self,
                _source: &Path,
                _dest: &Path,
                _roots: &[PathBuf],
            ) -> io::Result<DeployOutcome> {
                self.record("deploy_program_files")?;
                let mut state = self.state.lock().unwrap();
                state.deploy_attempts += 1;
                if self.block_deploy_once && state.deploy_attempts == 1 {
                    return Ok(DeployOutcome::Blocked(vec![
                        "locked.exe (PID 99)".to_owned()
                    ]));
                }
                Ok(DeployOutcome::Deployed(
                    crate::payload::DeploySummary::default(),
                ))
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

            let state = Arc::new(Mutex::new(FakeState::default()));
            let mut steps = Vec::new();
            let outcome = execute_inner(
                paths.clone(),
                Selection::default(),
                || {
                    state.lock().unwrap().authorize_calls += 1;
                    Ok(FakeSession {
                        state: Arc::clone(&state),
                        fail_on: None,
                        block_check_once: false,
                        block_deploy_once: false,
                    })
                },
                &mut |progress| steps.push(progress.step),
                &mut |_, _| false,
            )
            .unwrap();
            assert!(matches!(outcome, ExecutionOutcome::MoveToTarget(_)));
            assert_eq!(steps.last(), Some(&PlanStep::FinishMove));
            {
                let log = &state.lock().unwrap().log;
                let suppress_pos = log
                    .iter()
                    .position(|x| *x == "begin_runtime_suppression")
                    .unwrap();
                let disable_pos = log
                    .iter()
                    .position(|x| *x == "disable_user_profile")
                    .unwrap();
                let stop_pos = log.iter().position(|x| *x == "stop_runtime").unwrap();
                let lock_pos = log
                    .iter()
                    .position(|x| *x == "lock_stopped_runtime")
                    .unwrap();
                let check_pos = log.iter().position(|x| *x == "check_resources").unwrap();
                let release_pos = log
                    .iter()
                    .position(|x| *x == "release_runtime_suppression")
                    .unwrap();
                let verify_pos = log.iter().position(|x| *x == "verify").unwrap();
                assert!(suppress_pos < disable_pos);
                assert!(disable_pos < stop_pos);
                assert!(stop_pos < lock_pos);
                assert!(lock_pos < check_pos);
                assert!(release_pos < verify_pos);
            }

            let data_root = DataRoot::from_path(&data_dir).unwrap();
            assert!(data_root.dictionary_cache().is_file());
            assert!(data_root.dictionary_manifest().is_file());

            // In-place install returns Completed (no MoveToTarget) and uninstall executes clean unregister.
            let inplace_state = Arc::new(Mutex::new(FakeState::default()));
            let inplace = execute_inner(
                paths.clone(),
                Selection {
                    operation: Operation::Install,
                    location: InstallLocation::CurrentDirectory,
                    data_policy: DataPolicy::Preserve,
                },
                || {
                    Ok(FakeSession {
                        state: Arc::clone(&inplace_state),
                        fail_on: None,
                        block_check_once: false,
                        block_deploy_once: false,
                    })
                },
                &mut |_| {},
                &mut |_, _| false,
            )
            .unwrap();
            assert!(matches!(inplace, ExecutionOutcome::Completed(_)));
            assert!(!inplace_state
                .lock()
                .unwrap()
                .log
                .contains(&"check_resources"));

            let uninstall_state = Arc::new(Mutex::new(FakeState::default()));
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
                        state: Arc::clone(&uninstall_state),
                        fail_on: None,
                        block_check_once: false,
                        block_deploy_once: false,
                    })
                },
                &mut |progress| uninstall_steps.push(progress.step),
                &mut |_, _| false,
            )
            .unwrap();
            assert!(matches!(uninstall, ExecutionOutcome::Completed(_)));
            assert!(uninstall_steps.contains(&PlanStep::ClearData));
            assert!(!data_dir.join("dictionary").exists());

            // Failure inside a step preserves the UI step label context.
            let fail_state = Arc::new(Mutex::new(FakeState::default()));
            let failed = execute_inner(
                paths,
                Selection::default(),
                || {
                    Ok(FakeSession {
                        state: Arc::clone(&fail_state),
                        fail_on: Some("register"),
                        block_check_once: false,
                        block_deploy_once: false,
                    })
                },
                &mut |_| {},
                &mut |_, _| false,
            )
            .unwrap_err();
            assert!(failed.to_string().contains(PlanStep::RegisterTsf.label()));
        }

        #[test]
        fn execute_inner_retries_blocked_resources_in_session_and_restores_on_cancel() {
            let dir = TempDir::new("exec-retry");
            let pkg_dir = dir.0.join("pkg");
            let prog_dir = dir.0.join("ProgramFiles").join("YivacyIME");
            let data_dir = dir.0.join("AppData");
            create_staged_package(&pkg_dir);

            let paths = InstallerPaths {
                package_dir: pkg_dir,
                program_files_dir: prog_dir.clone(),
                data_dir,
                registered_program_dir: Some(prog_dir),
            };

            let state = Arc::new(Mutex::new(FakeState::default()));
            let mut prompts = Vec::new();
            let outcome = execute_inner(
                paths.clone(),
                Selection::default(),
                || {
                    state.lock().unwrap().authorize_calls += 1;
                    Ok(FakeSession {
                        state: Arc::clone(&state),
                        fail_on: None,
                        block_check_once: true,
                        block_deploy_once: true,
                    })
                },
                &mut |_| {},
                &mut |step, blockers| {
                    prompts.push((step, blockers));
                    true
                },
            )
            .unwrap();
            assert!(matches!(outcome, ExecutionOutcome::MoveToTarget(_)));
            assert_eq!(prompts.len(), 2);
            assert_eq!(prompts[0].0, PlanStep::CheckResources);
            assert_eq!(prompts[1].0, PlanStep::CopyProgramFiles);
            assert_eq!(state.lock().unwrap().authorize_calls, 1);

            // Cancelling when CheckResources blocks re-enables existing user profile.
            let cancel_state = Arc::new(Mutex::new(FakeState::default()));
            let err = execute_inner(
                paths,
                Selection::default(),
                || {
                    Ok(FakeSession {
                        state: Arc::clone(&cancel_state),
                        fail_on: None,
                        block_check_once: true,
                        block_deploy_once: false,
                    })
                },
                &mut |_| {},
                &mut |_, _| false,
            )
            .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::WouldBlock);
            let cancel_log = &cancel_state.lock().unwrap().log;
            assert!(cancel_log.contains(&"enable_user_profile"));
            assert!(cancel_log.contains(&"release_runtime_suppression"));
            assert!(cancel_log.contains(&"finish"));
        }
    };
}

pub(crate) use yivacy_tests;
