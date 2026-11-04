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
                let root = DataRoot::from_path(&path).expect("temporary path should be absolute");
                root.ensure_layout()
                    .expect("temporary data root should be created");
                Self { path, root }
            }
        }

        impl Drop for TemporaryDataRoot {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.path);
                let _ = std::fs::remove_file(crate::settings::lifecycle::reset_marker(&self.root));
            }
        }

        pub(super) fn dictionary_settings(root: &DataRoot) -> SettingsStateStore {
            SettingsStateStore::for_root(root.clone())
        }

        #[allow(dead_code)]
        pub(super) fn valid_dictionary_pack() -> Vec<u8> {
            yivacy_dict::pack::encode(&yivacy_dict::MemoryDictionary::new([
                yivacy_dict::DictionaryEntry::from_syllables("词", ["ci"], 100),
            ]))
        }

        #[allow(dead_code)]
        pub(super) fn installed_resources(root: &DataRoot) -> yivacy_host::InstalledResources {
            let program = root.path().join("bundled");
            for (name, bytes) in [
                ("assets/dictionaries/import-yivacyime/yivacyime.yvp", valid_dictionary_pack()),
                ("assets/dictionaries/import-yivacyime/metadata.json", br#"{"name":"Preset dictionary","source":"bundled"}"#.to_vec()),
                ("assets/extensions/emoji.json", b"{}".to_vec()),
            ] {
                let target = program.join(name);
                std::fs::create_dir_all(target.parent().unwrap()).unwrap();
                std::fs::write(target, bytes).unwrap();
            }
            yivacy_host::InstalledResources::prepare(&program).unwrap()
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
        use crate::settings::catalog::discover_imported_dictionaries;
        use crate::settings::dictionaries::{
            import_dictionary_from_path, remove_dictionary, set_dictionary_enabled,
            MAX_DICTIONARY_PACK_BYTES,
        };
        use yivacy_host::RuntimeConfig as StoredRuntimeConfig;
        use yivacy_host::MAX_DICTIONARY_IDS;
        use yivacy_host::PRESET_DICTIONARY_ID;
        use yivacy_host::RUNTIME_CONFIG_VERSION;

        use crate::settings::tests::{dictionary_settings, valid_dictionary_pack, TemporaryDataRoot};
        #[test]
        fn importing_a_dictionary_enables_it_and_persists_its_runtime_id() {
            let temporary = TemporaryDataRoot::new();
            let source = temporary.path.join("sample.yvp");
            let contents = valid_dictionary_pack();
            std::fs::write(&source, &contents).expect("source pack should be written");

            let updated = import_dictionary_from_path(&temporary.root, &source)
                .expect("valid pack should import");

            assert_eq!(updated.dictionaries.as_ref().unwrap().len(), 1);
            assert!(updated.octagram_models.is_none());
            assert!(updated.dictionaries.as_ref().unwrap()[0].enabled);
            assert_eq!(updated.dictionaries.as_ref().unwrap()[0].id, "import-1");
            let installed = std::fs::read(
                temporary
                    .root
                    .dictionary_pack("import-1")
                    .expect("dictionary id should be valid"),
            )
            .expect("imported pack should be readable");
            assert_eq!(installed, contents);
            yivacy_dict::pack::decode(&installed)
                .expect("imported pack should remain readable");
            assert_eq!(updated.dictionaries.as_ref().unwrap()[0].entries, Some(1));
            let config = temporary
                .root
                .read_runtime_config()
                .expect("runtime config should be readable")
                .expect("runtime config should be persisted");
            assert_eq!(config.dictionary_ids, vec!["import-1"]);
            let rediscovered = discover_imported_dictionaries(&temporary.root, &config.dictionary_ids);
            assert_eq!(rediscovered.len(), 1);
            assert_eq!(rediscovered[0].name, updated.dictionaries.as_ref().unwrap()[0].name);
            assert_eq!(rediscovered[0].source, "sample.yvp");
            assert_eq!(rediscovered[0].entries, Some(1));
            assert_eq!(rediscovered[0].license, "待确认");
        }

        #[test]
        fn preset_dictionary_uses_the_imported_dictionary_controls() {
            let temporary = TemporaryDataRoot::new();
            let pack = temporary.root.dictionary_pack(PRESET_DICTIONARY_ID).unwrap();
            std::fs::create_dir_all(pack.parent().unwrap()).unwrap();
            std::fs::write(&pack, valid_dictionary_pack()).unwrap();
            std::fs::write(
                pack.with_file_name("metadata.json"),
                r#"{"name":"Yivacy 默认词典","source":"随应用安装"}"#.as_bytes(),
            )
            .unwrap();
            temporary
                .root
                .write_runtime_config(&StoredRuntimeConfig {
                    dictionary_ids: vec![PRESET_DICTIONARY_ID.to_owned()],
                    ..StoredRuntimeConfig::default()
                })
                .unwrap();

            let settings = dictionary_settings(&temporary.root);
            let listed = settings.get().unwrap();
            let item = &listed.dictionaries.as_ref().unwrap()[0];
            assert_eq!(item.id, PRESET_DICTIONARY_ID);
            assert_eq!(item.name, "Yivacy 默认词典");
            assert_eq!(item.source, "随应用安装");
            assert_eq!(item.license, "随应用安装");
            assert!(item.enabled);

            let disabled = set_dictionary_enabled(&settings, PRESET_DICTIONARY_ID, false).unwrap();
            assert!(!disabled.dictionaries.as_ref().unwrap()[0].enabled);
            let enabled = set_dictionary_enabled(&settings, PRESET_DICTIONARY_ID, true).unwrap();
            assert!(enabled.dictionaries.as_ref().unwrap()[0].enabled);

            let removed = remove_dictionary(&temporary.root, PRESET_DICTIONARY_ID).unwrap();
            assert!(removed.dictionaries.as_ref().unwrap().is_empty());
            assert!(!pack.exists());
            assert!(temporary
                .root
                .read_runtime_config()
                .unwrap()
                .unwrap()
                .dictionary_ids
                .is_empty());
        }

        #[test]
        fn invalid_engine_settings_do_not_commit_a_dictionary_import() {
            let temporary = TemporaryDataRoot::new();
            let source = temporary.path.join("sample.yvp");
            std::fs::write(&source, valid_dictionary_pack()).unwrap();
            temporary.root.write_runtime_config(&StoredRuntimeConfig::default()).unwrap();
            let config_bytes = std::fs::read(temporary.root.desired_config_path()).unwrap();
            let invalid_engine = b"invalid engine settings";
            std::fs::write(temporary.root.engine_parameters_path(), invalid_engine).unwrap();

            assert!(import_dictionary_from_path(&temporary.root, &source).is_err());

            assert_eq!(std::fs::read(temporary.root.desired_config_path()).unwrap(), config_bytes);
            assert_eq!(std::fs::read(temporary.root.engine_parameters_path()).unwrap(), invalid_engine);
            assert!(!temporary.root.dictionaries_dir().join("import-1").exists());
        }

        #[test]
        #[cfg(windows)]
        fn failed_dictionary_config_write_removes_pack_and_metadata() {
            use std::os::windows::fs::OpenOptionsExt;

            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            let source = temporary.path.join("rollback.yvp");
            std::fs::write(&source, valid_dictionary_pack()).unwrap();
            let config = temporary.root.read_or_create_runtime_config().unwrap();
            let locked = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(1)
                .open(temporary.root.desired_config_path())
                .unwrap();

            let error = import_dictionary_from_path(&temporary.root, &source).unwrap_err();

            assert_eq!(error.code, "dictionary_config_write_failed");
            assert!(!temporary.root.dictionaries_dir().join("import-1").exists());
            assert!(settings.get().unwrap().dictionaries.as_ref().unwrap().is_empty());
            assert_eq!(temporary.root.read_runtime_config().unwrap(), Some(config));
            drop(locked);
        }

        #[test]
        fn invalid_and_oversized_dictionary_files_are_rejected_before_installation() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            let invalid = temporary.path.join("invalid.yvp");
            std::fs::write(&invalid, b"not a yvp pack").expect("invalid pack should be written");
            assert_eq!(
                import_dictionary_from_path(&temporary.root, &invalid)
                    .expect_err("invalid pack should fail")
                    .code,
                "invalid_dictionary_pack"
            );

            let oversized = temporary.path.join("oversized.yvp");
            std::fs::File::create(&oversized)
                .expect("oversized file should be created")
                .set_len(MAX_DICTIONARY_PACK_BYTES + 1)
                .expect("oversized file should be sparse");
            assert_eq!(
                import_dictionary_from_path(&temporary.root, &oversized)
                    .expect_err("oversized pack should fail")
                    .code,
                "dictionary_file_too_large"
            );

            assert!(settings
                .get()
                .expect("settings should remain available")
                .dictionaries.as_ref().unwrap()
                .is_empty());
            assert!(temporary
                .root
                .read_runtime_config()
                .expect("runtime config should be readable")
                .is_none());
        }

        #[test]
        fn unsupported_dictionary_version_is_rejected_and_never_installed() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            let source = temporary.path.join("unsupported.yvp");
            let mut contents = valid_dictionary_pack();
            contents[4..6].copy_from_slice(&2u16.to_le_bytes());
            std::fs::write(&source, contents).expect("unsupported-version pack should be written");

            assert_eq!(
                import_dictionary_from_path(&temporary.root, &source)
                    .expect_err("unsupported pack should be rejected")
                    .code,
                "invalid_dictionary_pack"
            );
            assert!(settings
                .get()
                .expect("settings should remain available")
                .dictionaries.as_ref().unwrap()
                .is_empty());
            assert!(temporary
                .root
                .read_runtime_config()
                .expect("runtime config should be readable")
                .is_none());
        }

        #[test]
        fn discovery_exposes_an_installed_pack_with_an_unsupported_version() {
            let temporary = TemporaryDataRoot::new();
            let pack = temporary
                .root
                .dictionary_pack("import-1")
                .expect("dictionary id should be valid");
            std::fs::create_dir_all(pack.parent().unwrap())
                .expect("dictionary directory should be created");
            let mut contents = valid_dictionary_pack();
            contents[4..6].copy_from_slice(&2u16.to_le_bytes());
            std::fs::write(&pack, contents).expect("unsupported-version pack should be written");

            let dictionaries =
                discover_imported_dictionaries(&temporary.root, &["import-1".to_owned()]);
            assert_eq!(dictionaries.len(), 1);
            assert_eq!(dictionaries[0].id, "import-1");
            assert_eq!(dictionaries[0].entries, None);
            assert!(dictionaries[0].enabled);
        }

        #[test]
        fn removing_an_unsupported_imported_pack_clears_its_runtime_reference() {
            let temporary = TemporaryDataRoot::new();
            let pack = temporary
                .root
                .dictionary_pack("import-1")
                .expect("dictionary id should be valid");
            std::fs::create_dir_all(pack.parent().unwrap()).unwrap();
            let mut contents = valid_dictionary_pack();
            contents[4..6].copy_from_slice(&2u16.to_le_bytes());
            std::fs::write(&pack, contents).unwrap();
            temporary
                .root
                .write_runtime_config(&StoredRuntimeConfig {
                    dictionary_ids: vec!["import-1".to_owned()],
                    ..StoredRuntimeConfig::default()
                })
                .unwrap();

            let removed = remove_dictionary(&temporary.root, "import-1").unwrap();

            assert!(removed.dictionaries.as_ref().unwrap().is_empty());
            assert!(!pack.parent().unwrap().exists());
            assert!(temporary
                .root
                .read_runtime_config()
                .unwrap()
                .unwrap()
                .dictionary_ids
                .is_empty());
        }

        #[test]
        fn removing_a_dictionary_rejects_invalid_engine_settings_before_changes() {
            let temporary = TemporaryDataRoot::new();
            let pack = temporary
                .root
                .dictionary_pack("import-1")
                .expect("dictionary id should be valid");
            std::fs::create_dir_all(pack.parent().unwrap()).unwrap();
            std::fs::write(&pack, valid_dictionary_pack()).unwrap();
            temporary
                .root
                .write_runtime_config(&StoredRuntimeConfig {
                    dictionary_ids: vec!["import-1".to_owned()],
                    ..StoredRuntimeConfig::default()
                })
                .unwrap();
            let config = std::fs::read(temporary.root.desired_config_path()).unwrap();
            std::fs::write(temporary.root.engine_parameters_path(), b"invalid engine config")
                .unwrap();

            assert!(remove_dictionary(&temporary.root, "import-1").is_err());

            assert!(pack.parent().unwrap().is_dir());
            assert!(pack.is_file());
            assert_eq!(
                std::fs::read(temporary.root.desired_config_path()).unwrap(),
                config
            );
        }

        #[test]
        fn invalid_dictionary_cannot_be_enabled_but_can_be_disabled() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            let pack = temporary
                .root
                .dictionary_pack("import-1")
                .expect("dictionary id should be valid");
            std::fs::create_dir_all(pack.parent().unwrap()).unwrap();
            std::fs::write(&pack, b"invalid pack").unwrap();
            temporary
                .root
                .write_runtime_config(&StoredRuntimeConfig {
                    dictionary_ids: vec!["import-1".to_owned()],
                    ..StoredRuntimeConfig::default()
                })
                .unwrap();

            let error = set_dictionary_enabled(&settings, "import-1", true).unwrap_err();
            assert_eq!(error.code, "invalid_dictionary_pack");

            let disabled = set_dictionary_enabled(&settings, "import-1", false).unwrap();

            let dictionary = &disabled.dictionaries.as_ref().unwrap()[0];
            assert_eq!(dictionary.entries, None);
            assert!(!dictionary.enabled);
            assert!(temporary
                .root
                .read_runtime_config()
                .unwrap()
                .unwrap()
                .dictionary_ids
                .is_empty());
        }

        #[test]
        fn import_rejects_a_pack_when_all_dictionary_slots_are_enabled() {
            let temporary = TemporaryDataRoot::new();
            let settings = dictionary_settings(&temporary.root);
            let source = temporary.path.join("sample.yvp");
            std::fs::write(&source, valid_dictionary_pack()).expect("source pack should be written");
            temporary
                .root
                .write_runtime_config(&StoredRuntimeConfig {
                    protocol_version: RUNTIME_CONFIG_VERSION,
                    octagram_model_id: None,
                    dictionary_ids: (0..MAX_DICTIONARY_IDS)
                        .map(|index| format!("import-{index}"))
                        .collect(),
                    log_level: "warn".to_owned(),
                    key_mappings: Vec::new(),
                    extensions: yivacy_host::ExtensionConfig::default(),
                })
                .expect("full runtime config should be valid");

            assert_eq!(
                import_dictionary_from_path(&temporary.root, &source)
                    .expect_err("full dictionary list should reject another pack")
                    .code,
                "dictionary_limit_reached"
            );
            assert!(settings
                .get()
                .expect("settings should remain available")
                .dictionaries.as_ref().unwrap()
                .is_empty());
        }

        #[test]
        fn removing_a_dictionary_deletes_its_pack_and_runtime_reference() {
            let temporary = TemporaryDataRoot::new();
            let source = temporary.path.join("sample.yvp");
            std::fs::write(&source, valid_dictionary_pack()).expect("source pack should be written");
            let imported = import_dictionary_from_path(&temporary.root, &source)
                .expect("valid pack should import");
            let id = imported.dictionaries.as_ref().unwrap()[0].id.clone();
            let pack = temporary
                .root
                .dictionary_pack(&id)
                .expect("dictionary id should be valid");

            let updated = remove_dictionary(&temporary.root, &id)
                .expect("installed pack should be removed");

            assert!(!pack.exists());
            assert!(!pack.parent().unwrap().exists());
            assert!(updated.dictionaries.as_ref().unwrap().is_empty());
            let config = temporary
                .root
                .read_runtime_config()
                .expect("runtime config should be readable")
                .expect("runtime config should remain persisted");
            assert!(config.dictionary_ids.is_empty());
        }
    };

    (octagram_management) => {
        use crate::settings::catalog::discover_octagram_models;
        use crate::settings::octagram::{
            import_octagram_model_from_path, remove_octagram_model, set_octagram_model_enabled_at,
        };
        use crate::settings::SettingsState;

        use crate::settings::tests::{dictionary_settings, valid_octagram_gram, TemporaryDataRoot};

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
            std::fs::create_dir(temporary.path.join("config.json"))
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
                serde_json::json!({"type": "max_correction_edits", "max_correction_edits": 2}),
                serde_json::json!({"type": "log_level", "level": "debug"}),
                serde_json::json!({"type": "candidate_ui", "config": appearance}),
            ] {
                settings.apply(serde_json::from_value(change).unwrap()).unwrap();
            }
            let saved = serde_json::to_value(settings.get().unwrap()).unwrap();
            assert_eq!(saved["learning_enabled"], false);
            assert_eq!(saved["max_correction_edits"], 2);
            assert_eq!(saved["log_level"], "debug");
            assert_eq!(settings.candidate_ui(), appearance);
            let paths = [temporary.root.desired_config_path(), temporary.root.engine_parameters_path(), temporary.root.ui_preferences_path()];
            let original = paths.each_ref().map(|path| std::fs::read(path).unwrap());
            for (change, code) in [
                (serde_json::json!({"type": "max_correction_edits", "max_correction_edits": 3}), "invalid_max_correction_edits"),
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
            let mut engine = yivacy_host::EngineParameters::default();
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
            settings.update_runtime(|config, _| { config.log_level = "info".into(); Ok(()) }).unwrap();
            assert_eq!(temporary.root.read_engine_parameters().unwrap().unwrap(), engine);
            assert_eq!(std::fs::read(temporary.root.engine_parameters_path()).unwrap(), engine_file);
            let invalid = br#"{"learning":{"retry_initial_ms":0}}"#;
            std::fs::write(temporary.root.engine_parameters_path(), invalid).unwrap();
            assert!(settings.update_runtime(|_, engine| { engine.learning.enabled = false; Ok(()) }).is_err());
            assert_eq!(std::fs::read(temporary.root.engine_parameters_path()).unwrap(), invalid);
        }

        use crate::error::UiError;
        use crate::ui_preferences::UiPreferences;
        use yivacy_host::PRESET_DICTIONARY_ID;
        use yivacy_host::RuntimeConfig as StoredRuntimeConfig;

        use crate::settings::lifecycle::reset_application_data_root;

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
                    temporary.root.write_engine_parameters(&yivacy_host::EngineParameters::default()).unwrap();
                }
                let config = std::fs::read(temporary.root.desired_config_path()).ok();
                let engine = std::fs::read(temporary.root.engine_parameters_path()).ok();
                let settings = dictionary_settings(&temporary.root);
                std::fs::write(temporary.root.ui_preferences_path(), b"{").unwrap();
                let error = settings.update_runtime(|config, engine| {
                    config.log_level = "debug".into();
                    engine.learning.enabled = false;
                    Ok(())
                }).unwrap_err();
                assert_eq!(error.code, "ui_preferences_read_failed");
                assert_eq!(std::fs::read(temporary.root.desired_config_path()).ok(), config);
                assert_eq!(std::fs::read(temporary.root.engine_parameters_path()).ok(), engine);
            }
        }

        #[test]
        fn system_settings_persist_learning_log_correction_and_dictionary_config() {
            let temporary = TemporaryDataRoot::new();
            temporary
                .root
                .write_runtime_config(&StoredRuntimeConfig::default())
                .expect("the local runtime config should be written");
            let settings = dictionary_settings(&temporary.root);
            let dictionary = temporary.root.dictionary_pack("import-sample").unwrap();
            std::fs::create_dir_all(dictionary.parent().unwrap()).unwrap();
            std::fs::write(dictionary, valid_dictionary_pack()).unwrap();

            let updated = settings
                .update_runtime(|config, engine| {
                    engine.learning.enabled = false;
                    engine.pinyin.max_correction_edits = 2;
                    engine.ranking.user_context_weight_percent = 37;
                    engine.ranking.boundary_penalty_units = 44;
                    config.log_level = "debug".to_owned();
                    config.dictionary_ids.push("import-sample".into());
                    Ok(())
                })
                .expect("system settings should persist");

            let current =
                serde_json::to_value(settings.get().expect("settings should be readable"))
                    .unwrap();
            assert!(current.get("user_dictionary_counts").is_none());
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
            assert_eq!(stored.dictionary_ids, ["import-sample"]);
        }

        #[test]
        fn reset_target_must_be_the_local_application_directory() {
            use crate::settings::lifecycle::validate_reset_root;

            let temporary = TemporaryDataRoot::new();
            let expected = temporary.path.join("YivacyIME");
            let default = DataRoot::from_path(&expected).unwrap();
            let shared = DataRoot::from_path(&temporary.path).unwrap();
            let custom = temporary.path.join("other").join("YivacyIME");
            std::fs::create_dir_all(&custom).unwrap();
            let sentinel = custom.join("keep.txt");
            std::fs::write(&sentinel, b"outside data").unwrap();
            let custom = DataRoot::from_path(custom).unwrap();

            assert!(validate_reset_root(&default, &temporary.path, &[]).is_ok());
            std::fs::create_dir(&expected).unwrap();
            assert!(validate_reset_root(&default, &temporary.path, &[&sentinel]).is_ok());
            assert!(validate_reset_root(&shared, &temporary.path, &[]).is_err());
            let error = validate_reset_root(&custom, &temporary.path, &[]).unwrap_err();
            assert!(error.code.contains(custom.path().to_str().unwrap()));
            assert_eq!(std::fs::read(sentinel).unwrap(), b"outside data");

            let program = expected.join("portable").join("yivacy-ui.exe");
            std::fs::create_dir(program.parent().unwrap()).unwrap();
            std::fs::write(&program, b"program").unwrap();
            assert!(validate_reset_root(&default, &temporary.path, &[&program]).is_err());
            assert_eq!(std::fs::read(program).unwrap(), b"program");
        }

        #[test]
        fn application_data_reset_clears_imports_and_restores_defaults() {
            let temporary = TemporaryDataRoot::new();
            let dictionary_dir = temporary.root.dictionaries_dir().join("import-old");
            let model_dir = temporary.root.octagram_models_dir().join("import-old");
            std::fs::create_dir_all(&dictionary_dir).unwrap();
            std::fs::create_dir_all(&model_dir).unwrap();
            std::fs::create_dir_all(temporary.root.logs_dir().join("nested")).unwrap();
            std::fs::create_dir_all(temporary.root.tmp_dir()).unwrap();
            std::fs::write(dictionary_dir.join("pack.yvp"), b"old dictionary").unwrap();
            std::fs::write(model_dir.join("model.gram"), valid_octagram_gram()).unwrap();
            std::fs::write(
                temporary.root.logs_dir().join("nested").join("server.log"),
                b"old log",
            )
            .unwrap();
            std::fs::write(temporary.root.tmp_dir().join("work.tmp"), b"temporary").unwrap();
            std::fs::write(temporary.root.user_db(), b"old database").unwrap();
            let mut config = StoredRuntimeConfig::default();
            let mut engine = yivacy_host::EngineParameters::default();
            engine.learning.enabled = false;
            temporary.root.write_engine_parameters(&engine).unwrap();
            config.log_level = "debug".to_owned();
            config.dictionary_ids = vec!["import-old".to_owned()];
            config.octagram_model_id = Some("import-old".to_owned());
            temporary.root.write_runtime_config(&config).unwrap();
            ui_preferences::write(
                &temporary.root,
                &UiPreferences {
                    candidate_ui: CandidateUiConfig {
                        theme: "ocean".into(),
                        ..CandidateUiConfig::default()
                    },
                    ..UiPreferences::default()
                },
            )
            .unwrap();

            let settings = dictionary_settings(&temporary.root);
            let before = settings.get().unwrap();
            assert_eq!(before.octagram_models.as_ref().unwrap().len(), 1);
            assert!(before.octagram_models.as_ref().unwrap()[0].enabled);
            let candidate_ui = reset_application_data_root(&temporary.root, &installed_resources(&temporary.root))
                .expect("the data directory should reset");
            let defaults = yivacy_host::RuntimeConfig::default();
            let marker = crate::settings::lifecycle::reset_marker(&temporary.root);
            assert!(marker.is_file());
            assert_eq!(settings.get().unwrap_err().code, "data_reset_incomplete");
            std::fs::remove_file(marker).unwrap();
            let refreshed = settings.get().unwrap();

            assert_eq!(candidate_ui, CandidateUiConfig::default());
            assert_eq!(temporary.root.read_runtime_config().unwrap(), Some(yivacy_host::installed_runtime_config()));
            assert_eq!(
                ui_preferences::load(&temporary.root),
                UiPreferences::default()
            );
            assert_eq!(refreshed.candidate_ui, CandidateUiConfig::default());
            assert!(refreshed.learning_enabled);
            assert_eq!(refreshed.log_level, defaults.log_level);
            assert_eq!(refreshed.key_mappings, defaults.key_mappings);
            assert_eq!(refreshed.data_dir, temporary.path.to_string_lossy());
            let dictionaries = refreshed.dictionaries.as_ref().unwrap();
            assert_eq!(dictionaries.len(), 1);
            assert!(dictionaries[0].enabled);
            assert!(temporary.root.dictionary_pack(PRESET_DICTIONARY_ID).unwrap().exists());
            assert!(temporary.root.emoji_overrides_path().exists());
            assert!(refreshed.octagram_models.as_ref().unwrap().is_empty());
            assert!(!temporary.root.user_db().exists());
            assert!(!dictionary_dir.exists());
            assert!(!model_dir.exists());
            assert!(temporary.root.dictionaries_dir().is_dir());
            assert!(temporary.root.octagram_models_dir().is_dir());
            assert!(temporary.root.extensions_dir().is_dir());
            assert!(temporary.root.logs_dir().is_dir());
            assert!(temporary.root.tmp_dir().is_dir());
        }

        #[test]
        fn rejected_reset_keeps_settings_available_and_data_intact() {
            let temporary = TemporaryDataRoot::new();
            let resources = installed_resources(&temporary.root);
            std::fs::write(temporary.root.user_db(), b"keep database").unwrap();
            let _owner = yivacy_host::DatabaseOwner::acquire(&temporary.root.user_db()).unwrap().unwrap();
            let error = reset_application_data_root(&temporary.root, &resources).unwrap_err();
            assert_eq!(error.code, "data_reset_database_busy");
            assert_eq!(std::fs::read(temporary.root.user_db()).unwrap(), b"keep database");
            assert!(!crate::settings::lifecycle::reset_marker(&temporary.root).exists());
            assert!(dictionary_settings(&temporary.root).get().is_ok());
        }

        #[test]
        fn data_roots_with_different_extensions_have_independent_reset_markers() {
            let temporary = TemporaryDataRoot::new();
            let first = DataRoot::from_path(temporary.path.with_extension("first")).unwrap();
            let second = DataRoot::from_path(temporary.path.with_extension("second")).unwrap();
            assert_ne!(crate::settings::lifecycle::reset_marker(&first), crate::settings::lifecycle::reset_marker(&second));
            let trailing = DataRoot::from_path(format!("{}{}", first.path().display(), std::path::MAIN_SEPARATOR)).unwrap();
            assert_eq!(crate::settings::lifecycle::reset_marker(&first), crate::settings::lifecycle::reset_marker(&trailing));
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
                .update_runtime(|config, engine| {
                    engine.learning.enabled = false;
                    config.log_level = "info".to_owned();
                    Ok(())
                })
                .expect("ordinary settings should persist");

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
            let mut engine = yivacy_host::EngineParameters::default();
            engine.learning.enabled = false;
            engine.ranking.user_context_weight_percent = 43;
            engine.ranking.boundary_penalty_units = 45;
            temporary.root.write_engine_parameters(&engine).unwrap();
            stored.log_level = "info".to_owned();
            stored.dictionary_ids = vec!["custom".to_owned()];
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
            assert_eq!(reread.dictionary_ids, ["custom"]);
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
                theme: "ocean".into(),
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
                .update_runtime(|_, engine| {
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

            let prefs = |candidate_ui| UiPreferences {
                candidate_ui,
                ..UiPreferences::default()
            };
            let theme = |theme: &str| CandidateUiConfig {
                theme: theme.into(),
                ..CandidateUiConfig::default()
            };
            assert!(ui_preferences::write(root, &prefs(theme("neon"))).is_err());
            assert!(ui_preferences::write(
                root,
                &prefs(CandidateUiConfig {
                    exit_ms: 4000,
                    ..CandidateUiConfig::default()
                })
            )
            .is_err());

            let valid = prefs(CandidateUiConfig {
                candidates_per_page: 5,
                theme: "plum".into(),
                enter_ms: 90,
                exit_ms: 400,
                highlight_ms: 90,
            });
            ui_preferences::write(root, &valid).unwrap();
            assert_eq!(ui_preferences::read(root).unwrap(), Some(valid));

            // Unknown keys in ui.json are rejected like any other config file.
            let mut raw = serde_json::to_value(UiPreferences::default()).unwrap();
            raw.as_object_mut()
                .unwrap()
                .insert("window_position".to_owned(), serde_json::json!([0, 0]));
            std::fs::write(
                root.ui_preferences_path(),
                serde_json::to_vec_pretty(&raw).unwrap(),
            )
            .unwrap();
            assert!(ui_preferences::read(root).is_err());
        }

        #[test]
        fn rejected_runtime_settings_preserve_memory_and_saved_config() {
            let temporary = TemporaryDataRoot::new();
            temporary.root.write_runtime_config(&StoredRuntimeConfig::default()).unwrap();
            temporary.root.write_engine_parameters(&yivacy_host::EngineParameters::default()).unwrap();
            let settings = dictionary_settings(&temporary.root);
            let before = settings.get().expect("settings should be readable");
            let saved = std::fs::read(temporary.root.desired_config_path()).unwrap();
            let saved_engine = std::fs::read(temporary.root.engine_parameters_path()).unwrap();

            let error = settings
                .update_runtime(|_, engine| {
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
                .update_runtime(|config, engine| {
                    engine.learning.enabled = false;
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
            let target = temporary.root.dictionary_pack("import-sample").unwrap();
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, valid_dictionary_pack()).unwrap();
            let mut stored = StoredRuntimeConfig::default();
            stored.log_level = "debug".into();
            stored.dictionary_ids = vec!["import-sample".into(), "manual-dictionary".into()];
            temporary.root.write_runtime_config(&stored).unwrap();
            let saved = std::fs::read(temporary.root.desired_config_path()).unwrap();
            let refreshed = settings.get().unwrap();
            assert_eq!(refreshed.log_level, "debug");
            assert!(refreshed.dictionaries.as_ref().unwrap()[0].enabled);
            assert_eq!(std::fs::read(temporary.root.desired_config_path()).unwrap(), saved);

            stored.dictionary_ids.retain(|id| id != "import-sample");
            stored.log_level = "info".into();
            temporary.root.write_runtime_config(&stored).unwrap();
            let updated = settings.set_abbreviation(
                crate::settings::abbreviations::AbbreviationPreset::FirstLetter, false,
            ).unwrap();
            assert!(updated.dictionaries.is_none());
            assert!(!settings.get().unwrap().dictionaries.as_ref().unwrap()[0].enabled);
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
            let engine_bytes = serde_json::to_vec(&yivacy_host::EngineParameters::default()).unwrap();
            std::fs::write(temporary.root.engine_parameters_path(), &engine_bytes).unwrap();
            let config_bytes = std::fs::read(temporary.root.desired_config_path()).unwrap();
            let before = serde_json::to_value(settings.get().unwrap()).unwrap();
            let held = std::fs::OpenOptions::new().read(true).share_mode(1)
                .open(temporary.root.desired_config_path()).unwrap();
            let error = settings.update_runtime(|config, engine| {
                engine.learning.enabled = false;
                config.log_level = "debug".into();
                Ok(())
            }).unwrap_err();
            assert_eq!(error.code, "runtime_config_write_failed");
            assert_eq!(std::fs::read(temporary.root.engine_parameters_path()).unwrap(), engine_bytes);
            assert_eq!(std::fs::read(temporary.root.desired_config_path()).unwrap(), config_bytes);
            assert_eq!(serde_json::to_value(settings.get().unwrap()).unwrap(), before);
            drop(held);
            settings.update_runtime(|_, engine| {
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
                .update_runtime(|_, engine| {
                    engine.learning.enabled = false;
                    Ok(())
                })
                .expect_err("blocked config path should fail");
            assert_eq!(error.code, "runtime_config_read_failed");
            assert!(settings.get().is_err());
            assert_eq!(std::fs::read(temporary.root.engine_parameters_path()).ok(), before);
            assert!(temporary.root.desired_config_path().is_dir());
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
            assert_eq!(temporary.root.read_engine_parameters().unwrap().unwrap(), yivacy_host::EngineParameters::default());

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
            let mut engine = yivacy_host::EngineParameters::default();
            engine.pinyin.abbreviations = vec![FirstLetter, InitialPrefixes {
                prefixes: ["z", "zh", "ch", "sh", "n"].map(str::to_owned).to_vec(),
            }];
            engine.decoder.beam_width = 19;
            temporary.root.write_engine_parameters(&engine).unwrap();
            let settings = dictionary_settings(&temporary.root);
            let updated = settings.update_runtime(|_, engine| {
                super::abbreviations::apply(&mut engine.pinyin.abbreviations, false, false);
                Ok(())
            }).unwrap();
            assert!(!updated.first_letter_abbreviation);
            assert!(!updated.retroflex_abbreviation);
            let disabled = temporary.root.read_engine_parameters().unwrap().unwrap();
            assert_eq!(disabled.pinyin.abbreviations, vec![InitialPrefixes { prefixes: vec!["z".into(), "n".into()] }]);
            assert_eq!(disabled.decoder.beam_width, 19);
            settings.update_runtime(|_, engine| {
                super::abbreviations::apply(&mut engine.pinyin.abbreviations, true, true);
                Ok(())
            }).unwrap();
            let config = temporary.root.read_runtime_config().unwrap().unwrap();
            let reloaded = super::persistence::settings_from_runtime_config(&temporary.root, &config, super::persistence::SettingsResources::None).unwrap();
            assert!(reloaded.first_letter_abbreviation);
            assert!(reloaded.retroflex_abbreviation);
            let enabled = temporary.root.read_engine_parameters().unwrap().unwrap();
            assert!(enabled.pinyin.abbreviations.contains(&InitialPrefixes { prefixes: vec!["z".into(), "n".into()] }));
            assert_eq!(enabled.decoder.beam_width, 19);
        }

        #[test]
        fn unrelated_saves_preserve_partially_customized_abbreviations() {
            let temporary = TemporaryDataRoot::new();
            let mut engine = yivacy_host::EngineParameters::default();
            engine.pinyin.abbreviations = vec![yivacy_host::AbbreviationConfig::InitialPrefixes { prefixes: vec!["zh".into()] }];
            temporary.root.write_engine_parameters(&engine).unwrap();
            dictionary_settings(&temporary.root).update_runtime(|config, _| {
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
            let mut engine = yivacy_host::EngineParameters::default();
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
            let mut engine = yivacy_host::EngineParameters::default();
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
            assert_eq!(refreshed.max_correction_edits, 2);
            assert!(!refreshed.learning_enabled);
            let persisted = temporary.root.read_engine_parameters().unwrap().unwrap();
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
        yivacy_tests!(fixtures);

        #[test]
        fn repair_backs_up_only_selected_config_and_preserves_user_data() {
            let temporary = TemporaryDataRoot::new();
            std::fs::write(temporary.root.engine_parameters_path(), b"{broken").unwrap();
            std::fs::write(temporary.root.ui_preferences_path(), b"{broken ui").unwrap();
            std::fs::write(temporary.root.user_db(), b"user data").unwrap();
            let store = dictionary_settings(&temporary.root);
            assert_eq!(issues(&temporary.root).len(), 2);
            let result = restore(&store, ConfigFile::Engine).unwrap();
            assert_eq!(std::fs::read(result.backup_path.unwrap()).unwrap(), b"{broken");
            assert!(temporary.root.read_engine_parameters().unwrap().is_some());
            assert_eq!(std::fs::read(temporary.root.ui_preferences_path()).unwrap(), b"{broken ui");
            assert_eq!(std::fs::read(temporary.root.user_db()).unwrap(), b"user data");
            assert_eq!(issues(&temporary.root).len(), 1);
            restore(&store, ConfigFile::Ui).unwrap();
            assert!(issues(&temporary.root).is_empty());
            assert_eq!(store.candidate_ui(), CandidateUiConfig::default());
        }

        #[test]
        fn candidate_cache_does_not_take_lifecycle_lock_or_publish_a_failed_write() {
            let temporary = TemporaryDataRoot::new();
            let store = dictionary_settings(&temporary.root);
            let lock = crate::settings::lifecycle::ENGINE_LIFECYCLE_LOCK.lock().unwrap();
            assert_eq!(store.candidate_ui(), CandidateUiConfig::default());
            drop(lock);
            std::fs::create_dir(temporary.root.ui_preferences_path()).unwrap();
            let changed = CandidateUiConfig { exit_ms: 543, ..Default::default() };
            assert!(store.update_ui_preferences(changed).is_err());
            assert_eq!(store.candidate_ui(), CandidateUiConfig::default());
        }
    };

}
