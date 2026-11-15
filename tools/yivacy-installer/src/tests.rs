macro_rules! tests {
    (paths) => {
        #[cfg(windows)]
        #[test]
        fn discovered_paths_use_the_package_program_files_and_data_roots() {
            use super::{known_program_files_directory, InstallerPaths};

            let executable = std::env::current_exe().unwrap();
            let expected_package = executable.parent().unwrap();
            let expected_program_root = known_program_files_directory().unwrap();
            let expected_program = expected_program_root.join("YivacyIME");
            let program_existed = expected_program.exists();
            let paths = InstallerPaths::discover().unwrap();

            assert_eq!(paths.package_dir, expected_package);
            assert_eq!(paths.program_files_dir, expected_program);
            assert_eq!(paths.data_dir, yivacy_host::default_data_dir());
            assert_eq!(paths.program_files_dir.exists(), program_existed);
        }

        #[cfg(not(windows))]
        #[test]
        fn path_discovery_reports_windows_as_unsupported() {
            assert_eq!(
                super::InstallerPaths::discover().unwrap_err().kind(),
                std::io::ErrorKind::Unsupported
            );
        }
    };
    (plan) => {
        use super::{DataPolicy, InstallLocation, InstallationPlan, Operation, PlanStep, Selection};
        use crate::paths::InstallerPaths;
        use std::path::PathBuf;

        fn paths() -> InstallerPaths {
            InstallerPaths {
                package_dir: PathBuf::from(r"C:\source\package"),
                program_files_dir: PathBuf::from(r"C:\Program Files\YivacyIME"),
                data_dir: PathBuf::from(r"C:\Users\user\AppData\Local\YivacyIME"),
                registered_program_dir: None,
            }
        }

        #[test]
        fn default_selection_previews_program_files_install_in_order() {
            let paths = paths();
            let selection = Selection::default();

            assert_eq!(selection.operation, Operation::Install);
            assert_eq!(selection.location, InstallLocation::ProgramFiles);
            assert_eq!(selection.data_policy, DataPolicy::Preserve);
            assert_eq!(
                selection.plan(&paths),
                InstallationPlan {
                    operation: Operation::Install,
                    program_dir: paths.program_files_dir,
                    data_dir: paths.data_dir,
                    steps: vec![
                        PlanStep::PrepareTarget,
                        PlanStep::RequestPermission,
                        PlanStep::CheckResources,
                        PlanStep::StopRuntime,
                        PlanStep::CheckResources,
                        PlanStep::UnregisterTsf,
                        PlanStep::CopyProgramFiles,
                        PlanStep::EnsureDataLayout,
                        PlanStep::InstallDefaultResources,
                        PlanStep::RegisterTsf,
                        PlanStep::EnableCurrentUser,
                        PlanStep::VerifyInstallation,
                        PlanStep::FinishMove,
                    ],
                }
            );
        }

        #[test]
        fn current_directory_install_still_plans_the_program_copy() {
            let paths = paths();
            let plan = Selection {
                operation: Operation::Install,
                location: InstallLocation::CurrentDirectory,
                data_policy: DataPolicy::Clear,
            }
            .plan(&paths);

            assert_eq!(plan.program_dir, paths.package_dir);
            assert_eq!(
                plan.steps,
                [
                    PlanStep::PrepareTarget,
                    PlanStep::RequestPermission,
                    PlanStep::CheckResources,
                    PlanStep::StopRuntime,
                    PlanStep::CheckResources,
                    PlanStep::UnregisterTsf,
                    PlanStep::CopyProgramFiles,
                    PlanStep::ClearData,
                    PlanStep::EnsureDataLayout,
                    PlanStep::InstallDefaultResources,
                    PlanStep::RegisterTsf,
                    PlanStep::EnableCurrentUser,
                    PlanStep::VerifyInstallation,
                ]
            );
            assert!(plan.steps.contains(&PlanStep::CopyProgramFiles));
        }

        #[test]
        fn uninstall_plan_only_stops_unregisters_and_optionally_clears_data() {
            let paths = paths();
            let plan = Selection {
                operation: Operation::Uninstall,
                location: InstallLocation::ProgramFiles,
                data_policy: DataPolicy::Clear,
            }
            .plan(&paths);

            assert_eq!(plan.program_dir, paths.program_files_dir);
            assert_eq!(
                plan.steps,
                [
                    PlanStep::PrepareTarget,
                    PlanStep::RequestPermission,
                    PlanStep::StopRuntime,
                    PlanStep::UnregisterTsf,
                    PlanStep::ClearData,
                    PlanStep::RefreshInputServices,
                ]
            );
            assert_eq!(plan.data_dir, paths.data_dir);
        }

        #[test]
        fn uninstall_previews_the_registered_directory() {
            let mut paths = paths();
            paths.registered_program_dir = Some(r"D:\installed\YivacyIME".into());
            let plan = Selection {
                operation: Operation::Uninstall,
                ..Selection::default()
            }
            .plan(&paths);
            assert_eq!(plan.program_dir, paths.registered_program_dir.unwrap());
            assert!(plan.steps.contains(&PlanStep::RefreshInputServices));
            assert!(!plan.steps.contains(&PlanStep::RegisterTsf));
        }

        #[test]
        fn installed_directory_does_not_plan_a_move_to_itself() {
            let mut paths = paths();
            paths.package_dir = paths.program_files_dir.clone();
            let plan = Selection::default().plan(&paths);
            assert!(plan.steps.contains(&PlanStep::CopyProgramFiles));
            assert!(!plan.steps.contains(&PlanStep::FinishMove));
        }

        #[test]
        fn directory_alias_does_not_plan_a_move_to_itself() {
            let mut paths = paths();
            let executable = std::env::current_exe().unwrap();
            let directory = executable.parent().unwrap();
            paths.package_dir = directory.to_path_buf();
            paths.program_files_dir = directory.join("..").join(directory.file_name().unwrap());
            let plan = Selection::default().plan(&paths);
            assert!(plan.steps.contains(&PlanStep::CopyProgramFiles));
            assert!(!plan.steps.contains(&PlanStep::FinishMove));
        }
    };
    (execution) => {
        use super::*;
        use crate::plan::InstallLocation;
        use std::{
            cell::{Cell, RefCell},
            rc::Rc,
        };
        tests!(package_fixture);

        struct MockSession {
            calls: Rc<RefCell<Vec<&'static str>>>,
            data: PathBuf,
            fail_step: Option<PlanStep>,
            checks: Cell<usize>,
        }

        impl Session for MockSession {
            fn check_resources(&mut self, _: &[PathBuf], _: &[PathBuf]) -> io::Result<()> {
                let seen = self.checks.get() + 1;
                self.checks.set(seen);
                if self.fail_step == Some(PlanStep::CheckResources) && seen == 2 {
                    return Err(io::Error::new(io::ErrorKind::WouldBlock, "Editor (PID 123)"));
                }
                Ok(())
            }
            fn stop_runtime(&mut self, _: &[PathBuf]) -> io::Result<()> {
                self.calls.borrow_mut().push("stop");
                Ok(())
            }
            fn unregister(&mut self) -> io::Result<()> {
                self.calls.borrow_mut().push("unregister");
                Ok(())
            }
            fn deploy_program_files(&mut self, source: &Path, destination: &Path) -> io::Result<()> {
                self.calls.borrow_mut().push("deploy");
                Package::open(source)?.deploy_to(destination)
            }
            fn register(&mut self, dll: &Path) -> io::Result<()> {
                self.calls.borrow_mut().push("register");
                assert!(dll.is_file());
                let data = DataRoot::from_path(&self.data).unwrap();
                assert!(data.desired_config_path().is_file());
                assert!(data.emoji_overrides_path().is_file());
                assert!(data.dictionary_cache().is_file());
                assert!(data.dictionary_manifest().is_file());
                if self.fail_step == Some(PlanStep::RegisterTsf) {
                    return Err(io::Error::other("registration fixture failure"));
                }
                Ok(())
            }
            fn enable(&mut self) -> io::Result<()> {
                self.calls.borrow_mut().push("enable");
                if self.fail_step == Some(PlanStep::EnableCurrentUser) {
                    return Err(io::Error::other("enable fixture failure"));
                }
                Ok(())
            }
            fn verify(&mut self, _: &Path) -> io::Result<()> {
                self.calls.borrow_mut().push("verify");
                if self.fail_step == Some(PlanStep::VerifyInstallation) {
                    return Err(io::Error::other("verification fixture failure"));
                }
                Ok(())
            }
            fn refresh(&mut self) -> io::Result<()> {
                self.calls.borrow_mut().push("refresh");
                Ok(())
            }
            fn finish(&mut self) -> io::Result<()> {
                self.calls.borrow_mut().push("finish");
                Ok(())
            }
        }

        fn fixture_paths(directory: &TemporaryDirectory) -> InstallerPaths {
            let paths = InstallerPaths {
                package_dir: directory.path().join("package"),
                program_files_dir: directory.path().join("program"),
                data_dir: directory.path().join("data"),
                registered_program_dir: None,
            };
            std::fs::create_dir_all(&paths.data_dir).unwrap();
            std::fs::write(
                paths.data_dir.join("user-sentinel"),
                b"keep until authorized",
            )
            .unwrap();
            paths
        }

        fn clearing_current_directory() -> Selection {
            Selection {
                operation: Operation::Install,
                location: InstallLocation::CurrentDirectory,
                data_policy: DataPolicy::Clear,
            }
        }

        #[test]
        fn corrupt_package_and_cancelled_uac_leave_data_and_target_untouched() {
            let directory = TemporaryDirectory::new();
            let paths = fixture_paths(&directory);
            let called = Cell::new(false);
            let error = execute_inner(
                paths.clone(),
                clearing_current_directory(),
                || {
                    called.set(true);
                    Err::<MockSession, _>(io::Error::other("must not authorize"))
                },
                &mut |_| {},
            )
            .unwrap_err();
            assert!(error.to_string().contains(PlanStep::PrepareTarget.label()));
            assert!(!called.get());
            assert!(paths.data_dir.join("user-sentinel").is_file());

            make_package(&paths.package_dir);
            let selection = Selection {
                data_policy: DataPolicy::Clear,
                ..Selection::default()
            };
            let error = execute_inner(
                paths.clone(),
                selection,
                || Err::<MockSession, _>(io::Error::from_raw_os_error(1223)),
                &mut |_| {},
            )
            .unwrap_err();
            assert!(error
                .to_string()
                .contains(PlanStep::RequestPermission.label()));
            assert!(paths.data_dir.join("user-sentinel").is_file());
            assert!(!paths.program_files_dir.exists());
        }

        #[test]
        fn data_clear_protects_the_previously_registered_runtime() {
            let directory = TemporaryDirectory::new();
            let paths = fixture_paths(&directory);
            make_package(&paths.package_dir);
            make_package(&paths.data_dir);
            let called = Cell::new(false);
            let mut paths = paths;
            paths.registered_program_dir = Some(paths.data_dir.clone());
            let result = execute_inner(
                paths.clone(),
                clearing_current_directory(),
                || {
                    called.set(true);
                    Err::<MockSession, _>(io::Error::other("must not authorize"))
                },
                &mut |_| {},
            );
            assert!(result.is_err());
            assert!(!called.get());
            assert!(paths.data_dir.join("installer.exe").is_file());
            assert!(paths.data_dir.join("user-sentinel").is_file());
        }

        #[test]
        fn clear_install_installs_resources_before_registering_and_completes_in_place() {
            let directory = TemporaryDirectory::new();
            let paths = fixture_paths(&directory);
            make_package(&paths.package_dir);
            let calls = Rc::new(RefCell::new(Vec::new()));
            let session = MockSession {
                calls: calls.clone(),
                data: paths.data_dir.clone(),
                fail_step: None,
                checks: Cell::new(0),
            };
            let result = execute_inner(
                paths.clone(),
                clearing_current_directory(),
                || Ok(session),
                &mut |_| {},
            )
            .unwrap();
            assert!(matches!(result, ExecutionOutcome::Completed(_)));
            assert_eq!(
                *calls.borrow(),
                [
                    "stop",
                    "unregister",
                    "deploy",
                    "register",
                    "enable",
                    "verify",
                    "finish"
                ]
            );
            assert!(!paths.data_dir.join("user-sentinel").exists());
            assert_eq!(
                DataRoot::from_path(&paths.data_dir).unwrap().read_runtime_config().unwrap(),
                Some(yivacy_host::RuntimeConfig::default())
            );
            assert!(!paths.program_files_dir.exists());
        }

        #[test]
        fn moving_install_preserves_user_config_and_keeps_source_until_handoff() {
            let directory = TemporaryDirectory::new();
            let paths = fixture_paths(&directory);
            make_package(&paths.package_dir);
            let mut user_config = yivacy_host::RuntimeConfig::default();
            user_config.log_level = "info".to_owned();
            std::fs::write(
                paths.data_dir.join("config.json"),
                serde_json::to_vec_pretty(&user_config).unwrap(),
            )
            .unwrap();
            let calls = Rc::new(RefCell::new(Vec::new()));
            let session = MockSession {
                calls: calls.clone(),
                data: paths.data_dir.clone(),
                fail_step: None,
                checks: Cell::new(0),
            };
            let result = execute_inner(
                paths.clone(),
                Selection::default(),
                || Ok(session),
                &mut |_| {},
            )
            .unwrap();
            let ExecutionOutcome::MoveToTarget(context) = result else {
                panic!("moving install must hand off")
            };
            assert_eq!(
                context.source_dir,
                std::fs::canonicalize(&paths.package_dir).unwrap()
            );
            assert_eq!(
                context.report.program_dir,
                std::fs::canonicalize(&paths.program_files_dir).unwrap()
            );
            assert_eq!(calls.borrow().last(), Some(&"finish"));
            assert!(paths.package_dir.join("installer.exe").is_file());
            assert!(Package::open(&paths.program_files_dir).is_ok());
            assert_eq!(
                DataRoot::from_path(&paths.data_dir)
                    .unwrap()
                    .read_runtime_config()
                    .unwrap(),
                Some(user_config)
            );
            assert!(paths.data_dir.join("user-sentinel").exists());
        }

        #[test]
        fn uninstall_uses_registered_path_without_requiring_an_install_payload() {
            let directory = TemporaryDirectory::new();
            let paths = fixture_paths(&directory);
            let registered = directory.path().join("registered");
            std::fs::create_dir_all(&registered).unwrap();
            let calls = Rc::new(RefCell::new(Vec::new()));
            let session = MockSession {
                calls: calls.clone(),
                data: paths.data_dir.clone(),
                fail_step: None,
                checks: Cell::new(0),
            };
            let mut paths = paths;
            paths.registered_program_dir = Some(registered.clone());
            let result = execute_inner(
                paths.clone(),
                Selection {
                    operation: Operation::Uninstall,
                    ..Selection::default()
                },
                || Ok(session),
                &mut |_| {},
            )
            .unwrap();
            let ExecutionOutcome::Completed(report) = result else {
                panic!("uninstall must finish in place")
            };
            assert_eq!(report.program_dir, registered);
            assert_eq!(*calls.borrow(), ["stop", "unregister", "refresh", "finish"]);
            assert!(paths.data_dir.join("user-sentinel").exists());
            assert!(!paths.package_dir.exists());
        }

        #[test]
        fn installation_errors_stop_without_retrying_lifecycle_operations() {
            for (step, message, expected_calls) in [
                (
                    PlanStep::RegisterTsf,
                    "registration fixture failure",
                    &["stop", "unregister", "deploy", "register"][..],
                ),
                (
                    PlanStep::EnableCurrentUser,
                    "enable fixture failure",
                    &["stop", "unregister", "deploy", "register", "enable"][..],
                ),
                (
                    PlanStep::VerifyInstallation,
                    "verification fixture failure",
                    &["stop", "unregister", "deploy", "register", "enable", "verify"][..],
                ),
            ] {
                let directory = TemporaryDirectory::new();
                let paths = fixture_paths(&directory);
                make_package(&paths.package_dir);
                let calls = Rc::new(RefCell::new(Vec::new()));
                let session = MockSession {
                    calls: calls.clone(),
                    data: paths.data_dir.clone(),
                    fail_step: Some(step),
                    checks: Cell::new(0),
                };
                let error = execute_inner(
                    paths.clone(),
                    Selection::default(),
                    || Ok(session),
                    &mut |_| {},
                )
                .unwrap_err();
                assert!(error.to_string().contains(step.label()));
                assert!(error.to_string().contains(message));
                assert_eq!(*calls.borrow(), expected_calls);
                assert!(paths.program_files_dir.join("yivacy-ui.exe").is_file());
                assert!(paths.package_dir.join("installer.exe").exists());
            }
        }

        #[test]
        fn second_resource_check_failure_stops_before_deploying_program_files() {
            let directory = TemporaryDirectory::new();
            let paths = fixture_paths(&directory);
            make_package(&paths.package_dir);
            let calls = Rc::new(RefCell::new(Vec::new()));
            let session = MockSession {
                calls: calls.clone(),
                data: paths.data_dir.clone(),
                fail_step: Some(PlanStep::CheckResources),
                checks: Cell::new(0),
            };
            let error = execute_inner(
                paths.clone(),
                Selection::default(),
                || Ok(session),
                &mut |_| {},
            )
            .unwrap_err();
            assert!(error.to_string().contains(PlanStep::CheckResources.label()));
            assert!(error.to_string().contains("Editor (PID 123)"));
            assert_eq!(*calls.borrow(), ["stop"]);
            assert!(!paths.program_files_dir.exists());
            assert!(paths.data_dir.join("user-sentinel").is_file());
        }

        #[cfg(windows)]
        #[test]
        fn occupied_deployment_target_keeps_registration_and_user_data() {
            use std::os::windows::fs::OpenOptionsExt;
            let directory = TemporaryDirectory::new();
            let paths = fixture_paths(&directory);
            make_package(&paths.package_dir);
            make_package(&paths.program_files_dir);
            let _occupied = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(paths.program_files_dir.join("installer.exe"))
                .unwrap();
            let calls = Rc::new(RefCell::new(Vec::new()));
            let session = MockSession {
                calls: calls.clone(),
                data: paths.data_dir.clone(),
                fail_step: None,
                checks: Cell::new(0),
            };
            let result = execute_inner(
                paths.clone(),
                Selection {
                    data_policy: DataPolicy::Clear,
                    ..Selection::default()
                },
                || Ok(session),
                &mut |_| {},
            );
            let error = result.unwrap_err();
            assert!(error
                .to_string()
                .contains(PlanStep::CopyProgramFiles.label()));
            assert_eq!(*calls.borrow(), ["stop", "unregister", "deploy"]);
            assert!(paths.data_dir.join("user-sentinel").is_file());
        }
    };
    (package_fixture) => {
        use crate::payload::REQUIRED_FILES;
        use sha2::{Digest, Sha256};
        use std::collections::BTreeMap;
        use std::sync::atomic::{AtomicU64, Ordering};

        /// Valid bundled source: five rows, one header, no diagnostics.
        const DICTIONARY_FIXTURE: &str = "name: fixture\nversion: \"1\"\nsort: by_weight\ncolumns: [text, code, weight]\n...\n输入法\tshurufa\t120\n输入\tshuru\t100\n书\tshu\t100\n数\tshu\t90\n树\tshu\t80\n";

        static TEMP_SEQUENCE: AtomicU64 = AtomicU64::new(1);

        struct TemporaryDirectory(PathBuf);

        impl TemporaryDirectory {
            fn new() -> Self {
                let path = std::env::temp_dir().join(format!(
                    "yivacy-installer-fixture-{}-{}-{}",
                    module_path!().replace("::", "-"),
                    std::process::id(),
                    TEMP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::create_dir_all(&path).unwrap();
                Self(path)
            }

            fn path(&self) -> &Path {
                &self.0
            }
        }

        impl Drop for TemporaryDirectory {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        fn make_package(root: &Path) -> BTreeMap<String, Vec<u8>> {
            std::fs::create_dir_all(root).unwrap();
            let mut entries = Vec::new();
            let mut contents = BTreeMap::new();
            for path in REQUIRED_FILES {
                let bytes = if path == yivacy_host::package::DEFAULT_DICTIONARY_SOURCE_PATH {
                    DICTIONARY_FIXTURE.as_bytes().to_vec()
                } else {
                    format!("payload fixture: {path}").into_bytes()
                };
                let file = root.join(path);
                std::fs::create_dir_all(file.parent().unwrap()).unwrap();
                std::fs::write(&file, &bytes).unwrap();
                entries.push(serde_json::json!({
                    "part": "fixture",
                    "path": path,
                    "bytes": bytes.len() as u64,
                    "sha256": format!("{:x}", Sha256::digest(&bytes)),
                }));
                contents.insert(path.to_owned(), bytes);
            }
            let manifest = serde_json::json!({
                "product": "Yivacy IME",
                "app_version": "0.12.0",
                "engine_version": "0.9.1",
                "profile": "fixture",
                "built_ms": 1,
                "built_utc": "2026-10-30T00:00:00Z",
                "git_head": null,
                "git_dirty": false,
                "files": entries,
            });
            std::fs::write(
                root.join("manifest.json"),
                serde_json::to_vec_pretty(&manifest).unwrap(),
            )
            .unwrap();
            contents
        }
    };
    (payload) => {
        use super::*;
        tests!(package_fixture);

        #[test]
        fn open_rejects_corrupt_hashes_and_unsafe_manifest_paths() {
            let temporary = TemporaryDirectory::new();
            let source = temporary.path().join("source");
            make_package(&source);

            let package = Package::open(&source).unwrap();
            std::fs::write(source.join("yivacy-server.exe"), b"corrupt").unwrap();
            let error = Package::open(&source).unwrap_err();
            assert!(error.to_string().contains("yivacy-server.exe"));
            let target = temporary.path().join("target");
            let error = package.deploy_to(&target).unwrap_err();
            assert!(error.to_string().contains("yivacy-server.exe"));
            assert!(!target.join(MANIFEST_FILE).exists());

            let source = temporary.path().join("unsafe");
            make_package(&source);
            let manifest_path = source.join(MANIFEST_FILE);
            let mut manifest: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
            manifest["files"][0]["path"] = serde_json::Value::String("../escaped.exe".to_owned());
            std::fs::write(
                &manifest_path,
                serde_json::to_vec_pretty(&manifest).unwrap(),
            )
            .unwrap();
            let error = Package::open(&source).unwrap_err();
            assert!(error.to_string().contains("manifest path"));
            drop(package);
        }

        #[test]
        fn deploy_copies_only_manifested_payload_and_preserves_other_files() {
            let temporary = TemporaryDirectory::new();
            let source = temporary.path().join("source");
            let contents = make_package(&source);
            std::fs::write(source.join("notes.txt"), b"keep source extra").unwrap();
            let target = temporary.path().join("program");
            std::fs::create_dir_all(&target).unwrap();
            std::fs::write(target.join("install.ps1"), b"old installer").unwrap();
            std::fs::write(target.join("uninstall.ps1"), b"old uninstaller").unwrap();
            std::fs::write(target.join("local-notes.txt"), b"keep target extra").unwrap();

            let package = Package::open(&source).unwrap();
            assert_eq!(
                package.validate_destination(&source).unwrap(),
                package.root().to_path_buf()
            );
            assert!(package
                .validate_destination(&source.join("nested-target"))
                .is_err());
            package.deploy_to(&target).unwrap();

            let deployed = Package::open(&target).unwrap();
            assert_eq!(
                deployed.manifest_bytes,
                std::fs::read(target.join(MANIFEST_FILE)).unwrap()
            );
            for path in REQUIRED_FILES {
                assert_eq!(std::fs::read(target.join(path)).unwrap(), contents[path]);
            }
            assert!(target.join("install.ps1").exists());
            assert!(target.join("uninstall.ps1").exists());
            assert_eq!(
                std::fs::read(target.join("local-notes.txt")).unwrap(),
                b"keep target extra"
            );
            assert_eq!(
                std::fs::read(source.join("notes.txt")).unwrap(),
                b"keep source extra"
            );
        }

        #[cfg(unix)]
        #[test]
        fn destination_validation_rejects_package_entries_that_escape_through_a_link() {
            use std::os::unix::fs::symlink;

            let temporary = TemporaryDirectory::new();
            let source = temporary.path().join("source");
            make_package(&source);
            let package = Package::open(&source).unwrap();
            let target = temporary.path().join("program");
            let outside = temporary.path().join("outside");
            std::fs::create_dir_all(&target).unwrap();
            std::fs::create_dir_all(&outside).unwrap();
            symlink(&outside, target.join("assets")).unwrap();

            assert!(package.validate_destination(&target).is_err());
            assert_eq!(std::fs::read_dir(outside).unwrap().count(), 0);
        }

        fn install_bundled_resources(root: &DataRoot, package_root: &Path) {
            let mut transaction = root.transaction();
            yivacy_host::InstalledResources::load_from_package(package_root)
                .unwrap()
                .install(&mut transaction)
                .unwrap();
            let report = yivacy_rime_import::build_directory(&root.dictionary_dir()).unwrap();
            let manifest = serde_json::to_vec_pretty(&report.manifest).unwrap();
            transaction
                .write_dictionary_build(report.dictionary.to_image_bytes(), &manifest)
                .unwrap();
        }

        #[test]
        fn default_resources_install_the_source_and_its_build_outputs() {
            let temporary = TemporaryDirectory::new();
            let package_root = temporary.path().join("package");
            let contents = make_package(&package_root);
            let package = Package::open(&package_root).unwrap();
            let root_path = temporary.path().join("data");
            let root = DataRoot::from_path(&root_path).unwrap();
            assert_eq!(REQUIRED_FILES.len(), 13);

            install_bundled_resources(&root, package.root());
            let source = root.dictionary_source_path("yivacyime.dict.yaml").unwrap();
            let cache = root.dictionary_cache();
            let manifest_path = root.dictionary_manifest();
            assert_eq!(
                std::fs::read(&source).unwrap(),
                contents[yivacy_host::package::DEFAULT_DICTIONARY_SOURCE_PATH]
            );
            assert_eq!(&std::fs::read(&cache).unwrap()[..4], b"YVDI");
            let manifest: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&manifest_path).unwrap()).unwrap();
            assert_eq!(manifest["total_rows"], 5);
            assert_eq!(
                root.read_runtime_config().unwrap(),
                Some(yivacy_host::RuntimeConfig::default())
            );
            assert_eq!(
                std::fs::read(root.emoji_overrides_path()).unwrap(),
                contents[yivacy_host::package::DEFAULT_EMOJI_PATH]
            );

            std::fs::write(&source, b"user-edited source").unwrap();
            std::fs::write(&cache, b"user-edited cache").unwrap();
            let mut user_config = yivacy_host::RuntimeConfig::default();
            user_config.log_level = "info".to_owned();
            std::fs::write(
                root.desired_config_path(),
                serde_json::to_vec_pretty(&user_config).unwrap(),
            )
            .unwrap();
            std::fs::write(root.emoji_overrides_path(), b"user emoji").unwrap();
            install_bundled_resources(&root, package.root());

            assert_eq!(
                std::fs::read(&source).unwrap(),
                contents[yivacy_host::package::DEFAULT_DICTIONARY_SOURCE_PATH]
            );
            assert_eq!(&std::fs::read(&cache).unwrap()[..4], b"YVDI");
            assert_eq!(
                root.read_runtime_config().unwrap(),
                Some(user_config)
            );
            assert_eq!(
                std::fs::read(root.emoji_overrides_path()).unwrap(),
                b"user emoji"
            );
        }

        #[test]
        fn profile_roots_and_their_ancestors_are_rejected_without_clearing() {
            let temporary = TemporaryDirectory::new();
            let package = temporary.path().join("package");
            let program = temporary.path().join("program");
            for variable in ["USERPROFILE", "HOME", "LOCALAPPDATA"] {
                if let Some(value) = std::env::var_os(variable) {
                    let protected = resolve_absolute(Path::new(&value)).unwrap();
                    for path in std::iter::once(protected.as_path()).chain(protected.parent()) {
                        let data = DataRoot::from_path(path).unwrap();
                        let error =
                            validate_data_clear(&data, &[package.clone(), program.clone()]).unwrap_err();
                        assert!(error.to_string().contains("refusing to clear"));
                    }
                }
            }
        }

        #[test]
        fn clear_data_respects_boundaries_and_allows_a_separate_program_subdirectory() {
            let temporary = TemporaryDirectory::new();
            let package_root = temporary.path().join("source");
            make_package(&package_root);
            let program_root = temporary.path().join("program");
            Package::open(&package_root)
                .unwrap()
                .deploy_to(&program_root)
                .unwrap();

            let data_path = program_root.join("runtime/data");
            std::fs::create_dir_all(&data_path).unwrap();
            std::fs::write(data_path.join("user.db"), b"user data").unwrap();
            let data_root = DataRoot::from_path(&data_path).unwrap();
            validate_data_clear(&data_root, &[package_root.clone(), program_root.clone()]).unwrap();
            clear_data(&mut data_root.transaction(), &[package_root.clone(), program_root.clone()]).unwrap();
            assert!(data_path.is_dir());
            assert_eq!(std::fs::read_dir(&data_path).unwrap().count(), 0);

            let package_parent = DataRoot::from_path(temporary.path()).unwrap();
            assert!(validate_data_clear(
                &package_parent,
                &[package_root.clone(), program_root.clone()]
            )
            .is_err());
            assert!(program_root.join("yivacy-server.exe").is_file());

            let package_assets = DataRoot::from_path(program_root.join("assets")).unwrap();
            assert!(validate_data_clear(
                &package_assets,
                &[package_root.clone(), program_root.clone()]
            )
            .is_err());

            let missing = DataRoot::from_path(temporary.path().join("missing-data")).unwrap();
            clear_data(&mut missing.transaction(), &[package_root.clone(), program_root.clone()]).unwrap();
            assert!(!missing.path().exists());
        }

        #[cfg(unix)]
        #[test]
        fn clear_data_resolves_parent_components_after_directory_symlinks() {
            use std::os::unix::fs::symlink;

            let temporary = TemporaryDirectory::new();
            let package_root = temporary.path().join("source");
            make_package(&package_root);
            let program_root = temporary.path().join("program");
            std::fs::create_dir_all(&program_root).unwrap();

            let symlink_target = package_root.join("nested");
            std::fs::create_dir_all(&symlink_target).unwrap();
            let alias_directory = temporary.path().join("other");
            std::fs::create_dir_all(&alias_directory).unwrap();
            let alias = alias_directory.join("alias");
            symlink(&symlink_target, &alias).unwrap();

            let data_root = DataRoot::from_path(alias.join("..")).unwrap();
            assert!(
                validate_data_clear(&data_root, &[package_root.clone(), program_root.clone()]).is_err()
            );
        }

        #[cfg(unix)]
        #[test]
        fn clear_data_removes_a_link_without_following_its_target() {
            use std::os::unix::fs::symlink;

            let temporary = TemporaryDirectory::new();
            let package_root = temporary.path().join("source");
            make_package(&package_root);
            let program_root = temporary.path().join("program");
            std::fs::create_dir_all(&program_root).unwrap();
            let data_path = temporary.path().join("data");
            std::fs::create_dir_all(&data_path).unwrap();
            let outside = temporary.path().join("outside");
            std::fs::create_dir_all(&outside).unwrap();
            std::fs::write(outside.join("keep.txt"), b"preserve outside data").unwrap();
            symlink(&outside, data_path.join("linked-directory")).unwrap();

            let data_root = DataRoot::from_path(&data_path).unwrap();
            clear_data(&mut data_root.transaction(), &[package_root.clone(), program_root.clone()]).unwrap();

            assert!(outside.join("keep.txt").is_file());
            assert_eq!(std::fs::read_dir(&data_path).unwrap().count(), 0);
        }

        #[test]
        fn cleanup_source_is_selective_and_can_resume_after_partial_cleanup() {
            let temporary = TemporaryDirectory::new();
            let source = temporary.path().join("source");
            make_package(&source);
            std::fs::write(source.join("notes.txt"), b"keep this unrelated file").unwrap();
            std::fs::write(source.join("install.ps1"), b"retired installer").unwrap();
            std::fs::write(source.join("uninstall.ps1"), b"retired uninstaller").unwrap();
            let target = temporary.path().join("program");
            Package::open(&source).unwrap().deploy_to(&target).unwrap();
            let installed = Package::open(&target).unwrap();

            let removed_early = source.join("yivacy.exe");
            std::fs::remove_file(&removed_early).unwrap();
            let changed = source.join("yivacy-ui.exe");
            let original = std::fs::read(&changed).unwrap();
            std::fs::write(&changed, b"modified by user").unwrap();
            let error = installed.cleanup_source(&source).unwrap_err();
            assert!(error.to_string().contains("yivacy-ui.exe"));
            assert!(!removed_early.exists());
            assert!(changed.is_file());
            assert!(source.join("yivacy-server.exe").is_file());

            std::fs::write(&changed, original).unwrap();
            installed.cleanup_source(&source).unwrap();
            installed.cleanup_source(&source).unwrap();
            assert!(!source.join(MANIFEST_FILE).exists());
            for path in REQUIRED_FILES {
                assert!(!source.join(path).exists());
            }
            assert_eq!(
                std::fs::read(source.join("notes.txt")).unwrap(),
                b"keep this unrelated file"
            );
            assert!(source.join("install.ps1").exists());
            assert!(source.join("uninstall.ps1").exists());
        }
    };
    (platform) => {
        use super::*;

        #[test]
        fn mapped_dll_child() {
            use std::io::Read;
            let Some(path) = std::env::var_os("YIVACY_TEST_MAPPED_DLL") else { return; };
            let path = PathBuf::from(path);
            let name = wide_os(path.as_os_str());
            let module = unsafe { windows::Win32::System::LibraryLoader::LoadLibraryExW(PCWSTR(name.as_ptr()), None, windows::Win32::System::LibraryLoader::DONT_RESOLVE_DLL_REFERENCES) }.unwrap();
            std::fs::write(path.with_extension("ready"), b"ready").unwrap();
            let _ = std::io::stdin().read(&mut [0u8; 1]);
            unsafe { windows::Win32::Foundation::FreeLibrary(module) }.unwrap();
        }

        #[test]
        fn restart_manager_reports_a_mapped_dll_and_allows_recheck_after_release() {
            use std::io::Write;
            let root = std::env::temp_dir().join(format!("yivacy-rm-{}", std::process::id()));
            std::fs::create_dir_all(&root).unwrap();
            let dll = root.join("yivacy_tsf.dll");
            let system = PathBuf::from(std::env::var_os("WINDIR").unwrap()).join("System32/version.dll");
            std::fs::copy(system, &dll).unwrap();
            let mut child = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "platform::windows_platform::tests::mapped_dll_child"])
                .env("YIVACY_TEST_MAPPED_DLL", &dll).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null())
                .creation_flags(CREATE_NO_WINDOW.0).spawn().unwrap();
            let deadline = Instant::now() + Duration::from_secs(5);
            while !dll.with_extension("ready").exists() {
                if Instant::now() >= deadline { let _ = child.kill(); panic!("DLL holder did not start"); }
                std::thread::sleep(Duration::from_millis(10));
            }
            let result = check_resources(std::slice::from_ref(&dll), &[]);
            child.stdin.take().unwrap().write_all(b"x").unwrap();
            assert!(child.wait().unwrap().success());
            let error = result.unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
            assert!(error.to_string().contains("PID"));
            check_resources(&[dll], &[]).unwrap();
            std::fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn shell_launches_an_ordinary_executable_and_returns_its_process() {
            let image = std::env::current_exe().unwrap();
            let process = launch_shell_process(&image, OsStr::new("--list"), "open").unwrap();
            assert_eq!(
                unsafe { WaitForSingleObject(raw_handle(&process), 5000) },
                WAIT_OBJECT_0
            );
            let mut exit_code = u32::MAX;
            unsafe {
                windows::Win32::System::Threading::GetExitCodeProcess(
                    raw_handle(&process),
                    &mut exit_code,
                )
            }
            .unwrap();
            assert_eq!(exit_code, 0);
        }

        #[test]
        fn worker_and_move_arguments_round_trip_through_windows_parsing() {
            use windows::Win32::{
                Foundation::{LocalFree, HLOCAL},
                UI::Shell::CommandLineToArgvW,
            };
            let expected = [
                OsString::from(r"C:\路径 with spaces\installer.exe"),
                OsString::from("--finish-move"),
                OsString::from(r#"{"source_dir":"G:\\source folder\\","text":"\"quoted\""}"#),
                OsString::from(""),
                OsString::from(r"C:\trailing slash\"),
            ];
            let arguments = wide_os(&quote_arguments(&expected));
            let mut count = 0;
            let parsed = unsafe { CommandLineToArgvW(PCWSTR(arguments.as_ptr()), &mut count) };
            assert!(!parsed.is_null());
            let actual = unsafe { std::slice::from_raw_parts(parsed, count as usize) }
                .iter()
                .map(|argument| OsString::from(unsafe { argument.to_string() }.unwrap()))
                .collect::<Vec<_>>();
            let _ = unsafe { LocalFree(Some(HLOCAL(parsed.cast()))) };
            assert_eq!(actual, expected);
        }

        #[test]
        fn runtime_image_matches_its_canonical_root_and_excludes_subdirectories() {
            let image = std::env::current_exe().unwrap();
            let parent = image.parent().unwrap();
            let root = std::fs::canonicalize(parent).unwrap();
            assert!(runtime_image_in_roots(&image, std::slice::from_ref(&root)));
            assert!(!runtime_image_in_roots(
                &parent.join("other").join("yivacy-server.exe"),
                std::slice::from_ref(&root)
            ));
            assert!(!runtime_image_in_roots(&image, &[parent.join("other")]));
        }

        #[test]
        fn generated_worker_pipe_connects_and_verifies_its_actual_process_image() {
            let name = unique_worker_pipe_name(std::process::id());
            let server_name = name.clone();
            let accept = std::thread::spawn(move || {
                PipeStream::server_for_admin_worker(&server_name, true, Duration::from_secs(3)).unwrap()
            });
            let client = PipeStream::connect(&name, Duration::from_secs(3)).unwrap();
            let _server = accept.join().unwrap();
            assert_eq!(client.server_process_id().unwrap(), std::process::id());
            let image = std::env::current_exe().unwrap();
            verify_pipe_image(&client, &image).unwrap();
            let expected = image.with_file_name("yivacy-server.exe");
            let error = verify_pipe_image(&client, &expected).unwrap_err();
            assert!(error.to_string().contains("yivacy-server.exe"));
        }

        #[test]
        fn process_enumeration_finds_the_current_image_with_query_access() {
            let image = std::env::current_exe().unwrap();
            let name = image.file_name().unwrap().to_str().unwrap();
            let session = process_session_id(std::process::id()).unwrap();
            let found = matching_processes(session, &[name], |path| same_path(path, &image)).unwrap();
            assert!(found
                .iter()
                .any(|process| unsafe { GetProcessId(raw_handle(&process.handle)) } == std::process::id()));
            assert!(matching_processes(session, &[name], |_| false)
                .unwrap()
                .is_empty());
        }

        #[test]
        fn app_container_acl_grants_inheritable_read_and_execute_access() {
            use windows::Win32::Foundation::{LocalFree, ERROR_SUCCESS, HLOCAL};
            use windows::Win32::Security::Authorization::{
                ConvertSecurityDescriptorToStringSecurityDescriptorW, GetNamedSecurityInfoW,
                SDDL_REVISION_1, SE_FILE_OBJECT,
            };
            use windows::Win32::Security::{DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR};

            let root = std::env::temp_dir().join(format!("yivacy-acl-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("assets")).unwrap();
            let dll = root.join("yivacy_tsf.dll");
            let icon = root.join("assets").join("logo.ico");
            std::fs::write(&dll, b"dll").unwrap();
            std::fs::write(&icon, b"ico").unwrap();

            grant_app_container_read_access(&root).unwrap();

            for target in [&root, &dll, &icon] {
                let wide = wide_os(target.as_os_str());
                let mut descriptor = PSECURITY_DESCRIPTOR::default();
                let status = unsafe {
                    GetNamedSecurityInfoW(
                        PCWSTR(wide.as_ptr()),
                        SE_FILE_OBJECT,
                        DACL_SECURITY_INFORMATION,
                        None,
                        None,
                        None,
                        None,
                        &mut descriptor,
                    )
                };
                assert_eq!(status, ERROR_SUCCESS);
                let mut sddl = PWSTR::null();
                unsafe {
                    ConvertSecurityDescriptorToStringSecurityDescriptorW(
                        descriptor,
                        SDDL_REVISION_1,
                        DACL_SECURITY_INFORMATION,
                        &mut sddl,
                        None,
                    )
                }
                .unwrap();
                let text = String::from_utf16_lossy(unsafe { sddl.as_wide() });
                unsafe {
                    LocalFree(Some(HLOCAL(sddl.0.cast())));
                    LocalFree(Some(HLOCAL(descriptor.0)));
                }
                assert!(text.contains("AC"), "expected ALL APPLICATION PACKAGES ACE on {}: {text}", target.display());
                assert!(
                    text.contains("S-1-15-2-2"),
                    "expected ALL RESTRICTED APPLICATION PACKAGES ACE on {}: {text}",
                    target.display()
                );
            }

            std::fs::remove_dir_all(&root).unwrap();
        }

        #[test]
        fn failed_finish_closes_the_pipe_and_can_be_called_twice() {
            let name = unique_worker_pipe_name(std::process::id());
            let client_name = name.clone();
            let peer = std::thread::spawn(move || {
                let mut pipe = PipeStream::connect(&client_name, Duration::from_secs(3)).unwrap();
                assert!(matches!(
                    read_packet(&mut pipe).unwrap(),
                    WorkerPacket::Finish
                ));
                write_frame_timeout(&mut pipe, b"invalid response", IPC_TIMEOUT).unwrap();
                assert!(read_frame_timeout(&mut pipe, IPC_TIMEOUT)
                    .unwrap()
                    .is_none());
            });
            let pipe = PipeStream::server_for_admin_worker(&name, true, Duration::from_secs(3)).unwrap();
            let child = Command::new(std::env::current_exe().unwrap())
                .arg("--list")
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(CREATE_NO_WINDOW.0)
                .spawn()
                .unwrap();
            let mut session = PlatformSession {
                pipe: Some(pipe),
                worker_process: child.into(),
            };
            assert!(session.finish().is_err());
            assert!(session.pipe.is_none());
            session.finish().unwrap();
            peer.join().unwrap();
        }
    };
    (ui) => {
        use super::*;
        use crate::plan::PlanStep;
        use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
        use ratatui::{backend::TestBackend, Terminal};
        use std::io;

        fn test_paths() -> InstallerPaths {
            InstallerPaths {
                package_dir: r"G:\Others\YivacyIME\artifacts".into(),
                program_files_dir: r"C:\Program Files\YivacyIME".into(),
                data_dir: r"C:\Users\user\AppData\Local\YivacyIME".into(),
                registered_program_dir: None,
            }
        }

        fn render_80x24(app: &App) -> String {
            let backend = TestBackend::new(80, 24);
            let mut terminal = Terminal::new(backend).unwrap();
            terminal.draw(|frame| app.draw(frame)).unwrap();
            terminal.backend().to_string()
        }

        #[test]
        fn selection_keys_change_values_and_open_then_return_from_plan() {
            let mut app = App::new(test_paths());
            assert_eq!(app.selection.operation, Operation::Install);
            assert_eq!(app.selection.location, InstallLocation::ProgramFiles);
            assert_eq!(app.selection.data_policy, DataPolicy::Preserve);

            app.handle_key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE));
            assert_eq!(app.selection.operation, Operation::Uninstall);

            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
            app.handle_key(KeyEvent::new(KeyCode::Char(' '), KeyModifiers::NONE));
            assert_eq!(app.selection.location, InstallLocation::CurrentDirectory);

            app.handle_key(KeyEvent::new(KeyCode::Tab, KeyModifiers::NONE));
            app.handle_key(KeyEvent::new(KeyCode::Left, KeyModifiers::NONE));
            assert_eq!(app.selection.data_policy, DataPolicy::Clear);

            app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
            assert_eq!(app.screen, Screen::Plan);
            app.handle_key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE));
            assert_eq!(app.screen, Screen::Selection);
        }

        #[test]
        fn selection_layout_shows_paths_and_plan_action_at_80_by_24() {
            let app = App::new(test_paths());
            let rendered = render_80x24(&app);

            assert!(rendered.contains(r"C:\Program Files\YivacyIME"));
            assert!(rendered.contains(r"C:\Users\user\AppData\Local\YivacyIME"));
            assert!(rendered.contains("查看计划"));
        }

        #[test]
        fn confirmation_page_does_not_start_execution_and_emphasizes_clear() {
            let mut app = App::new(test_paths());
            app.selection.data_policy = DataPolicy::Clear;

            app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));

            assert_eq!(app.screen, Screen::Plan);
            assert!(app.receiver.is_none());
            let rendered = render_80x24(&app);
            assert!(rendered.contains("确认安装计划"));
            assert!(rendered.contains("清空（永久删除）"));
            assert!(rendered.contains("警告：将永久删除"));
            assert!(rendered.contains("Enter 开始执行"));
        }

        #[test]
        fn plan_page_scroll_reaches_the_last_step_at_80_by_24() {
            let mut app = App::new(test_paths());
            app.selection.data_policy = DataPolicy::Clear;
            app.screen = Screen::Plan;
            let plan = app.selection.plan(app.paths.as_ref().unwrap());
            let last_step = plan.steps.last().unwrap().label();
            // At 80x24 the plan body shows 16 rows; three path/data rows and the
            // clear-data warning leave a fixed number of visible step rows, so the
            // scroll that reveals the last step grows with the step count.
            const VISIBLE_STEP_ROWS: usize = 12;
            let required_scroll = plan.steps.len().saturating_sub(VISIBLE_STEP_ROWS);

            app.handle_key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE));

            let rendered = render_80x24(&app);
            assert!(usize::from(app.plan_scroll) >= required_scroll);
            assert!(rendered.contains(last_step));
            assert!(rendered.contains("PgUp/PgDn 查看步骤"));
        }

        #[test]
        fn uninstall_plan_uses_an_uninstall_title() {
            let mut app = App::new(test_paths());
            app.selection.operation = Operation::Uninstall;
            app.screen = Screen::Plan;

            assert!(render_80x24(&app).contains("确认卸载计划"));
        }

        #[test]
        fn execution_screen_ignores_quit_and_interrupt_keys() {
            let mut app = App::new(test_paths());
            app.screen = Screen::Executing;

            app.handle_key(KeyEvent::new(KeyCode::Char('q'), KeyModifiers::NONE));
            app.handle_key(KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL));

            assert_eq!(app.screen, Screen::Executing);
            assert!(app.exit.is_none());
        }

        #[test]
        fn completed_result_renders_at_80_by_24() {
            let paths = test_paths();
            let mut app = App::new(paths.clone());
            app.screen = Screen::Executing;
            app.handle_worker_message(WorkerMessage::Finished(Ok(ExecutionOutcome::Completed(
                ExecutionReport {
                    operation: Operation::Install,
                    program_dir: paths.program_files_dir,
                    data_dir: paths.data_dir,
                    messages: vec!["安装检查完成".to_owned()],
                },
            ))));

            let rendered = render_80x24(&app);
            assert!(rendered.contains("安装完成"));
            assert!(rendered.contains(r"C:\Program Files\YivacyIME"));
            assert!(rendered.contains("安装检查完成"));
            assert_eq!(
                app.paths.as_ref().unwrap().registered_program_dir.as_ref(),
                Some(&test_paths().program_files_dir)
            );
        }

        #[test]
        fn failed_result_renders_the_error_at_80_by_24() {
            let mut app = App::new(test_paths());
            app.screen = Screen::Executing;
            app.progress.push_back(ExecutionProgress {
                step: PlanStep::CopyProgramFiles,
                message: "正在复制程序文件".to_owned(),
            });
            app.handle_worker_message(WorkerMessage::Finished(Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                r"复制程序文件到 C:\Program Files\YivacyIME 失败",
            ))));

            let rendered = render_80x24(&app);
            assert!(rendered.contains("执行失败"));
            assert!(rendered.contains("复制程序文件到"));
            assert!(!rendered.contains("安装完成"));
        }

        #[test]
        fn failed_source_cleanup_shows_retry_and_completed_target() {
            let paths = test_paths();
            let mut app = App::for_move_finish(MoveCompletion {
                source_dir: paths.package_dir,
                parent_pid: 42,
                report: ExecutionReport {
                    operation: Operation::Install,
                    program_dir: paths.program_files_dir,
                    data_dir: paths.data_dir,
                    messages: Vec::new(),
                },
            });
            app.handle_worker_message(WorkerMessage::Finished(Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "源安装包仍被占用",
            ))));

            let rendered = render_80x24(&app);
            assert!(rendered.contains("源包清理失败"));
            assert!(rendered.contains("目标安装已完成，源文件清理尚未完成"));
            assert!(rendered.contains(r"C:\Program Files\YivacyIME"));
            assert!(rendered.contains("Enter 重试清理"));
            assert!(rendered.contains("源安装包仍被占用"));
            assert!(!rendered.contains("安装完成"));
        }
    };

}
