use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

pub(super) struct TempDir(pub(super) PathBuf);

impl TempDir {
    pub(super) fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "yivacy-ui-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("test temp directory should be created");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

macro_rules! yivacy_tests {
    (abbreviations) => {
        use super::*;

        #[test]
        fn toggles_built_in_presets_without_disturbing_custom_prefixes() {
            let mut rules = vec![AbbreviationConfig::InitialPrefixes {
                prefixes: vec!["zh".into(), "custom".into()],
            }];
            assert_eq!(selection(&rules), (false, false));

            assert!(apply(&mut rules, true, true));
            assert_eq!(selection(&rules), (true, true));
            assert!(!apply(&mut rules, true, true));

            // Disabling both presets keeps `"custom"` intact and drops empty retroflex rules.
            assert!(apply(&mut rules, false, false));
            assert_eq!(
                rules,
                vec![AbbreviationConfig::InitialPrefixes {
                    prefixes: vec!["custom".into()],
                }]
            );
        }
    };

    (catalog) => {
        use super::*;

        #[test]
        fn detects_missing_cache_and_source_drift_as_stale() {
            let dir = crate::settings::tests::TempDir::new("catalog");
            let root = DataRoot::from_path(&dir.0).unwrap();
            root.ensure_layout().unwrap();

            assert!(import_file_name(Path::new("extra.gram"), "gram", "bad").is_ok());
            assert!(import_file_name(Path::new("wrong.yaml"), "gram", "bad").is_err());

            let dict_path = root.dictionary_source_path("base.dict.yaml").unwrap();
            std::fs::write(&dict_path, "---\nname: base\n...\n中\tzhong\t10\n").unwrap();

            // Without a built cache + matching manifest, discovered dictionary is stale.
            let items = discover_dictionaries(&root);
            assert_eq!(items.len(), 1);
            assert!(items[0].stale);

            let built = crate::settings::dictionaries::build_from_directory(&root.dictionary_dir())
                .unwrap();
            root.transaction()
                .write_dictionary_build(&built.image, &built.manifest)
                .unwrap();
            let fresh = discover_dictionaries(&root);
            assert!(!fresh[0].stale);
            assert_eq!(fresh[0].rows, Some(1));

            // Appending to source invalidates manifest size match immediately.
            std::fs::write(
                &dict_path,
                "---\nname: base\n...\n中\tzhong\t10\n国\tguo\t5\n",
            )
            .unwrap();
            let drifted = discover_dictionaries(&root);
            assert!(drifted[0].stale);
        }
    };

    (shortcuts) => {
        use super::*;
        use yivacy_host::RuntimeConfig;
        use yivacy_ipc::engine::key_codes::VK_SPACE;
        use yivacy_ipc::engine::{KeyMappingTrigger, KeyModifiers};

        #[test]
        fn toggle_presets_round_trip_and_preserve_custom_mappings() {
            let defaults = RuntimeConfig::default().key_mappings;
            let detected = detect_toggle_shortcuts(&defaults);
            assert_eq!(detected.presets, vec![LEFT_SHIFT, RIGHT_SHIFT]);
            assert!(detected.custom.is_empty());

            // Reject invalid or duplicate preset ids.
            assert!(toggle_shortcut_mappings(&["caps".into()]).is_none());
            assert!(toggle_shortcut_mappings(&[LEFT_SHIFT.into(), LEFT_SHIFT.into()]).is_none());

            // Custom Ctrl+Space toggle must be isolated into custom_toggles by split.
            let custom_toggle = KeyMapping {
                key: KeyPattern {
                    virtual_key: VK_SPACE,
                    scan_code: None,
                    extended: None,
                    unicode: None,
                    modifiers: KeyModifiers(KeyModifiers::CONTROL),
                    input_mode: None,
                    when_composing: None,
                },
                trigger: KeyMappingTrigger::Down,
                output: KeyOutput::ToggleInputMode,
            };
            let mut mixed = toggle_shortcut_mappings(&[LEFT_SHIFT.into()]).unwrap();
            mixed.push(custom_toggle.clone());
            mixed.extend(defaults.iter().filter(|m| !is_toggle_output(m)).cloned());

            let detected_mixed = detect_toggle_shortcuts(&mixed);
            assert_eq!(detected_mixed.presets, vec![LEFT_SHIFT]);
            assert_eq!(detected_mixed.custom, vec!["Ctrl + Space"]);

            let split = split_toggle_mappings(&mixed);
            assert_eq!(split.custom_toggles, vec![custom_toggle]);
            assert!(split.others.iter().all(|m| !is_toggle_output(m)));
        }

        #[test]
        fn paging_shortcut_toggles_minus_equals_between_paging_and_passthrough() {
            let mut mappings = RuntimeConfig::default().key_mappings;
            assert_eq!(
                paging_selection(&mappings),
                vec![PagingShortcut::PageUpDown, PagingShortcut::MinusEquals]
            );

            // Disabling -/= restores unshifted PassThrough instead of silently dropping -/= keys.
            apply_paging_shortcut(&mut mappings, PagingShortcut::MinusEquals, false);
            assert_eq!(
                paging_selection(&mappings),
                vec![PagingShortcut::PageUpDown]
            );
            assert_eq!(
                mappings
                    .iter()
                    .filter(|m| {
                        m.output == KeyOutput::PassThrough
                            && m.key.modifiers.0 == 0
                            && (m.key.virtual_key == VK_OEM_MINUS
                                || m.key.virtual_key == VK_OEM_PLUS)
                    })
                    .count(),
                2
            );

            apply_paging_shortcut(&mut mappings, PagingShortcut::MinusEquals, true);
            assert_eq!(
                paging_selection(&mappings),
                vec![PagingShortcut::PageUpDown, PagingShortcut::MinusEquals]
            );
            assert!(!mappings.iter().any(|m| {
                matches!(m.output, KeyOutput::PassThrough)
                    && m.key.modifiers.0 == 0
                    && (m.key.virtual_key == VK_OEM_MINUS || m.key.virtual_key == VK_OEM_PLUS)
            }));
        }
    };

    (dictionaries) => {
        use super::*;

        #[test]
        fn import_builds_dictionary_rolls_back_bad_yaml_and_removes_source() {
            let dir = crate::settings::tests::TempDir::new("dict");
            let root = DataRoot::from_path(dir.0.join("data")).unwrap();
            root.ensure_layout().unwrap();
            let src_dir = dir.0.join("sources");
            std::fs::create_dir_all(&src_dir).unwrap();

            // Wrong extension or empty file is rejected before staging.
            let bad_ext = src_dir.join("notes.txt");
            std::fs::write(&bad_ext, "ignored").unwrap();
            assert_eq!(
                import_dictionary_from_paths(&root, &[&bad_ext])
                    .unwrap_err()
                    .code,
                "invalid_dictionary_file"
            );

            let main_src = src_dir.join("main.dict.yaml");
            std::fs::write(&main_src, "---\nname: main\n...\n你好\tni hao\t10\n").unwrap();
            let extra_src = src_dir.join("extra.dict.yaml");
            std::fs::write(&extra_src, "---\nname: extra\n...\n世界\tshi jie\t8\n").unwrap();

            let state = import_dictionary_from_paths(&root, &[&main_src]).unwrap();
            assert_eq!(state.dictionaries.as_ref().map(Vec::len), Some(1));
            assert!(root.dictionary_cache().is_file());

            // Duplicate filename is rejected.
            assert_eq!(
                import_dictionary_from_paths(&root, &[&main_src])
                    .unwrap_err()
                    .code,
                "dictionary_already_exists"
            );

            // Corrupt YAML must fail compilation AND delete the staged copy so future rebuilds work.
            let broken_src = src_dir.join("broken.dict.yaml");
            std::fs::write(&broken_src, "not valid :::\t\n\x00").unwrap();
            assert_eq!(
                import_dictionary_from_paths(&root, &[&broken_src])
                    .unwrap_err()
                    .code,
                "invalid_dictionary_source"
            );
            assert!(!root
                .dictionary_source_path("broken.dict.yaml")
                .unwrap()
                .exists());

            // Adding second valid dictionary and removing the first keeps cache consistent.
            let two = import_dictionary_from_paths(&root, &[&extra_src]).unwrap();
            assert_eq!(two.dictionaries.as_ref().map(Vec::len), Some(2));
            let after_remove = remove_dictionary(&root, "main.dict.yaml").unwrap();
            let remaining = after_remove.dictionaries.unwrap();
            assert_eq!(remaining.len(), 1);
            assert_eq!(remaining[0].file, "extra.dict.yaml");
            assert!(!remaining[0].stale);
        }
    };

    (octagram) => {
        use super::*;

        fn valid_gram_fixture() -> [u8; 52] {
            let mut bytes = [0u8; 52];
            let header = b"Rime::Grammar/1.0";
            bytes[..header.len()].copy_from_slice(header);
            bytes[36..40].copy_from_slice(&2u32.to_le_bytes());
            bytes[40..44].copy_from_slice(&4i32.to_le_bytes());
            bytes[44..48].copy_from_slice(&0u32.to_le_bytes());
            bytes[48..52].copy_from_slice(&1u32.to_le_bytes());
            bytes
        }

        #[test]
        fn import_toggle_and_remove_octagram_model_updates_runtime_config() {
            let dir = crate::settings::tests::TempDir::new("octagram");
            let root = DataRoot::from_path(dir.0.join("data")).unwrap();
            root.ensure_layout().unwrap();
            let src_dir = dir.0.join("src");
            std::fs::create_dir_all(&src_dir).unwrap();

            let bad_payload = src_dir.join("corrupt.gram");
            std::fs::write(&bad_payload, b"not-a-gram").unwrap();
            assert_eq!(
                import_octagram_model_from_path(&root, &bad_payload)
                    .unwrap_err()
                    .code,
                "invalid_octagram_model"
            );

            let valid_gram = src_dir.join("zh-hans.gram");
            std::fs::write(&valid_gram, valid_gram_fixture()).unwrap();
            let imported = import_octagram_model_from_path(&root, &valid_gram).unwrap();
            let models = imported.octagram_models.unwrap();
            assert_eq!(models.len(), 1);
            assert_eq!(models[0].name, "zh-hans");
            assert_eq!(models[0].bytes, 52);
            assert!(models[0].enabled);

            let model_id = models[0].id.clone();
            let disabled = set_octagram_model_enabled(&root, &model_id, false).unwrap();
            assert!(!disabled.octagram_models.unwrap()[0].enabled);

            let reenabled = set_octagram_model_enabled(&root, &model_id, true).unwrap();
            assert!(reenabled.octagram_models.unwrap()[0].enabled);

            assert_eq!(
                remove_octagram_model(&root, "builtin").unwrap_err().code,
                "invalid_octagram_model_id"
            );
            let removed = remove_octagram_model(&root, &model_id).unwrap();
            assert!(removed.octagram_models.unwrap().is_empty());
        }
    };

    (store) => {
        use super::*;

        #[test]
        fn store_applies_runtime_engine_and_ui_updates_and_validates_inputs() {
            let dir = crate::settings::tests::TempDir::new("store");
            let root = DataRoot::from_path(dir.0.join("data")).unwrap();
            let store = SettingsStateStore::for_root(root.clone());

            let initial = store.get().unwrap();
            assert_eq!(initial.log_level, StoredRuntimeConfig::default().log_level);

            assert_eq!(
                store
                    .apply(SettingsChange::LogLevel {
                        level: "trace".into()
                    })
                    .unwrap_err()
                    .code,
                "invalid_log_level"
            );

            let state = store
                .apply(SettingsChange::LogLevel {
                    level: "debug".into(),
                })
                .unwrap();
            assert_eq!(state.log_level, "debug");

            let state = store
                .apply(SettingsChange::Learning { enabled: false })
                .unwrap();
            assert!(!state.learning_enabled);

            assert!(initial.octagram_context_enabled);
            let state = store
                .apply(SettingsChange::OctagramContext { enabled: false })
                .unwrap();
            assert!(!state.octagram_context_enabled);

            let state = store
                .apply(SettingsChange::Abbreviation {
                    id: AbbreviationPreset::Retroflex,
                    enabled: true,
                })
                .unwrap();
            assert!(state.retroflex_abbreviation);

            let mut ui = store.candidate_ui();
            ui.candidates_per_page = 5;
            store
                .apply(SettingsChange::CandidateUi { config: ui.clone() })
                .unwrap();
            assert_eq!(store.candidate_ui().candidates_per_page, 5);

            ui.colors.accent = "bad".into();
            assert_eq!(
                store
                    .apply(SettingsChange::CandidateUi { config: ui })
                    .unwrap_err()
                    .code,
                "invalid_candidate_ui"
            );
            // Live in-memory candidate UI must stay at last valid persisted config.
            assert_eq!(store.candidate_ui().candidates_per_page, 5);

            // Corrupt sibling config must fail before writing ui.json to disk.
            let broken_dir = crate::settings::tests::TempDir::new("store-sibling-err");
            let broken_root = DataRoot::from_path(broken_dir.0.join("data")).unwrap();
            broken_root.ensure_layout().unwrap();
            std::fs::write(broken_root.desired_config_path(), "{ invalid json").unwrap();
            let broken_store = SettingsStateStore::for_root(broken_root.clone());
            let mut updated_ui = broken_store.candidate_ui();
            updated_ui.candidates_per_page = 6;
            assert_eq!(
                broken_store
                    .apply(SettingsChange::CandidateUi { config: updated_ui })
                    .unwrap_err()
                    .code,
                "runtime_config_read_failed"
            );
            assert!(!broken_root.ui_preferences_path().exists());

            // Fuzzy pinyin settings round-trip through engine.json.
            let initial = store.get().unwrap();
            assert_eq!(
                initial.fuzzy_pinyin,
                yivacy_host::FuzzyPinyinConfig::default()
            );
            let next_fuzzy = yivacy_host::FuzzyPinyinConfig {
                zh_z: true,
                n_l: true,
                ..yivacy_host::FuzzyPinyinConfig::default()
            };
            let updated_fuzzy = store
                .apply(SettingsChange::FuzzyPinyin {
                    fuzzy_pinyin: next_fuzzy,
                })
                .unwrap();
            assert_eq!(updated_fuzzy.fuzzy_pinyin, next_fuzzy);
            assert_eq!(store.get().unwrap().fuzzy_pinyin, next_fuzzy);
        }
    };

    (recovery) => {
        use super::*;

        #[test]
        fn detects_corrupt_documents_backs_up_and_restores_defaults() {
            let dir = crate::settings::tests::TempDir::new("recovery");
            let root = DataRoot::from_path(dir.0.join("data")).unwrap();
            root.ensure_layout().unwrap();
            let store = SettingsStateStore::for_root(root.clone());

            assert!(issues(&root).unwrap().is_empty());

            std::fs::write(root.ui_preferences_path(), "{ bad json").unwrap();
            std::fs::write(root.engine_parameters_path(), r#"{"unexpected":true}"#).unwrap();

            let found = issues(&root).unwrap();
            assert_eq!(found.len(), 2);
            assert!(found.iter().any(|issue| {
                matches!(issue.file, ConfigFile::Ui) && issue.location.starts_with("行 ")
            }));
            assert!(found
                .iter()
                .any(|issue| matches!(issue.file, ConfigFile::Engine)));

            let ui_restored = restore(&store, ConfigFile::Ui).unwrap();
            assert!(std::path::Path::new(ui_restored.as_ref().unwrap()).is_file());
            assert_eq!(
                store.candidate_ui(),
                crate::ui_preferences::UiPreferences::default().candidate_ui
            );

            let engine_restored = restore(&store, ConfigFile::Engine).unwrap();
            assert!(std::path::Path::new(engine_restored.as_ref().unwrap()).is_file());
            assert!(issues(&root).unwrap().is_empty());
        }
    };

    (commands) => {
        use super::*;
        use yivacy_host::DataRoot;

        #[test]
        fn restore_config_actions_notify_ui_only_for_ui_and_restart_only_for_engine() {
            let dir = crate::settings::tests::TempDir::new("commands");
            let root = DataRoot::from_path(dir.0.join("data")).unwrap();
            root.ensure_layout().unwrap();
            let store = SettingsStateStore::for_root(root);

            let mut ui_notified = false;
            let mut engine_restarted = false;
            let ui_res = restore_config_with_actions(
                &store,
                crate::settings::recovery::ConfigFile::Ui,
                |_| ui_notified = true,
                || {
                    engine_restarted = true;
                    true
                },
            )
            .unwrap();
            assert!(ui_notified);
            assert!(!engine_restarted);
            assert!(!ui_res.engine_applied);

            let mut ui_notified_2 = false;
            let engine_res = restore_config_with_actions(
                &store,
                crate::settings::recovery::ConfigFile::Engine,
                |_| ui_notified_2 = true,
                || {
                    engine_restarted = true;
                    true
                },
            )
            .unwrap();
            assert!(!ui_notified_2);
            assert!(engine_restarted);
            assert!(engine_res.engine_applied);
        }
    };
}

pub(super) use yivacy_tests;
