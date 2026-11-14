macro_rules! yivacy_tests {
    (blocking_tasks) => {
        #[test]
        fn blocking_tasks_preserve_values_business_errors_and_task_codes() {
            use crate::error::UiError;
            use crate::settings::run_blocking;
            use tauri::async_runtime::block_on;

            assert_eq!(block_on(run_blocking("task_failed", || 42)).unwrap(), 42);
            let business = block_on(run_blocking("task_failed", || {
                Err::<(), _>(UiError::new("business_failed"))
            }))
            .unwrap()
            .unwrap_err();
            assert_eq!(business.code, "business_failed");
            let task = block_on(run_blocking("specific_task_failed", || {
                panic!("blocking task failed")
            }))
            .unwrap_err();
            assert_eq!(task.code, "specific_task_failed");
        }
    };
    (fixtures) => {
        pub(super) trait TestDataRootConfigIo {
            fn write_runtime_config(&self, config: &yivacy_host::RuntimeConfig) -> Result<(), yivacy_host::ConfigError>;
            fn write_engine_parameters(&self, parameters: &yivacy_host::EngineConfig) -> Result<(), yivacy_host::ConfigError>;
        }

        impl TestDataRootConfigIo for yivacy_host::DataRoot {
            fn write_runtime_config(&self, config: &yivacy_host::RuntimeConfig) -> Result<(), yivacy_host::ConfigError> {
                let mut transaction = self.transaction();
                transaction.update_runtime_config(|stored| {
                    *stored = config.clone();
                    Ok::<(), yivacy_host::ConfigError>(())
                }).map(|_| ())
            }

            fn write_engine_parameters(&self, parameters: &yivacy_host::EngineConfig) -> Result<(), yivacy_host::ConfigError> {
                let mut transaction = self.transaction();
                transaction.update_engine_parameters(|stored| {
                    *stored = parameters.clone();
                    Ok::<(), yivacy_host::ConfigError>(())
                }).map(|_| ())
            }
        }
        use crate::settings::SettingsStateStore;
        use crate::ui_preferences::CandidateUiConfig;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicU64, Ordering};
        use yivacy_host::DataRoot;

        static NEXT_DICTIONARY_TEST: AtomicU64 = AtomicU64::new(1);

        pub(super) struct TemporaryDataRoot {
            pub(super) path: PathBuf,
            pub(super) root: DataRoot,
        }

        impl TemporaryDataRoot {
            pub(super) fn new() -> Self {
                let path = std::env::temp_dir().join(format!(
                    "yivacy-ui-dictionary-{}-{}-{}",
                    module_path!().replace("::", "-"),
                    std::process::id(),
                    NEXT_DICTIONARY_TEST.fetch_add(1, Ordering::Relaxed)
                ));
                let root = DataRoot::from_path(path.join("profile"))
                    .expect("temporary data root should be absolute");
                root.ensure_layout()
                    .expect("temporary data root should be created");
                Self { path, root }
            }
        }

        impl Drop for TemporaryDataRoot {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.path);
            }
        }

        pub(super) fn dictionary_settings(root: &DataRoot) -> SettingsStateStore {
            SettingsStateStore::for_root(root.clone())
        }

        #[allow(dead_code)]
        pub(super) fn dictionary_yaml(name: &str, rows: &[(&str, &str, i32)]) -> Vec<u8> {
            let mut text = format!(
                "---\nname: {name}\nversion: \"1\"\nsort: by_weight\ncolumns: [text, code, weight]\n...\n"
            );
            for (text_value, code, weight) in rows {
                text.push_str(&format!("{text_value}\t{code}\t{weight}\n"));
            }
            text.into_bytes()
        }

        #[allow(dead_code)]
        pub(super) fn valid_octagram_gram() -> Vec<u8> {
            let mut bytes = vec![0u8; 52];
            const FORMAT: &[u8] = b"Rime::Grammar/1.0";
            bytes[..FORMAT.len()].copy_from_slice(FORMAT);
            bytes[36..40].copy_from_slice(&2u32.to_le_bytes());
            bytes[40..44].copy_from_slice(&4i32.to_le_bytes());
            bytes[44..48].copy_from_slice(&0u32.to_le_bytes());
            bytes[48..52].copy_from_slice(&1u32.to_le_bytes());
            bytes
        }
    };
    (dictionary_management) => {
        use crate::settings::dictionaries::{
            import_dictionary_from_path, rebuild_dictionary, remove_dictionary,
            MAX_DICTIONARY_SOURCE_BYTES,
        };
        use crate::settings::tests::{dictionary_settings, dictionary_yaml, TemporaryDataRoot};

        fn install(
            temporary: &TemporaryDataRoot,
            file: &str,
            name: &str,
            rows: &[(&str, &str, i32)],
        ) {
            let source = temporary.path.join(file);
            std::fs::write(&source, dictionary_yaml(name, rows)).expect("source should be written");
            import_dictionary_from_path(&temporary.root, &source).expect("valid source should import");
        }

        fn manifest(temporary: &TemporaryDataRoot) -> yivacy_rime_import::BuildManifest {
            let bytes =
                std::fs::read(temporary.root.dictionary_manifest()).expect("manifest should be readable");
            serde_json::from_slice(&bytes).expect("manifest should parse")
        }

        #[test]
        fn importing_a_dictionary_writes_the_source_and_rebuilds_the_cache() {
            let temporary = TemporaryDataRoot::new();
            let source = temporary.path.join("sample.dict.yaml");
            let contents = dictionary_yaml("sample", &[("词", "ci", 100)]);
            std::fs::write(&source, &contents).expect("source should be written");

            let updated = import_dictionary_from_path(&temporary.root, &source)
                .expect("valid source should import");

            let dictionaries = updated.dictionaries.as_ref().unwrap();
            assert_eq!(dictionaries.len(), 1);
            assert_eq!(dictionaries[0].file, "sample.dict.yaml");
            assert_eq!(dictionaries[0].name, "sample");
            assert_eq!(dictionaries[0].rows, Some(1));
            assert!(!dictionaries[0].stale);
            assert!(updated.octagram_models.is_some());
            assert_eq!(
                std::fs::read(temporary.root.dictionary_dir().join("sample.dict.yaml")).unwrap(),
                contents
            );
            assert!(temporary.root.dictionary_cache().is_file());
            let manifest = manifest(&temporary);
            assert_eq!(manifest.total_rows, 1);
            assert_eq!(manifest.files.len(), 1);
            assert_eq!(manifest.files[0].file, "sample.dict.yaml");
            assert_eq!(manifest.files[0].rows, 1);
            assert_eq!(
                dictionary_settings(&temporary.root)
                    .get()
                    .unwrap()
                    .dictionaries
                    .as_ref()
                    .unwrap()
                    .len(),
                1
            );
        }

        #[test]
        fn importing_a_source_with_an_error_diagnostic_rolls_back() {
            let temporary = TemporaryDataRoot::new();
            install(&temporary, "good.dict.yaml", "good", &[("词", "ci", 100)]);
            let cache = std::fs::read(temporary.root.dictionary_cache()).unwrap();
            let invalid = temporary.path.join("bad.dict.yaml");
            std::fs::write(
                &invalid,
                b"---\nname: bad\nuse_preset_vocabulary: true\n...\n",
            )
            .unwrap();

            let error = import_dictionary_from_path(&temporary.root, &invalid).unwrap_err();

            assert_eq!(error.code, "invalid_dictionary_source");
            assert!(!temporary.root.dictionary_dir().join("bad.dict.yaml").exists());
            assert_eq!(std::fs::read(temporary.root.dictionary_cache()).unwrap(), cache);
            assert_eq!(
                dictionary_settings(&temporary.root)
                    .get()
                    .unwrap()
                    .dictionaries
                    .unwrap()
                    .len(),
                1
            );
        }

        #[test]
        fn importing_a_source_that_cannot_be_parsed_rolls_back() {
            let temporary = TemporaryDataRoot::new();
            let invalid = temporary.path.join("binary.dict.yaml");
            std::fs::write(&invalid, [0xff, 0xfe, 0x00]).unwrap();

            let error = import_dictionary_from_path(&temporary.root, &invalid).unwrap_err();

            assert_eq!(error.code, "dictionary_build_failed");
            assert!(!temporary.root.dictionary_dir().join("binary.dict.yaml").exists());
            assert!(!temporary.root.dictionary_cache().exists());
        }

        #[test]
        fn invalid_and_oversized_files_are_rejected_before_writing() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            let wrong = temporary.path.join("sample.yaml");
            std::fs::write(&wrong, dictionary_yaml("sample", &[("词", "ci", 100)])).unwrap();
            assert_eq!(
                import_dictionary_from_path(&temporary.root, &wrong)
                    .unwrap_err()
                    .code,
                "invalid_dictionary_file"
            );

            let oversized = temporary.path.join("oversized.dict.yaml");
            std::fs::File::create(&oversized)
                .expect("oversized file should be created")
                .set_len(MAX_DICTIONARY_SOURCE_BYTES + 1)
                .expect("oversized file should be sparse");
            assert_eq!(
                import_dictionary_from_path(&temporary.root, &oversized)
                    .unwrap_err()
                    .code,
                "dictionary_file_too_large"
            );

            assert!(settings.get().unwrap().dictionaries.unwrap().is_empty());
            assert!(!temporary.root.dictionary_cache().exists());
        }

        #[test]
        fn importing_an_existing_file_name_is_rejected_before_writing() {
            let temporary = TemporaryDataRoot::new();
            install(&temporary, "sample.dict.yaml", "sample", &[("词", "ci", 100)]);
            let installed =
                std::fs::read(temporary.root.dictionary_dir().join("sample.dict.yaml")).unwrap();
            let replacement = temporary.path.join("sample.dict.yaml");
            std::fs::write(&replacement, dictionary_yaml("other", &[("字", "zi", 5)]))
                .expect("replacement should be written");

            let error = import_dictionary_from_path(&temporary.root, &replacement).unwrap_err();

            assert_eq!(error.code, "dictionary_already_exists");
            assert_eq!(
                std::fs::read(temporary.root.dictionary_dir().join("sample.dict.yaml")).unwrap(),
                installed
            );
            assert_eq!(manifest(&temporary).total_rows, 1);
        }

        #[test]
        fn removing_the_last_dictionary_deletes_the_source_and_rebuilds_an_empty_cache() {
            let temporary = TemporaryDataRoot::new();
            install(&temporary, "sample.dict.yaml", "sample", &[("词", "ci", 100)]);

            let updated = remove_dictionary(&temporary.root, "sample.dict.yaml")
                .expect("last dictionary should be removable");

            assert!(updated.dictionaries.as_ref().unwrap().is_empty());
            assert!(!temporary
                .root
                .dictionary_dir()
                .join("sample.dict.yaml")
                .exists());
            let manifest = manifest(&temporary);
            assert_eq!(manifest.total_rows, 0);
            assert!(manifest.files.is_empty());
            assert!(temporary.root.dictionary_cache().is_file());
        }

        #[test]
        fn removing_a_dictionary_deletes_the_source_and_rebuilds() {
            let temporary = TemporaryDataRoot::new();
            install(&temporary, "first.dict.yaml", "first", &[("词", "ci", 100)]);
            install(
                &temporary,
                "second.dict.yaml",
                "second",
                &[("字", "zi", 50), ("句", "ju", 20)],
            );
            assert_eq!(manifest(&temporary).total_rows, 3);

            let updated = remove_dictionary(&temporary.root, "first.dict.yaml")
                .expect("installed source should be removed");

            let dictionaries = updated.dictionaries.as_ref().unwrap();
            assert_eq!(dictionaries.len(), 1);
            assert_eq!(dictionaries[0].file, "second.dict.yaml");
            assert_eq!(dictionaries[0].rows, Some(2));
            assert!(!temporary
                .root
                .dictionary_dir()
                .join("first.dict.yaml")
                .exists());
            let manifest = manifest(&temporary);
            assert_eq!(manifest.total_rows, 2);
            assert_eq!(manifest.files.len(), 1);
            assert!(temporary.root.dictionary_cache().is_file());
            assert_eq!(
                remove_dictionary(&temporary.root, "first.dict.yaml")
                    .unwrap_err()
                    .code,
                "dictionary_not_found"
            );
        }

        #[test]
        fn sources_changed_outside_the_ui_are_stale_until_rebuilt() {
            let temporary = TemporaryDataRoot::new();
            install(&temporary, "sample.dict.yaml", "sample", &[("词", "ci", 100)]);
            std::fs::write(
                temporary.root.dictionary_dir().join("extra.dict.yaml"),
                dictionary_yaml("extra", &[("字", "zi", 50)]),
            )
            .unwrap();

            let listed = dictionary_settings(&temporary.root).get().unwrap();
            let dictionaries = listed.dictionaries.as_ref().unwrap();
            assert_eq!(
                dictionaries
                    .iter()
                    .map(|item| item.file.as_str())
                    .collect::<Vec<_>>(),
                ["extra.dict.yaml", "sample.dict.yaml"]
            );
            assert!(dictionaries
                .iter()
                .all(|item| item.stale && item.rows.is_none()));
            assert_eq!(dictionaries[0].name, "extra");

            let rebuilt = rebuild_dictionary(&temporary.root).expect("rebuild should succeed");
            let dictionaries = rebuilt.dictionaries.as_ref().unwrap();
            assert!(dictionaries.iter().all(|item| !item.stale));
            assert_eq!(
                dictionaries.iter().map(|item| item.rows).collect::<Vec<_>>(),
                [Some(1), Some(1)]
            );
            assert_eq!(dictionaries[0].name, "extra");
        }

        #[test]
        fn missing_dictionary_cache_marks_dictionaries_stale_even_when_manifest_matches() {
            let temporary = TemporaryDataRoot::new();
            std::fs::write(
                temporary.root.dictionary_dir().join("sample.dict.yaml"),
                dictionary_yaml("sample", &[("好", "hao", 100)]),
            )
            .unwrap();

            let built = rebuild_dictionary(&temporary.root).expect("initial build should succeed");
            assert!(built.dictionaries.as_ref().unwrap().iter().all(|item| !item.stale));
            assert!(temporary.root.dictionary_cache().is_file());

            std::fs::remove_file(temporary.root.dictionary_cache()).unwrap();

            let listed = dictionary_settings(&temporary.root).get().unwrap();
            let dictionaries = listed.dictionaries.as_ref().unwrap();
            assert_eq!(dictionaries.len(), 1);
            assert!(dictionaries[0].stale);
            assert_eq!(dictionaries[0].rows, None);

            let rebuilt = rebuild_dictionary(&temporary.root).expect("rebuild should succeed");
            let dictionaries = rebuilt.dictionaries.as_ref().unwrap();
            assert!(!dictionaries[0].stale);
            assert_eq!(dictionaries[0].rows, Some(1));
        }

        #[test]
        fn rebuilding_without_sources_writes_an_empty_cache() {
            let temporary = TemporaryDataRoot::new();

            let rebuilt = rebuild_dictionary(&temporary.root)
                .expect("rebuilding without sources should succeed");

            assert!(rebuilt.dictionaries.as_ref().unwrap().is_empty());
            let manifest = manifest(&temporary);
            assert_eq!(manifest.total_rows, 0);
            assert!(manifest.files.is_empty());
            assert!(temporary.root.dictionary_cache().is_file());
        }

        #[test]
        fn runtime_config_persists_without_protocol_version_or_dictionary_ids() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            settings
                .update_runtime_config(|config| {
                    config.log_level = "info".to_owned();
                    Ok(())
                })
                .expect("runtime config should persist");

            let raw: serde_json::Value = serde_json::from_slice(
                &std::fs::read(temporary.root.desired_config_path()).unwrap(),
            )
            .unwrap();
            assert!(raw.get("protocol_version").is_none());
            assert!(raw.get("dictionary_ids").is_none());

            let mut unsupported = raw;
            unsupported["protocol_version"] = serde_json::json!(1);
            std::fs::write(
                temporary.root.desired_config_path(),
                serde_json::to_vec_pretty(&unsupported).unwrap(),
            )
            .unwrap();
            assert_eq!(
                settings.get().unwrap_err().code,
                "runtime_config_read_failed"
            );
        }
    };

    (octagram_management) => {
        use crate::settings::catalog::discover_octagram_models;
        use crate::settings::octagram::{
            import_octagram_model_from_path, remove_octagram_model, set_octagram_model_enabled_at,
        };
        use crate::settings::SettingsState;

        use crate::settings::tests::{dictionary_settings, valid_octagram_gram, TemporaryDataRoot, TestDataRootConfigIo};

        fn import_test_gram(
            temporary: &TemporaryDataRoot,
            name: &str,
        ) -> SettingsState {
            let source = temporary.path.join(name);
            std::fs::write(&source, valid_octagram_gram()).expect("test grammar should be written");
            import_octagram_model_from_path(&temporary.root, &source)
                .expect("valid grammar should import")
        }

        #[test]
        fn importing_octagram_validates_then_saves_metadata_and_enables_atomically() {
            let temporary = TemporaryDataRoot::new();
            let source = temporary.path.join("sample.gram");
            let contents = valid_octagram_gram();
            std::fs::write(&source, &contents).expect("source grammar should be written");

            let updated = import_octagram_model_from_path(&temporary.root, &source)
                .expect("valid grammar should import");

            assert_eq!(updated.octagram_models.as_ref().unwrap().len(), 1);
            assert!(updated.dictionaries.is_none());
            let model = &updated.octagram_models.as_ref().unwrap()[0];
            assert_eq!(model.id, "import-1");
            assert_eq!(model.name, "sample");
            assert_eq!(model.bytes, contents.len() as u64);
            assert!(model.enabled);
            let installed = temporary.root.octagram_model(&model.id).unwrap();
            assert_eq!(std::fs::read(&installed).unwrap(), contents);
            let config = temporary.root.read_runtime_config().unwrap().unwrap();
            assert_eq!(config.octagram_model_id.as_deref(), Some("import-1"));
            let restored = discover_octagram_models(&temporary.root, config.octagram_model_id.as_deref());
            assert_eq!(
                restored.as_slice(),
                updated.octagram_models.as_ref().unwrap().as_slice()
            );
        }

        #[test]
        fn invalid_engine_settings_do_not_commit_an_octagram_import() {
            let temporary = TemporaryDataRoot::new();
            let source = temporary.path.join("sample.gram");
            std::fs::write(&source, valid_octagram_gram()).unwrap();
            temporary.root.write_runtime_config(&yivacy_host::RuntimeConfig::default()).unwrap();
            let config_bytes = std::fs::read(temporary.root.desired_config_path()).unwrap();
            let invalid_engine = b"invalid engine settings";
            std::fs::write(temporary.root.engine_parameters_path(), invalid_engine).unwrap();

            assert!(import_octagram_model_from_path(&temporary.root, &source).is_err());

            assert_eq!(std::fs::read(temporary.root.desired_config_path()).unwrap(), config_bytes);
            assert_eq!(std::fs::read(temporary.root.engine_parameters_path()).unwrap(), invalid_engine);
            assert!(!temporary.root.octagram_models_dir().join("import-1").exists());
        }

        #[test]
        fn importing_invalid_octagram_keeps_state_and_disk_unchanged() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            let source = temporary.path.join("invalid.gram");
            std::fs::write(&source, b"not a grammar").expect("invalid source should be written");
            let before = settings.get().unwrap();

            assert!(import_octagram_model_from_path(&temporary.root, &source).is_err());

            assert_eq!(
                serde_json::to_value(settings.get().unwrap()).unwrap(),
                serde_json::to_value(before).unwrap()
            );
            assert!(temporary.root.read_runtime_config().unwrap().is_none());
            assert!(std::fs::read_dir(temporary.root.octagram_models_dir())
                .unwrap()
                .next()
                .is_none());
        }

        #[test]
        fn removing_an_invalid_installed_octagram_model_is_available() {
            let temporary = TemporaryDataRoot::new();
            let path = temporary.root.octagram_model("import-1").unwrap();
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, b"invalid grammar").unwrap();
            temporary
                .root
                .write_runtime_config(&yivacy_host::RuntimeConfig {
                    octagram_model_id: Some("import-1".to_owned()),
                    ..Default::default()
                })
                .unwrap();

            let listed = discover_octagram_models(&temporary.root, Some("import-1"));
            assert_eq!(listed.len(), 1);
            assert_eq!(listed[0].id, "import-1");
            assert!(listed[0].enabled);

            let removed = remove_octagram_model(&temporary.root, "import-1").unwrap();

            assert!(removed.octagram_models.as_ref().unwrap().is_empty());
            assert!(!path.parent().unwrap().exists());
            assert!(temporary
                .root
                .read_runtime_config()
                .unwrap()
                .unwrap()
                .octagram_model_id
                .is_none());
        }

        #[test]
        fn disabling_an_active_octagram_model_without_a_file_clears_selection() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            let path = temporary.root.octagram_model("import-1").unwrap();
            let directory = path.parent().unwrap();
            std::fs::create_dir_all(directory).unwrap();
            temporary
                .root
                .write_runtime_config(&yivacy_host::RuntimeConfig {
                    octagram_model_id: Some("import-1".to_owned()),
                    ..Default::default()
                })
                .unwrap();

            let disabled = set_octagram_model_enabled_at(&settings, "import-1", false).unwrap();

            let models = disabled.octagram_models.as_ref().unwrap();
            assert_eq!(models.len(), 1);
            assert!(!models[0].enabled);
            assert!(temporary
                .root
                .read_runtime_config()
                .unwrap()
                .unwrap()
                .octagram_model_id
                .is_none());
        }

        #[test]
        fn enabling_is_exclusive_disabling_clears_selection_and_delete_removes_active_model() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            let first = import_test_gram(&temporary, "first.gram");
            assert_eq!(first.octagram_models.as_ref().unwrap()[0].id, "import-1");
            let second = import_test_gram(&temporary, "second.gram");
            assert_eq!(second.octagram_models.as_ref().unwrap().len(), 2);
            assert!(second
                .octagram_models.as_ref().unwrap()
                .iter()
                .any(|model| model.id == "import-2" && model.enabled));
            assert!(!second
                .octagram_models.as_ref().unwrap()
                .iter()
                .any(|model| model.id == "import-1" && model.enabled));

            let enabled = set_octagram_model_enabled_at(&settings, "import-1", true)
                .expect("another model should become active");
            assert_eq!(
                enabled
                    .octagram_models.as_ref().unwrap()
                    .iter()
                    .filter(|model| model.enabled)
                    .map(|model| model.id.as_str())
                    .collect::<Vec<_>>(),
                ["import-1"]
            );
            assert_eq!(
                temporary
                    .root
                    .read_runtime_config()
                    .unwrap()
                    .unwrap()
                    .octagram_model_id
                    .as_deref(),
                Some("import-1")
            );

            let disabled = set_octagram_model_enabled_at(&settings, "import-1", false)
                .expect("active model should disable");
            assert!(disabled.octagram_models.as_ref().unwrap().iter().all(|model| !model.enabled));
            assert_eq!(
                temporary
                    .root
                    .read_runtime_config()
                    .unwrap()
                    .unwrap()
                    .octagram_model_id,
                None
            );

            set_octagram_model_enabled_at(&settings, "import-2", true)
                .expect("second model should enable");
            let target = temporary.root.octagram_model("import-2").unwrap();
            let removed = remove_octagram_model(&temporary.root, "import-2")
                .expect("active model should delete");
            assert!(!target.parent().unwrap().exists());
            assert_eq!(
                temporary
                    .root
                    .read_runtime_config()
                    .unwrap()
                    .unwrap()
                    .octagram_model_id,
                None
            );
            assert_eq!(removed.octagram_models.as_ref().unwrap().len(), 1);
            assert!(!removed.octagram_models.as_ref().unwrap()[0].enabled);
        }

        #[test]
        fn failed_octagram_config_write_rolls_back_installed_model() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            let source = temporary.path.join("rollback.gram");
            std::fs::write(&source, valid_octagram_gram()).expect("source grammar should be written");
            std::fs::create_dir(temporary.root.desired_config_path())
                .expect("configuration target should block the atomic replacement");

            assert!(import_octagram_model_from_path(&temporary.root, &source).is_err());

            assert!(!temporary
                .root
                .octagram_models_dir()
                .join("import-1")
                .exists());
            assert!(settings.get().is_err());
        }
    };
    (system_settings) => {
        #[test]
        fn settings_changes_persist_wire_values_and_reject_invalid_updates() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            let appearance = CandidateUiConfig { candidates_per_page: 3, ..Default::default() };
            for change in [
                serde_json::json!({"type": "learning", "enabled": false}),
                serde_json::json!({"type": "log_level", "level": "debug"}),
                serde_json::json!({"type": "candidate_ui", "config": appearance}),
            ] {
                settings.apply(serde_json::from_value(change).unwrap()).unwrap();
            }
            let saved = serde_json::to_value(settings.get().unwrap()).unwrap();
            assert_eq!(saved["learning_enabled"], false);
            assert_eq!(saved["log_level"], "debug");
            assert_eq!(settings.candidate_ui(), appearance);
            let paths = [temporary.root.desired_config_path(), temporary.root.engine_parameters_path(), temporary.root.ui_preferences_path()];
            let original = paths.each_ref().map(|path| std::fs::read(path).unwrap());
            for (change, code) in [
                (serde_json::json!({"type": "log_level", "level": "verbose"}), "invalid_log_level"),
                (serde_json::json!({"type": "candidate_ui", "config": CandidateUiConfig { candidates_per_page: 0, ..Default::default() }}), "invalid_candidate_ui"),
            ] {
                let error = settings.apply(serde_json::from_value(change).unwrap()).unwrap_err();
                assert_eq!(error.code, code);
                assert_eq!(paths.each_ref().map(|path| std::fs::read(path).unwrap()), original);
                assert_eq!(settings.candidate_ui(), appearance);
            }
        }

        #[test]
        fn saving_settings_keeps_expert_parameters_and_invalid_file_is_not_replaced() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            let mut engine = yivacy_host::EngineConfig::default();
            engine.learning.enabled = false;
            engine.pinyin.max_correction_edits = 2;
            engine.ranking.user_context_weight_percent = 43;
            engine.ranking.boundary_penalty_units = 45;
            engine.decoder.beam_width = 17;
            engine.learning.half_life_events = 9.0;
            engine.pinyin.abbreviations.clear();
            temporary.root.write_engine_parameters(&engine).unwrap();
            let engine_file = serde_json::to_vec(&engine).unwrap();
            std::fs::write(temporary.root.engine_parameters_path(), &engine_file).unwrap();
            settings.update_runtime_config(|config| { config.log_level = "info".into(); Ok(()) }).unwrap();
            assert_eq!(temporary.root.read_engine_parameters().unwrap().unwrap(), engine);
            assert_eq!(std::fs::read(temporary.root.engine_parameters_path()).unwrap(), engine_file);
            let invalid = br#"{"learning":{"retry_initial_ms":0}}"#;
            std::fs::write(temporary.root.engine_parameters_path(), invalid).unwrap();
            let error = settings
                .update_engine_parameters(|engine| {
                    engine.learning.enabled = false;
                    Ok(())
                })
                .unwrap_err();
            assert_eq!(error.code, "engine_parameters_read_failed");
            assert_eq!(std::fs::read(temporary.root.engine_parameters_path()).unwrap(), invalid);
        }

        use crate::error::UiError;
        use crate::ui_preferences::UiPreferences;
        use yivacy_host::RuntimeConfig as StoredRuntimeConfig;

        use crate::ui_preferences;

        #[test]
        fn engine_management_only_maps_known_offline_errors_to_none() {
            for code in ["engine_unavailable", "engine_disconnected"] {
                assert!(matches!(
                    crate::engine_client::optional_engine_result::<()>(Err(crate::error::UiError::new(code))),
                    Ok(None)
                ));
            }

            for code in [
                "engine_handshake_failed",
                "engine_invalid_response",
                "engine_status_invalid_response",
                "engine_status_1",
            ] {
                let error =
                    crate::engine_client::optional_engine_result::<()>(Err(crate::error::UiError::new(code)))
                        .expect_err("unexpected status errors should be surfaced");
                assert_eq!(error.code, code);
            }
        }

        #[test]
        fn unreadable_ui_preferences_leave_runtime_documents_unchanged() {
            for initialized in [false, true] {
                let temporary = TemporaryDataRoot::new();
                if initialized {
                    temporary.root.write_runtime_config(&StoredRuntimeConfig::default()).unwrap();
                    temporary.root.write_engine_parameters(&yivacy_host::EngineConfig::default()).unwrap();
                }
                let config = std::fs::read(temporary.root.desired_config_path()).ok();
                let engine = std::fs::read(temporary.root.engine_parameters_path()).ok();
                let settings = dictionary_settings(&temporary.root);
                std::fs::write(temporary.root.ui_preferences_path(), b"{").unwrap();
                let error = settings.update_engine_parameters(|engine| {
                    engine.learning.enabled = false;
                    Ok(())
                }).unwrap_err();
                assert_eq!(error.code, "ui_preferences_read_failed");
                assert_eq!(std::fs::read(temporary.root.desired_config_path()).ok(), config);
                assert_eq!(std::fs::read(temporary.root.engine_parameters_path()).ok(), engine);
            }
        }

        #[test]
        fn system_settings_persist_engine_parameters_and_dictionary_config() {
            let temporary = TemporaryDataRoot::new();
            temporary
                .root
                .write_runtime_config(&StoredRuntimeConfig::default())
                .expect("the local runtime config should be written");
            let settings = dictionary_settings(&temporary.root);
            std::fs::write(
                temporary.root.dictionary_dir().join("sample.dict.yaml"),
                crate::settings::tests::dictionary_yaml("sample", &[("词", "ci", 100)]),
            )
            .unwrap();

            settings
                .update_engine_parameters(|engine| {
                    engine.learning.enabled = false;
                    engine.pinyin.max_correction_edits = 2;
                    engine.ranking.user_context_weight_percent = 37;
                    engine.ranking.boundary_penalty_units = 44;
                    Ok(())
                })
                .expect("system settings should persist");
            let updated = settings.update_runtime_config(|config| {
                config.log_level = "debug".to_owned();
                Ok(())
            }).expect("runtime config should persist");

            let current =
                serde_json::to_value(settings.get().expect("settings should be readable"))
                    .unwrap();
            assert!(current.get("user_dictionary_counts").is_none());
            assert_eq!(current["dictionaries"].as_array().unwrap().len(), 1);
            let partial = serde_json::to_value(&updated).unwrap();
            for field in ["dictionaries", "octagram_models", "user_dictionary_counts"] {
                assert!(partial.get(field).is_none(), "{field} should be omitted");
            }
            let mut merged = current.clone();
            merged
                .as_object_mut()
                .unwrap()
                .extend(partial.as_object().unwrap().clone());
            assert_eq!(merged, current);

            let stored = temporary
                .root
                .read_runtime_config()
                .expect("runtime settings should be readable")
                .expect("runtime settings should exist");
            assert!(!temporary.root.read_engine_parameters().unwrap().unwrap().learning.enabled);
            assert_eq!(temporary.root.read_engine_parameters().unwrap().unwrap().pinyin.max_correction_edits, 2);
            assert_eq!(temporary.root.read_engine_parameters().unwrap().unwrap().ranking.user_context_weight_percent, 37);
            assert_eq!(temporary.root.read_engine_parameters().unwrap().unwrap().ranking.boundary_penalty_units, 44);
            assert_eq!(stored.log_level, "debug");
        }

        #[test]
        fn ordinary_settings_apply_preserves_expert_key_mappings() {
            let temporary = TemporaryDataRoot::new();
            let mut stored = StoredRuntimeConfig::default();
            stored.key_mappings = serde_json::from_value(serde_json::json!([
                {
                    "key": {
                        "virtual_key": 124,
                        "scan_code": null,
                        "extended": null,
                        "unicode": null,
                        "modifiers": 0,
                        "input_mode": "chinese"
                    },
                    "output": { "type": "insert_code", "text": "shu" }
                }
            ]))
            .expect("the expert mapping fixture should parse");
            let original_mappings = stored.key_mappings.clone();
            temporary.root.write_runtime_config(&stored).unwrap();

            let settings = dictionary_settings(&temporary.root);
            let updated = settings
                .update_engine_parameters(|engine| {
                    engine.learning.enabled = false;
                    Ok(())
                })
                .expect("ordinary settings should persist");
            settings.update_runtime_config(|config| {
                config.log_level = "info".to_owned();
                Ok(())
            }).expect("runtime config should persist");

            let reread = temporary.root.read_runtime_config().unwrap().unwrap();
            assert_eq!(reread.key_mappings, original_mappings);
            assert_eq!(
                updated.key_mappings,
                original_mappings
            );
        }

        #[test]
        fn resetting_key_mappings_restores_defaults_and_preserves_other_settings() {
            let temporary = TemporaryDataRoot::new();
            let mut stored = StoredRuntimeConfig::default();
            let mut engine = yivacy_host::EngineConfig::default();
            engine.learning.enabled = false;
            engine.ranking.user_context_weight_percent = 43;
            engine.ranking.boundary_penalty_units = 45;
            temporary.root.write_engine_parameters(&engine).unwrap();
            stored.log_level = "info".to_owned();
            stored.key_mappings = serde_json::from_value(serde_json::json!([
                {
                    "key": {
                        "virtual_key": 124,
                        "scan_code": null,
                        "extended": null,
                        "unicode": null,
                        "modifiers": 0,
                        "input_mode": "chinese"
                    },
                    "output": { "type": "insert_code", "text": "shu" }
                }
            ]))
            .expect("the custom mapping fixture should parse");
            temporary.root.write_runtime_config(&stored).unwrap();

            let settings = dictionary_settings(&temporary.root);

            let updated = settings
                .reset_key_mappings()
                .expect("default key mappings should be written");
            let reread = temporary.root.read_runtime_config().unwrap().unwrap();
            let defaults = yivacy_host::RuntimeConfig::default();

            assert_eq!(temporary.root.read_engine_parameters().unwrap(), Some(engine));
            assert_eq!(reread.log_level, "info");
            assert_eq!(reread.key_mappings, defaults.key_mappings);
            assert_eq!(
                updated.key_mappings,
                defaults.key_mappings
            );
            assert_eq!(
                settings.get().unwrap().key_mappings,
                updated.key_mappings
            );
        }

        #[test]
        fn candidate_appearance_lives_in_ui_json_and_outlives_engine_settings() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            let appearance = CandidateUiConfig {
                candidates_per_page: 9,
                colors: crate::ui_preferences::CandidateColors {
                    background: "#202E39".into(),
                    foreground: "#EAF5F8".into(),
                    border: "#4B6675".into(),
                    accent: "#8FD9E6".into(),
                    selection: "#31566A".into(),
                    muted: "#A6BCC6".into(),
                },
                enter_ms: 0,
                exit_ms: 1200,
                highlight_ms: 250,
            };
            settings
                .update_ui_preferences(appearance.clone())
                .unwrap();
            let ui_file = std::fs::read(temporary.root.ui_preferences_path()).unwrap();

            // Engine settings leave the UI-owned file unchanged.
            settings
                .update_engine_parameters(|engine| {
                    engine.learning.enabled = false;
                    Ok(())
                })
                .unwrap();

            assert!(!temporary.root.read_engine_parameters().unwrap().unwrap().learning.enabled);
            assert_eq!(
                std::fs::read(temporary.root.ui_preferences_path()).unwrap(),
                ui_file,
                "engine settings must not rewrite the UI-owned file"
            );
            assert_eq!(
                ui_preferences::load(&temporary.root).candidate_ui,
                appearance
            );
            assert_eq!(settings.get().unwrap().candidate_ui, appearance);
        }

        #[test]
        fn ui_preferences_round_trip_and_reject_invalid_values() {
            let temporary = TemporaryDataRoot::new();
            let root = &temporary.root;
            assert!(ui_preferences::read(root).unwrap().is_none());
            let write = |preferences: &UiPreferences| {
                let mut transaction = root.transaction();
                transaction.write_ui_document(preferences)
            };

            let prefs = |candidate_ui| UiPreferences {
                candidate_ui,
                ..UiPreferences::default()
            };
            let colors = |background: &str| crate::ui_preferences::CandidateColors {
                background: background.into(),
                ..CandidateUiConfig::default().colors
            };
            assert!(write(&prefs(CandidateUiConfig {
                colors: colors("not-a-color"),
                ..CandidateUiConfig::default()
            })).is_err());
            assert!(write(&prefs(CandidateUiConfig {
                    exit_ms: 4000,
                    ..CandidateUiConfig::default()
                })).is_err());

            let valid = prefs(CandidateUiConfig {
                candidates_per_page: 5,
                colors: crate::ui_preferences::CandidateColors {
                    background: "#292633".into(),
                    foreground: "#F0EAF5".into(),
                    border: "#574C66".into(),
                    accent: "#CFA9EA".into(),
                    selection: "#514361".into(),
                    muted: "#B3A8BD".into(),
                },
                enter_ms: 90,
                exit_ms: 400,
                highlight_ms: 90,
            });
            write(&valid).unwrap();
            assert_eq!(ui_preferences::read(root).unwrap(), Some(valid));

            // Unknown keys in ui.json are rejected like any other config file.
            let mut raw = serde_json::to_value(UiPreferences::default()).unwrap();
            assert!(raw.get("schema_version").is_none());
            raw.as_object_mut()
                .unwrap()
                .insert("window_position".to_owned(), serde_json::json!([0, 0]));
            std::fs::write(
                root.ui_preferences_path(),
                serde_json::to_vec_pretty(&raw).unwrap(),
            )
            .unwrap();
            assert!(ui_preferences::read(root).is_err());

            let mut legacy = serde_json::to_value(UiPreferences::default()).unwrap();
            legacy
                .as_object_mut()
                .unwrap()
                .insert("schema_version".to_owned(), serde_json::json!(1));
            std::fs::write(
                root.ui_preferences_path(),
                serde_json::to_vec_pretty(&legacy).unwrap(),
            )
            .unwrap();
            assert!(ui_preferences::read(root).is_err());
        }

        #[test]
        fn rejected_runtime_settings_preserve_memory_and_saved_config() {
            let temporary = TemporaryDataRoot::new();
            temporary.root.write_runtime_config(&StoredRuntimeConfig::default()).unwrap();
            temporary.root.write_engine_parameters(&yivacy_host::EngineConfig::default()).unwrap();
            let settings = dictionary_settings(&temporary.root);
            let before = settings.get().expect("settings should be readable");
            let saved = std::fs::read(temporary.root.desired_config_path()).unwrap();
            let saved_engine = std::fs::read(temporary.root.engine_parameters_path()).unwrap();

            let error = settings
                .update_engine_parameters(|engine| {
                    engine.learning.enabled = false;
                    Err(UiError::new("dictionary_not_found"))
                })
                .expect_err("rejected edit should fail");
            assert_eq!(error.code, "dictionary_not_found");
            assert_eq!(
                serde_json::to_value(settings.get().unwrap()).unwrap(),
                serde_json::to_value(&before).unwrap(),
            );

            let error = settings
                .update_runtime_config(|config| {
                    config.log_level = "verbose".to_owned();
                    Ok(())
                })
                .expect_err("invalid configuration should fail");
            assert_eq!(error.code, "runtime_config_write_failed");
            assert_eq!(
                serde_json::to_value(settings.get().unwrap()).unwrap(),
                serde_json::to_value(&before).unwrap(),
            );
            assert_eq!(
                std::fs::read(temporary.root.desired_config_path()).unwrap(),
                saved
            );
            assert_eq!(std::fs::read(temporary.root.engine_parameters_path()).unwrap(), saved_engine);
        }

        #[test]
        fn refresh_and_unrelated_save_preserve_hand_edited_runtime_settings() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            std::fs::write(
                temporary.root.dictionary_dir().join("sample.dict.yaml"),
                crate::settings::tests::dictionary_yaml("sample", &[("词", "ci", 100)]),
            )
            .unwrap();
            let mut stored = StoredRuntimeConfig::default();
            stored.log_level = "debug".into();
            temporary.root.write_runtime_config(&stored).unwrap();
            let saved = std::fs::read(temporary.root.desired_config_path()).unwrap();
            let refreshed = settings.get().unwrap();
            assert_eq!(refreshed.log_level, "debug");
            assert_eq!(refreshed.dictionaries.as_ref().unwrap().len(), 1);
            assert!(refreshed.dictionaries.as_ref().unwrap()[0].stale);
            assert_eq!(std::fs::read(temporary.root.desired_config_path()).unwrap(), saved);

            stored.log_level = "info".into();
            temporary.root.write_runtime_config(&stored).unwrap();
            let updated = settings.set_abbreviation(
                crate::settings::abbreviations::AbbreviationPreset::FirstLetter, false,
            ).unwrap();
            assert!(updated.dictionaries.is_none());
            assert_eq!(settings.get().unwrap().dictionaries.as_ref().unwrap().len(), 1);
            assert_eq!(updated.log_level, "info");
            assert_eq!(temporary.root.read_runtime_config().unwrap().unwrap(), stored);
        }

        #[cfg(windows)]
        #[test]
        fn failed_runtime_replacement_restores_engine_bytes_and_memory() {
            use std::os::windows::fs::OpenOptionsExt;
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            temporary.root.write_runtime_config(&StoredRuntimeConfig::default()).unwrap();
            let engine_bytes = serde_json::to_vec(&yivacy_host::EngineConfig::default()).unwrap();
            std::fs::write(temporary.root.engine_parameters_path(), &engine_bytes).unwrap();
            let config_bytes = std::fs::read(temporary.root.desired_config_path()).unwrap();
            let before = serde_json::to_value(settings.get().unwrap()).unwrap();
            let held = std::fs::OpenOptions::new().read(true).share_mode(1)
                .open(temporary.root.desired_config_path()).unwrap();
            let error = settings.update_runtime_config(|config| {
                config.log_level = "debug".into();
                Ok(())
            }).unwrap_err();
            assert_eq!(error.code, "runtime_config_write_failed");
            assert_eq!(std::fs::read(temporary.root.engine_parameters_path()).unwrap(), engine_bytes);
            assert_eq!(std::fs::read(temporary.root.desired_config_path()).unwrap(), config_bytes);
            assert_eq!(serde_json::to_value(settings.get().unwrap()).unwrap(), before);
            drop(held);
            settings.update_engine_parameters(|engine| {
                engine.learning.enabled = false;
                Ok(())
            }).unwrap();
            assert!(!temporary.root.read_engine_parameters().unwrap().unwrap().learning.enabled);
        }

        #[test]
        fn blocked_runtime_config_path_preserves_memory() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            let before = std::fs::read(temporary.root.engine_parameters_path()).ok();
            let _ = std::fs::remove_file(temporary.root.desired_config_path());
            std::fs::create_dir(temporary.root.desired_config_path())
                .expect("config path should be blocked");

            let error = settings
                .update_runtime_config(|config| {
                    config.log_level = "debug".into();
                    Ok(())
                })
                .expect_err("blocked config path should fail");
            assert_eq!(error.code, "runtime_config_read_failed");
            assert!(settings.get().is_err());
            assert_eq!(std::fs::read(temporary.root.engine_parameters_path()).ok(), before);
            assert!(temporary.root.desired_config_path().is_dir());
        }

        #[test]
        fn malformed_runtime_config_update_reports_a_read_error() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            let malformed = b"{broken";
            std::fs::write(temporary.root.desired_config_path(), malformed).unwrap();

            let error = settings
                .update_runtime_config(|config| {
                    config.log_level = "info".into();
                    Ok(())
                })
                .expect_err("malformed runtime config should be rejected before update");

            assert_eq!(error.code, "runtime_config_read_failed");
            assert_eq!(
                std::fs::read(temporary.root.desired_config_path()).unwrap(),
                malformed
            );
        }
    };
    (input_preferences) => {
        use crate::settings::paging_shortcut::PagingShortcut::{MinusEquals, PageUpDown};
        use crate::settings::abbreviations::AbbreviationPreset;

        #[test]
        fn paging_presets_round_trip_and_preserve_other_mappings() {
            let temporary = TemporaryDataRoot::new();
            let mut original = yivacy_host::RuntimeConfig::default();
            let mut custom = original.key_mappings[0].clone();
            custom.key.virtual_key = 123;
            original.key_mappings.push(custom.clone());
            temporary.root.write_runtime_config(&original).unwrap();
            let settings = dictionary_settings(&temporary.root);

            let updated = settings
                .set_paging_shortcut(MinusEquals, true)
                .unwrap();
            assert_eq!(updated.paging_shortcuts, [PageUpDown, MinusEquals]);
            let enabled = temporary.root.read_runtime_config().unwrap().unwrap();
            assert_eq!(enabled.key_mappings.len(), original.key_mappings.len());
            assert!(enabled.key_mappings.contains(&custom));
            assert!(temporary.root.read_engine_parameters().unwrap().is_none());

            settings.set_paging_shortcut(MinusEquals, false).unwrap();
            let restored = temporary.root.read_runtime_config().unwrap().unwrap();
            assert_eq!(restored.key_mappings.len(), original.key_mappings.len());
            assert!(original.key_mappings.iter().all(|mapping| restored.key_mappings.contains(mapping)));
            let disabled = settings.set_paging_shortcut(PageUpDown, false).unwrap();
            assert!(disabled.paging_shortcuts.is_empty());
            settings.set_paging_shortcut(PageUpDown, true).unwrap();
            let restored = temporary.root.read_runtime_config().unwrap().unwrap();
            assert_eq!(restored.key_mappings.len(), original.key_mappings.len());
            assert!(original.key_mappings.iter().all(|mapping| restored.key_mappings.contains(mapping)));
        }

        #[test]
        fn paging_conflicts_leave_disk_and_state_unchanged() {
            let temporary = TemporaryDataRoot::new();
            let mut config = yivacy_host::RuntimeConfig::default();
            let custom = config.key_mappings.iter_mut().find(|mapping| {
                mapping.key.virtual_key == 189 && mapping.key.modifiers.0 == 0
            }).unwrap();
            custom.output = yivacy_ipc::engine::KeyOutput::InsertCode { text: "a".into() };
            temporary.root.write_runtime_config(&config).unwrap();
            let settings = dictionary_settings(&temporary.root);
            let before_state = serde_json::to_value(settings.get().unwrap()).unwrap();
            let before_disk = std::fs::read(temporary.root.desired_config_path()).unwrap();
            assert_eq!(settings.set_paging_shortcut(MinusEquals, true).unwrap_err().code, "runtime_config_write_failed");
            assert_eq!(std::fs::read(temporary.root.desired_config_path()).unwrap(), before_disk);
            assert_eq!(serde_json::to_value(settings.get().unwrap()).unwrap(), before_state);
        }

        #[test]
        fn abbreviation_controls_persist_and_preserve_custom_prefixes() {
            use yivacy_host::AbbreviationConfig::{FirstLetter, InitialPrefixes};
            let temporary = TemporaryDataRoot::new();
            let mut engine = yivacy_host::EngineConfig::default();
            engine.pinyin.abbreviations = vec![FirstLetter, InitialPrefixes {
                prefixes: ["z", "zh", "ch", "sh", "n"].map(str::to_owned).to_vec(),
            }];
            engine.decoder.beam_width = 19;
            temporary.root.write_engine_parameters(&engine).unwrap();
            let settings = dictionary_settings(&temporary.root);
            let updated = settings.update_engine_parameters(|engine| {
                super::abbreviations::apply(&mut engine.pinyin.abbreviations, false, false);
                Ok(())
            }).unwrap();
            assert!(!updated.first_letter_abbreviation);
            assert!(!updated.retroflex_abbreviation);
            let disabled = temporary.root.read_engine_parameters().unwrap().unwrap();
            assert_eq!(disabled.pinyin.abbreviations, vec![InitialPrefixes { prefixes: vec!["z".into(), "n".into()] }]);
            assert_eq!(disabled.decoder.beam_width, 19);
            settings.update_engine_parameters(|engine| {
                super::abbreviations::apply(&mut engine.pinyin.abbreviations, true, true);
                Ok(())
            }).unwrap();
            let transaction = temporary.root.transaction();
            let reloaded = super::persistence::settings_for_transaction(&transaction).unwrap();
            assert!(reloaded.first_letter_abbreviation);
            assert!(reloaded.retroflex_abbreviation);
            let enabled = temporary.root.read_engine_parameters().unwrap().unwrap();
            assert!(enabled.pinyin.abbreviations.contains(&InitialPrefixes { prefixes: vec!["z".into(), "n".into()] }));
            assert_eq!(enabled.decoder.beam_width, 19);
        }

        #[test]
        fn unrelated_saves_preserve_partially_customized_abbreviations() {
            let temporary = TemporaryDataRoot::new();
            let mut engine = yivacy_host::EngineConfig::default();
            engine.pinyin.abbreviations = vec![yivacy_host::AbbreviationConfig::InitialPrefixes { prefixes: vec!["zh".into()] }];
            temporary.root.write_engine_parameters(&engine).unwrap();
            dictionary_settings(&temporary.root).update_runtime_config(|config| {
                config.log_level = "info".into();
                Ok(())
            }).unwrap();
            assert_eq!(temporary.root.read_engine_parameters().unwrap().unwrap(), engine);
        }

        #[test]
        fn abbreviation_save_keeps_the_other_preset_changed_on_disk() {
            use yivacy_host::AbbreviationConfig::{FirstLetter, InitialPrefixes};
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            // The settings window still shows both presets enabled.
            let mut engine = yivacy_host::EngineConfig::default();
            engine.pinyin.abbreviations = vec![FirstLetter];
            temporary.root.write_engine_parameters(&engine).unwrap();
            let saved = settings.set_abbreviation(AbbreviationPreset::FirstLetter, false).unwrap();
            assert!(!saved.first_letter_abbreviation);
            assert!(!saved.retroflex_abbreviation);
            assert!(temporary.root.read_engine_parameters().unwrap().unwrap().pinyin.abbreviations.is_empty());

            engine.pinyin.abbreviations = vec![InitialPrefixes { prefixes: vec!["zh".into(), "ch".into(), "sh".into()] }];
            temporary.root.write_engine_parameters(&engine).unwrap();
            settings.set_abbreviation(AbbreviationPreset::FirstLetter, true).unwrap();
            assert_eq!(temporary.root.read_engine_parameters().unwrap().unwrap().pinyin.abbreviations.len(), 2);
        }

        #[test]
        fn refresh_reloads_engine_preferences_without_writing_files() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            temporary.root.write_runtime_config(&yivacy_host::RuntimeConfig::default()).unwrap();
            let mut engine = yivacy_host::EngineConfig::default();
            engine.pinyin.abbreviations.clear();
            engine.pinyin.max_correction_edits = 2;
            engine.learning.enabled = false;
            engine.ranking.user_context_weight_percent = 35;
            engine.ranking.boundary_penalty_units = 17;
            temporary.root.write_engine_parameters(&engine).unwrap();
            let before_engine = std::fs::read(temporary.root.engine_parameters_path()).unwrap();
            let before_config = std::fs::read(temporary.root.desired_config_path()).unwrap();
            let refreshed = settings.get().unwrap();
            assert!(!refreshed.first_letter_abbreviation);
            assert!(!refreshed.retroflex_abbreviation);
            assert!(!refreshed.learning_enabled);
            let persisted = temporary.root.read_engine_parameters().unwrap().unwrap();
            assert_eq!(persisted.pinyin.max_correction_edits, 2);
            assert_eq!(persisted.ranking.user_context_weight_percent, 35);
            assert_eq!(persisted.ranking.boundary_penalty_units, 17);
            assert_eq!(std::fs::read(temporary.root.engine_parameters_path()).unwrap(), before_engine);
            assert_eq!(std::fs::read(temporary.root.desired_config_path()).unwrap(), before_config);
        }
    };
    (toggle_shortcut) => {
        use crate::settings::toggle_shortcut::{
            detect_toggle_shortcuts, toggle_shortcut_mappings, LEFT_SHIFT, RIGHT_SHIFT,
        };
        use yivacy_ipc::engine::{KeyMapping, KeyOutput};

        fn preset_toggle(preset: &str) -> KeyMapping {
            toggle_shortcut_mappings(&[preset.to_owned()])
                .expect("a single preset id should be valid")
                .into_iter()
                .next()
                .expect("a preset id should map to one mapping")
        }

        fn toggle_from_json(virtual_key: u16, modifiers: u16, trigger: &str) -> KeyMapping {
            serde_json::from_value(serde_json::json!({
                "key": {
                    "virtual_key": virtual_key,
                    "modifiers": modifiers
                },
                "trigger": trigger,
                "output": { "type": "toggle_input_mode" }
            }))
            .expect("toggle mapping fixture should parse")
        }

        fn toggle_mappings_of(mappings: &[KeyMapping]) -> Vec<KeyMapping> {
            mappings
                .iter()
                .filter(|mapping| matches!(mapping.output, KeyOutput::ToggleInputMode))
                .cloned()
                .collect()
        }

        #[test]
        fn default_mappings_detect_both_shift_keys_without_custom() {
            let defaults = yivacy_host::RuntimeConfig::default();

            let selection = detect_toggle_shortcuts(&defaults.key_mappings);

            assert_eq!(selection.presets, [LEFT_SHIFT, RIGHT_SHIFT]);
            assert!(selection.custom.is_empty());
        }

        #[test]
        fn generic_shift_toggle_counts_as_both_shift_keys() {
            let mappings = [toggle_from_json(16, 1, "tap")];

            let selection = detect_toggle_shortcuts(&mappings);

            assert_eq!(selection.presets, [LEFT_SHIFT, RIGHT_SHIFT]);
            assert!(selection.custom.is_empty());
        }

        #[test]
        fn custom_modifier_key_labels_distinguish_sides() {
            use yivacy_ipc::engine::key_codes::*;
            for (key, label) in [
                (VK_LSHIFT, "左 Shift"), (VK_RSHIFT, "右 Shift"),
                (VK_LCONTROL, "左 Ctrl"), (VK_RCONTROL, "右 Ctrl"),
                (VK_LMENU, "左 Alt"), (VK_RMENU, "右 Alt"),
            ] {
                let selection = detect_toggle_shortcuts(&[toggle_from_json(key, 0, "tap")]);
                assert_eq!(selection.custom, [label]);
            }
        }

        #[test]
        fn selecting_left_shift_replaces_presets_and_keeps_other_mappings() {
            let temporary = TemporaryDataRoot::new();
            temporary
                .root
                .write_runtime_config(&StoredRuntimeConfig::default())
                .unwrap();
            let settings = dictionary_settings(&temporary.root);

            let updated = settings
                .set_toggle_shortcuts(vec![LEFT_SHIFT.to_owned()])
                .expect("a valid selection should persist");

            assert_eq!(updated.toggle_input_shortcuts, [LEFT_SHIFT]);
            assert!(updated.custom_toggle_keys.is_empty());
            let config = temporary.root.read_runtime_config().unwrap().unwrap();
            assert_eq!(
                toggle_mappings_of(&config.key_mappings),
                [preset_toggle(LEFT_SHIFT)]
            );
            let defaults = yivacy_host::RuntimeConfig::default();
            for mapping in &defaults.key_mappings {
                if !matches!(mapping.output, KeyOutput::ToggleInputMode) {
                    assert!(config.key_mappings.contains(mapping));
                }
            }
        }

        #[test]
        fn both_shift_keys_rebuild_the_default_toggle_layout() {
            let temporary = TemporaryDataRoot::new();
            temporary
                .root
                .write_runtime_config(&StoredRuntimeConfig::default())
                .unwrap();
            let settings = dictionary_settings(&temporary.root);

            settings
                .set_toggle_shortcuts(
                    vec![LEFT_SHIFT.to_owned(), RIGHT_SHIFT.to_owned()],
                )
                .expect("both shift keys should persist");

            let config = temporary.root.read_runtime_config().unwrap().unwrap();
            let defaults = yivacy_host::RuntimeConfig::default();
            assert_eq!(
                toggle_mappings_of(&config.key_mappings),
                toggle_mappings_of(&defaults.key_mappings)
            );
        }

        #[test]
        fn empty_selection_removes_every_toggle_mapping() {
            let temporary = TemporaryDataRoot::new();
            temporary
                .root
                .write_runtime_config(&StoredRuntimeConfig::default())
                .unwrap();
            let settings = dictionary_settings(&temporary.root);

            let updated = settings
                .set_toggle_shortcuts(Vec::new())
                .expect("an empty selection should persist");

            assert!(updated.toggle_input_shortcuts.is_empty());
            assert!(updated.custom_toggle_keys.is_empty());
            let config = temporary.root.read_runtime_config().unwrap().unwrap();
            let defaults = yivacy_host::RuntimeConfig::default();
            assert!(toggle_mappings_of(&config.key_mappings).is_empty());
            assert_eq!(
                config.key_mappings.len(),
                defaults.key_mappings.len() - toggle_mappings_of(&defaults.key_mappings).len()
            );
        }

        #[test]
        fn custom_toggle_mappings_are_labeled_and_preserved() {
            let temporary = TemporaryDataRoot::new();
            let mut stored = StoredRuntimeConfig::default();
            stored.key_mappings = vec![preset_toggle(LEFT_SHIFT), toggle_from_json(123, 0, "tap")];
            temporary.root.write_runtime_config(&stored).unwrap();
            let settings = dictionary_settings(&temporary.root);

            let updated = settings
                .set_toggle_shortcuts(
                    vec![LEFT_SHIFT.to_owned(), RIGHT_SHIFT.to_owned()],
                )
                .expect("a selection alongside custom mappings should persist");

            assert_eq!(updated.toggle_input_shortcuts, [LEFT_SHIFT, RIGHT_SHIFT]);
            assert_eq!(updated.custom_toggle_keys, ["F12"]);
            let config = temporary.root.read_runtime_config().unwrap().unwrap();
            let toggles = toggle_mappings_of(&config.key_mappings);
            assert_eq!(toggles.len(), 4);
            assert_eq!(toggles[3].key.virtual_key, 123);
        }

        #[test]
        fn unknown_or_duplicate_keys_are_rejected_without_side_effects() {
            let temporary = TemporaryDataRoot::new();
            temporary
                .root
                .write_runtime_config(&StoredRuntimeConfig::default())
                .unwrap();
            let settings = dictionary_settings(&temporary.root);
            let before = settings.get().unwrap();
            let before_disk = std::fs::read(temporary.root.desired_config_path()).unwrap();

            for keys in [
                vec!["shift".to_owned()],
                vec![LEFT_SHIFT.to_owned(), LEFT_SHIFT.to_owned()],
                vec!["ctrl_space".to_owned()],
            ] {
                let error = settings
                    .set_toggle_shortcuts(keys)
                    .expect_err("an invalid selection should fail");
                assert_eq!(error.code, "invalid_toggle_shortcut");
            }

            assert_eq!(
                serde_json::to_value(settings.get().unwrap()).unwrap(),
                serde_json::to_value(before).unwrap(),
            );
            assert_eq!(
                std::fs::read(temporary.root.desired_config_path()).unwrap(),
                before_disk
            );
        }

        #[test]
        fn overlapping_custom_toggle_rejects_the_write_and_keeps_state() {
            let temporary = TemporaryDataRoot::new();
            let mut stored = StoredRuntimeConfig::default();
            // A pressed left Shift toggle overlaps the tapped preset pattern.
            stored.key_mappings = vec![toggle_from_json(160, 1, "down")];
            temporary.root.write_runtime_config(&stored).unwrap();
            let settings = dictionary_settings(&temporary.root);
            let before = settings.get().unwrap();
            let before_disk = std::fs::read(temporary.root.desired_config_path()).unwrap();

            let error = settings
                .set_toggle_shortcuts(vec![LEFT_SHIFT.to_owned()])
                .expect_err("an overlapping selection should fail the config validation");

            assert_eq!(error.code, "runtime_config_write_failed");
            assert_eq!(
                serde_json::to_value(settings.get().unwrap()).unwrap(),
                serde_json::to_value(before).unwrap(),
            );
            assert_eq!(
                std::fs::read(temporary.root.desired_config_path()).unwrap(),
                before_disk
            );
        }

        #[test]
        fn state_projection_refreshes_from_hand_edited_config() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            let mut stored = StoredRuntimeConfig::default();
            stored.key_mappings = vec![
                toggle_from_json(161, 1, "tap"),
                toggle_from_json(190, 2, "tap"),
            ];
            temporary.root.write_runtime_config(&stored).unwrap();

            let refreshed = settings.get().unwrap();

            assert_eq!(refreshed.toggle_input_shortcuts, [RIGHT_SHIFT]);
            assert_eq!(refreshed.custom_toggle_keys, ["Ctrl + ."]);
            assert!(refreshed.key_mappings.iter().any(|mapping| mapping.output == yivacy_ipc::engine::KeyOutput::ToggleInputMode));
        }

        #[test]
        fn extension_preferences_are_saved_and_projected_back_to_settings() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            let extensions = yivacy_host::ExtensionConfig {
                emoji_enabled: false,
                opencc_profile: yivacy_host::OpenCcProfile::S2t,
            };

            let updated = settings.set_extensions(extensions).unwrap();
            let stored = temporary.root.read_runtime_config().unwrap().unwrap();
            let refreshed = settings.get().unwrap();

            assert_eq!(stored.extensions, extensions);
            assert_eq!(serde_json::to_value(updated).unwrap()["extensions"]["emoji_enabled"], false);
            assert_eq!(serde_json::to_value(refreshed).unwrap()["extensions"]["opencc_profile"], "s2t");
        }
    };
    (config_recovery) => {
        use super::*;
        use crate::settings::tests::{dictionary_settings, TemporaryDataRoot};
        use crate::ui_preferences::CandidateUiConfig;

        #[test]
        fn repair_backs_up_only_selected_config_and_preserves_user_data() {
            let temporary = TemporaryDataRoot::new();
            std::fs::write(temporary.root.engine_parameters_path(), b"{broken").unwrap();
            std::fs::write(temporary.root.ui_preferences_path(), b"{broken ui").unwrap();
            std::fs::write(temporary.root.user_db(), b"user data").unwrap();
            let store = dictionary_settings(&temporary.root);
            assert_eq!(issues(&temporary.root).unwrap().len(), 2);
            let result = restore(&store, ConfigFile::Engine).unwrap();
            assert_eq!(std::fs::read(result.backup_path.unwrap()).unwrap(), b"{broken");
            assert!(temporary.root.read_engine_parameters().unwrap().is_some());
            assert_eq!(std::fs::read(temporary.root.ui_preferences_path()).unwrap(), b"{broken ui");
            assert_eq!(std::fs::read(temporary.root.user_db()).unwrap(), b"user data");
            assert_eq!(issues(&temporary.root).unwrap().len(), 1);
            restore(&store, ConfigFile::Ui).unwrap();
            assert!(issues(&temporary.root).unwrap().is_empty());
            assert_eq!(store.candidate_ui(), CandidateUiConfig::default());
        }

        #[test]
        fn failed_ui_write_does_not_publish_memory() {
            let temporary = TemporaryDataRoot::new();
            let store = dictionary_settings(&temporary.root);
            assert_eq!(store.candidate_ui(), CandidateUiConfig::default());
            std::fs::create_dir(temporary.root.ui_preferences_path()).unwrap();
            let changed = CandidateUiConfig { exit_ms: 543, ..Default::default() };
            assert!(store.update_ui_preferences(changed).is_err());
            assert_eq!(store.candidate_ui(), CandidateUiConfig::default());
        }

        #[test]
        fn restoring_the_runtime_config_rebuilds_the_bundled_dictionary() {
            let temporary = TemporaryDataRoot::new();
            let program = temporary.path.join("program");
            let assets = program.join("assets/dictionary");
            std::fs::create_dir_all(&assets).unwrap();
            std::fs::write(
                assets.join("yivacyime.dict.yaml"),
                crate::settings::tests::dictionary_yaml(
                    "yivacyime",
                    &[("词", "ci", 100), ("字", "zi", 50)],
                ),
            )
            .unwrap();
            std::fs::create_dir_all(program.join("assets/extensions")).unwrap();
            std::fs::write(program.join("assets/extensions/emoji.json"), b"{}").unwrap();
            let resources = bundled_resources(&program).expect("bundled dictionary should compile");

            let backup = restore_runtime(&temporary.root, ConfigFile::Runtime, &resources)
                .expect("runtime recovery should restore the cache");

            assert!(backup.is_none());
            assert!(temporary.root.dictionary_cache().is_file());
            let manifest: yivacy_rime_import::BuildManifest = serde_json::from_slice(
                &std::fs::read(temporary.root.dictionary_manifest()).unwrap(),
            )
            .unwrap();
            assert_eq!(manifest.total_rows, 2);
            assert!(temporary
                .root
                .dictionary_dir()
                .join("yivacyime.dict.yaml")
                .is_file());
            assert!(temporary.root.emoji_overrides_path().is_file());
            assert_eq!(
                temporary.root.read_runtime_config().unwrap(),
                Some(yivacy_host::RuntimeConfig::default())
            );
        }
    };
    (recovery_command) => {
        use crate::settings::tests::{dictionary_settings, TemporaryDataRoot};
        use crate::settings::recovery::ConfigFile;

        #[test]
        fn engine_recovery_restarts_even_when_ui_config_still_needs_recovery() {
            let temporary = TemporaryDataRoot::new();
            std::fs::write(temporary.root.engine_parameters_path(), b"{broken engine").unwrap();
            std::fs::write(temporary.root.ui_preferences_path(), b"{broken ui").unwrap();
            let store = dictionary_settings(&temporary.root);
            assert_eq!(crate::settings::recovery::issues(&temporary.root).unwrap().len(), 2);
            let mut restart_calls = 0;
            let mut ui_notifications = 0;

            let engine_result = super::restore_config_with_actions(
                &store,
                ConfigFile::Engine,
                |_| ui_notifications += 1,
                || {
                    restart_calls += 1;
                    true
                },
            )
            .unwrap();
            assert!(engine_result.engine_applied);
            assert_eq!(restart_calls, 1);
            assert_eq!(ui_notifications, 0);
            assert_eq!(crate::settings::recovery::issues(&temporary.root).unwrap().len(), 1);

            let ui_result = super::restore_config_with_actions(
                &store,
                ConfigFile::Ui,
                |_| ui_notifications += 1,
                || {
                    restart_calls += 1;
                    true
                },
            )
            .unwrap();
            assert!(!ui_result.engine_applied);
            assert_eq!(restart_calls, 1);
            assert_eq!(ui_notifications, 1);
            assert!(crate::settings::recovery::issues(&temporary.root).unwrap().is_empty());
        }
    };

}
