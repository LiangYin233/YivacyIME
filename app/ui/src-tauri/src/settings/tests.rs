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

    (octagram) => {
        use super::*;
        use crate::settings::tests::TempDir;

        #[test]
        fn installed_model_survives_disable_reenable_and_discovery() {
            let dir = TempDir::new("octagram-toggle");
            let root = DataRoot::from_path(&dir.0).unwrap();
            root.ensure_layout().unwrap();
            let mut bytes = [0u8; 52];
            let format = b"Rime::Grammar/1.0";
            bytes[..format.len()].copy_from_slice(format);
            bytes[36..40].copy_from_slice(&2u32.to_le_bytes());
            bytes[40..44].copy_from_slice(&4i32.to_le_bytes());
            bytes[48..52].copy_from_slice(&1u32.to_le_bytes());
            let staged = root
                .stage_octagram_model(
                    &bytes[..],
                    &OctagramMetadata {
                        name: "current".into(),
                    },
                )
                .unwrap();
            let config = root.transaction().replace_octagram_model(staged).unwrap();
            let id = config.octagram_model_id.unwrap();
            let leftover = root.octagram_model("import-99").unwrap();
            std::fs::create_dir_all(leftover.parent().unwrap()).unwrap();
            std::fs::write(leftover, bytes).unwrap();
            // Disabling keeps the installed model referenced but inactive.
            let state = set_octagram_model_enabled(&root, false).unwrap();
            let disabled = state.octagram_model.unwrap();
            assert_eq!(disabled.id, id);
            assert!(!disabled.enabled);
            let persisted = root.read_runtime_config().unwrap().unwrap();
            assert_eq!(persisted.octagram_model_id.as_deref(), Some(id.as_str()));
            assert_eq!(persisted.active_octagram_model_id(), None);
            // Discovery reports the installed identity and metadata name while disabled.
            let discovered = discover_octagram_model(&root, &persisted).unwrap();
            assert_eq!(discovered.id, id);
            assert_eq!(discovered.name, "current");
            assert!(!discovered.enabled);
            // Re-enabling makes the same installed model active.
            let state = set_octagram_model_enabled(&root, true).unwrap();
            let enabled = state.octagram_model.unwrap();
            assert_eq!(enabled.id, id);
            assert!(enabled.enabled);
            let active = root.read_runtime_config().unwrap().unwrap();
            assert_eq!(active.active_octagram_model_id(), Some(id.as_str()));
            // Imported model files must use the expected `.gram` extension.
            assert!(gram_file_name(Path::new("extra.gram")).is_ok());
            assert!(gram_file_name(Path::new("wrong.yaml")).is_err());
        }
    };

    (dictionaries) => {
        use super::*;
        use crate::settings::tests::TempDir;
        use std::fs;

        #[test]
        fn production_builder_compiles_a_snapshot_without_an_external_program() {
            let temp = TempDir::new("in-process-builder");
            let source = temp.0.join("sample.dict.yaml");
            fs::write(
                &source,
                include_bytes!("../../../../../tests/fixtures/dictionary.dict.yaml"),
            )
            .unwrap();
            run_builder(&temp.0, &temp.0).unwrap();
            let image = fs::read(temp.0.join(DataRoot::DICTIONARY_CACHE)).unwrap();
            let manifest = fs::read(temp.0.join(DataRoot::DICTIONARY_MANIFEST)).unwrap();
            assert!(!image.is_empty());
            assert_eq!(
                serde_json::from_slice::<BuildManifest>(&manifest)
                    .unwrap()
                    .files
                    .len(),
                1
            );
            fs::write(source, [0xff, 0xfe]).unwrap();
            assert_eq!(
                run_builder(&temp.0, &temp.0).unwrap_err().code,
                "invalid_dictionary_source"
            );
            assert_eq!(
                fs::read(temp.0.join(DataRoot::DICTIONARY_CACHE)).unwrap(),
                image
            );
            assert_eq!(
                fs::read(temp.0.join(DataRoot::DICTIONARY_MANIFEST)).unwrap(),
                manifest
            );
        }

        fn build_report(directory: &Path) -> yivacy_dict::importer::BuildReport {
            yivacy_host::files::build_dictionary_directory(directory).unwrap()
        }

        fn build_into(directory: &Path) -> yivacy_dict::importer::BuildReport {
            let report = build_report(directory);
            fs::write(
                directory.join(DataRoot::DICTIONARY_CACHE),
                report.dictionary.to_image_bytes(),
            )
            .unwrap();
            fs::write(
                directory.join(DataRoot::DICTIONARY_MANIFEST),
                serde_json::to_vec(&report.manifest).unwrap(),
            )
            .unwrap();
            report
        }

        #[test]
        fn dictionary_build_failures_keep_live_sources_and_cache_private() {
            let temp = TempDir::new("dictionary-build-failure");
            let root = DataRoot::from_path(temp.0.join("data")).unwrap();
            root.ensure_layout().unwrap();
            let live_sources = || discover_dictionary_sources(&root.dictionary_dir()).unwrap();
            let original = "original.dict.yaml";
            let original_path = root.dictionary_source_path(original).unwrap();
            fs::write(&original_path, b"original").unwrap();
            let inputs = [temp.0.join("one.dict.yaml"), temp.0.join("two.dict.yaml")];
            for path in &inputs {
                fs::write(path, b"import").unwrap();
            }
            root.transaction()
                .write_dictionary_build(b"old image", b"old manifest")
                .unwrap();
            // Import builds from a private snapshot holding kept and new sources.
            let imported = import_dictionary_from_paths(&root, &inputs, |source, _| {
                assert!(source.join(original).is_file());
                assert!(source.join("one.dict.yaml").is_file());
                assert!(source.join("two.dict.yaml").is_file());
                Err(UiError::new("invalid_dictionary_source"))
            });
            assert_eq!(imported.err().unwrap().code, "invalid_dictionary_source");
            // Removal hides the removed source only in the stage while the live file stays.
            let removed = remove_dictionaries(&root, &[original.to_owned()], |source, _| {
                assert!(!source.join(original).exists());
                assert_eq!(fs::read(&original_path).unwrap(), b"original");
                Err(UiError::new("dictionary_build_failed"))
            });
            assert_eq!(removed.err().unwrap().code, "dictionary_build_failed");
            assert_eq!(fs::read(&original_path).unwrap(), b"original");
            assert_eq!(live_sources().len(), 1);
            assert_eq!(fs::read(root.dictionary_cache()).unwrap(), b"old image");
            assert_eq!(
                fs::read(root.dictionary_manifest()).unwrap(),
                b"old manifest"
            );
            // Whole-batch validation rejects bad removals before any builder runs.
            let temp = TempDir::new("dictionary-batch");
            let root = DataRoot::from_path(temp.0.join("data")).unwrap();
            root.ensure_layout().unwrap();
            let live_sources = || discover_dictionary_sources(&root.dictionary_dir()).unwrap();
            let files = ["a.dict.yaml", "b.dict.yaml", "c.dict.yaml"].map(String::from);
            for file in &files {
                fs::write(root.dictionary_source_path(file).unwrap(), file).unwrap();
            }
            let duplicate = vec![files[0].clone(), files[0].clone()];
            let traversal = vec![files[0].clone(), "../b.dict.yaml".into()];
            let missing = vec![files[0].clone(), "gone.dict.yaml".into()];
            for (batch, error) in [
                (vec![], "invalid_dictionary_file"),
                (duplicate, "invalid_dictionary_file"),
                (traversal, "invalid_dictionary_file"),
                (missing, "dictionary_not_found"),
            ] {
                let result = remove_dictionaries(&root, &batch, |_, _| {
                    panic!("invalid batch reached builder")
                });
                assert_eq!(result.unwrap_err().code, error);
            }
            // A valid partial batch stages only the survivors while live sources stay intact.
            for n in [2, 3] {
                let result = remove_dictionaries(&root, &files[..n], |source, _| {
                    let staged = discover_dictionary_sources(source).unwrap();
                    let staged_names: Vec<_> = staged.iter().map(|source| &source.file).collect();
                    assert_eq!(staged_names, files[n..].iter().collect::<Vec<_>>());
                    assert_eq!(live_sources().len(), 3);
                    Err(UiError::new("dictionary_build_failed"))
                });
                assert_eq!(result.unwrap_err().code, "dictionary_build_failed");
            }
        }

        #[test]
        fn published_and_discovered_dictionaries_require_fresh_complete_sources() {
            // An import publishes a build whose manifest matches kept and added sources.
            let temp = TempDir::new("dictionary-build-freshness");
            let root = DataRoot::from_path(temp.0.join("data")).unwrap();
            root.ensure_layout().unwrap();
            let write_source = |file, content| {
                fs::write(root.dictionary_source_path(file).unwrap(), content).unwrap()
            };
            write_source("kept.dict.yaml", "---\nname: kept\n...\n你\tni\t10\n");
            let stage = stage_sources(&root, &[]).unwrap();
            let imported = "added.dict.yaml".to_owned();
            let stage_dir = stage.directory();
            fs::write(
                stage_dir.join(&imported),
                "---\nname: added\n...\n好\thao\t10\n",
            )
            .unwrap();
            build_into(stage_dir);
            root.transaction()
                .publish_dictionary(&stage, DictionaryEdit::Import(&[imported]))
                .unwrap();
            let items = discover_dictionaries(&root);
            assert_eq!(items.len(), 2);
            assert!(items.iter().all(|item| !item.stale && item.rows == Some(1)));
            // A complete image and manifest are required before discovery stops being stale.
            let dir = TempDir::new("dictionary-catalog");
            let root = DataRoot::from_path(&dir.0).unwrap();
            root.ensure_layout().unwrap();
            let write_source = |file, content| {
                fs::write(root.dictionary_source_path(file).unwrap(), content).unwrap()
            };
            let dict_path = root.dictionary_source_path("base.dict.yaml").unwrap();
            write_source("base.dict.yaml", "---\nname: core\n...\n中\tzhong\t10\n");
            write_source(
                "extra.dict.yaml",
                "---\nname: extras\n...\n世\tshi\t10\n界\tjie\t10\n",
            );
            let assert_stale = || {
                let items = discover_dictionaries(&root);
                let names: Vec<_> = items.iter().map(|item| item.name.as_str()).collect();
                assert_eq!(names, ["base", "extra"]);
                assert!(items.iter().all(|item| item.stale && item.rows.is_none()));
            };
            assert_stale();
            let mut report = build_report(&root.dictionary_dir());
            let write_build = |manifest: &BuildManifest| {
                root.transaction()
                    .write_dictionary_build(
                        report.dictionary.to_image_bytes(),
                        &serde_json::to_vec(manifest).unwrap(),
                    )
                    .unwrap();
            };
            // Manifest order is irrelevant: discovery matches both sides by filename.
            report.manifest.files.reverse();
            write_build(&report.manifest);
            let fresh = discover_dictionaries(&root);
            assert!(fresh.iter().all(|item| !item.stale));
            assert_eq!((fresh[0].name.as_str(), fresh[0].rows), ("core", Some(1)));
            assert_eq!((fresh[1].name.as_str(), fresh[1].rows), ("extras", Some(2)));
            // Duplicate or missing manifest records are stale.
            let mut invalid = report.manifest.clone();
            invalid.files[1] = invalid.files[0].clone();
            write_build(&invalid);
            assert_stale();
            invalid.files.pop().unwrap();
            write_build(&invalid);
            assert_stale();
            // Appending to a source invalidates the manifest's size match immediately.
            write_build(&report.manifest);
            fs::write(
                &dict_path,
                "---\nname: core\n...\n中\tzhong\t10\n国\tguo\t5\n",
            )
            .unwrap();
            assert_stale();
        }
    };
    (store) => {
        use super::*;
        use crate::settings::{
            AbbreviationToggle, EngineSettingsPatch, PagingShortcutToggle, RuntimeSettingsPatch,
            UiSettingsPatch,
        };
        use crate::ui_preferences::CandidateTagConfig;

        #[test]
        fn candidate_store_reloads_published_changes_from_an_independent_writer() {
            let dir = crate::settings::tests::TempDir::new("candidate-reload");
            let root = DataRoot::from_path(dir.0.join("data")).unwrap();
            let writer = SettingsStateStore::for_root(root.clone());
            let reader = UiPreferencesCache::for_root(root.clone());
            let initial = reader.snapshot();
            let mut ui = initial.candidate_ui.clone();
            ui.candidates_per_page = if ui.candidates_per_page == 5 { 6 } else { 5 };
            writer
                .apply(SettingsChange::Ui(UiSettingsPatch {
                    candidate_ui: Some(Box::new(ui.clone())),
                    ..Default::default()
                }))
                .unwrap();
            let mut tags = initial.candidate_tags;
            tags.user = !tags.user;
            writer
                .apply(SettingsChange::Ui(UiSettingsPatch {
                    candidate_tags: Some(tags),
                    ..Default::default()
                }))
                .unwrap();
            assert_eq!(reader.snapshot(), initial);
            let next = reader.reload().unwrap();
            assert_eq!(next, ui_preferences::load(&root));
            assert_eq!(next.candidate_ui, ui);
            assert_eq!(next.candidate_tags, tags);
            assert!(reader.reload().is_none());
        }

        #[test]
        fn store_persists_typed_updates_and_validates_before_writing() {
            let dir = crate::settings::tests::TempDir::new("store");
            let root = DataRoot::from_path(dir.0.join("data")).unwrap();
            let store = SettingsStateStore::for_root(root.clone());
            let apply = |change| store.apply(change).unwrap();
            let apply_err = |change| store.apply(change).unwrap_err();
            let persisted = || store.get().unwrap();
            let initial = persisted();
            assert_eq!(initial.toggle_input_shortcuts, [ToggleModifier::Shift]);
            assert!(!initial.paired_symbols);
            assert!(!initial.paging_shortcuts.contains(&PagingShortcut::Brackets));
            apply(SettingsChange::Runtime(RuntimeSettingsPatch {
                toggle_shortcuts: Some(vec![ToggleModifier::Ctrl]),
                ..Default::default()
            }));
            apply(SettingsChange::Runtime(RuntimeSettingsPatch {
                paging_shortcut: Some(PagingShortcutToggle {
                    id: PagingShortcut::Brackets,
                    enabled: true,
                }),
                ..Default::default()
            }));
            apply(SettingsChange::Runtime(RuntimeSettingsPatch {
                paired_symbols: Some(true),
                ..Default::default()
            }));
            let updated = persisted();
            assert_eq!(updated.toggle_input_shortcuts, [ToggleModifier::Ctrl]);
            assert!(updated.paging_shortcuts.contains(&PagingShortcut::Brackets));
            assert!(updated.paired_symbols);
            // Invalid log levels are rejected before touching the runtime config.
            let error = apply_err(SettingsChange::Runtime(RuntimeSettingsPatch {
                log_level: Some("trace".into()),
                ..Default::default()
            }));
            assert_eq!(error.code, "invalid_log_level");
            let state = apply(SettingsChange::Runtime(RuntimeSettingsPatch {
                log_level: Some("debug".into()),
                ..Default::default()
            }));
            assert_eq!(state.log_level, "debug");
            // Runtime-config, engine-parameter, and UI-preference updates persist and project back.
            let extensions = yivacy_host::ExtensionConfig {
                emoji_enabled: !initial.extensions.emoji_enabled,
                ..initial.extensions
            };
            let state = apply(SettingsChange::Runtime(RuntimeSettingsPatch {
                extensions: Some(extensions),
                ..Default::default()
            }));
            assert_eq!(state.extensions, extensions);
            assert_eq!(persisted().extensions, extensions);
            assert!(initial.learning_enabled && initial.octagram_context_enabled);
            assert!(initial.reranker_enabled && initial.reranker_context_enabled);
            let state = apply(SettingsChange::Engine(EngineSettingsPatch {
                learning_enabled: Some(false),
                ..Default::default()
            }));
            assert!(!state.learning_enabled && !persisted().learning_enabled);
            let state = apply(SettingsChange::Engine(EngineSettingsPatch {
                octagram_context_enabled: Some(false),
                ..Default::default()
            }));
            assert!(!state.octagram_context_enabled && !persisted().octagram_context_enabled);
            let state = apply(SettingsChange::Engine(EngineSettingsPatch {
                reranker_enabled: Some(false),
                ..Default::default()
            }));
            assert!(!state.reranker_enabled && !persisted().reranker_enabled);
            let state = apply(SettingsChange::Engine(EngineSettingsPatch {
                reranker_context_enabled: Some(false),
                ..Default::default()
            }));
            assert!(!state.reranker_context_enabled && !persisted().reranker_context_enabled);
            let abbreviation = SettingsChange::Engine(EngineSettingsPatch {
                abbreviation: Some(AbbreviationToggle {
                    id: AbbreviationPreset::Retroflex,
                    enabled: true,
                }),
                ..Default::default()
            });
            assert!(apply(abbreviation).retroflex_abbreviation);
            let custom_tags = CandidateTagConfig::DEFAULT;
            let state = apply(SettingsChange::Ui(UiSettingsPatch {
                candidate_tags: Some(custom_tags),
                ..Default::default()
            }));
            assert_eq!(
                (
                    state.candidate_tags,
                    ui_preferences::load(&root).candidate_tags
                ),
                (custom_tags, custom_tags)
            );
            let mut ui = state.candidate_ui;
            ui.candidates_per_page = 5;
            let state = apply(SettingsChange::Ui(UiSettingsPatch {
                candidate_ui: Some(Box::new(ui.clone())),
                ..Default::default()
            }));
            assert_eq!(state.candidate_ui.candidates_per_page, 5);
            assert_eq!(
                ui_preferences::load(&root).candidate_ui.candidates_per_page,
                5
            );
            assert_eq!(ui_preferences::load(&root).candidate_tags, custom_tags);
            let updated_tags = CandidateTagConfig {
                gram: true,
                user: false,
                onnx: true,
                correction: false,
            };
            let state = apply(SettingsChange::Ui(UiSettingsPatch {
                candidate_tags: Some(updated_tags),
                ..Default::default()
            }));
            assert_eq!(state.candidate_tags, updated_tags);
            assert_eq!(state.candidate_ui.candidates_per_page, 5);
            let state = apply(SettingsChange::Ui(UiSettingsPatch {
                settings_theme: Some(crate::ui_preferences::SettingsTheme::Dark),
                ..Default::default()
            }));
            assert_eq!(
                state.settings_theme,
                crate::ui_preferences::SettingsTheme::Dark
            );
            assert_eq!(
                ui_preferences::load(&root).settings_theme,
                crate::ui_preferences::SettingsTheme::Dark
            );
            // Invalid candidate UI fails validation and keeps the last valid config on disk.
            ui.colors.accent = "bad".into();
            let error = apply_err(SettingsChange::Ui(UiSettingsPatch {
                candidate_ui: Some(Box::new(ui)),
                ..Default::default()
            }));
            assert_eq!(error.code, "invalid_candidate_ui");
            assert_eq!(
                ui_preferences::load(&root).candidate_ui.candidates_per_page,
                5
            );
            // A corrupt sibling runtime config fails before writing ui.json to disk.
            let broken_dir = crate::settings::tests::TempDir::new("store-sibling-err");
            let broken_root = DataRoot::from_path(broken_dir.0.join("data")).unwrap();
            broken_root.ensure_layout().unwrap();
            std::fs::write(broken_root.desired_config_path(), "{ invalid json").unwrap();
            let broken_store = SettingsStateStore::for_root(broken_root.clone());
            let mut updated_ui = ui_preferences::load(&broken_root).candidate_ui;
            updated_ui.candidates_per_page = 6;
            let error = broken_store
                .apply(SettingsChange::Ui(UiSettingsPatch {
                    candidate_ui: Some(Box::new(updated_ui)),
                    ..Default::default()
                }))
                .unwrap_err();
            assert_eq!(error.code, "runtime_config_read_failed");
            assert!(!broken_root.ui_preferences_path().exists());
            // Fuzzy pinyin settings round-trip through engine.json.
            let next_fuzzy = yivacy_host::FuzzyPinyinConfig {
                zh_z: true,
                n_l: true,
                ..yivacy_host::FuzzyPinyinConfig::default()
            };
            let updated = apply(SettingsChange::Engine(EngineSettingsPatch {
                fuzzy_pinyin: Some(next_fuzzy),
                ..Default::default()
            }));
            assert_eq!(updated.fuzzy_pinyin, next_fuzzy);
            assert_eq!(persisted().fuzzy_pinyin, next_fuzzy);
        }
    };
    (recovery) => {
        use super::*;

        #[test]
        fn detects_corrupt_documents_backs_up_and_restores_defaults() {
            let dir = crate::settings::tests::TempDir::new("recovery");
            let root = DataRoot::from_path(dir.0.join("data")).unwrap();
            root.ensure_layout().unwrap();
            std::fs::write(root.ui_preferences_path(), "{ bad json").unwrap();
            std::fs::write(root.engine_parameters_path(), r#"{"unexpected":true}"#).unwrap();
            // Both corrupt documents are reported, with the UI parse error carrying a location.
            let found = issues(&root).unwrap();
            assert_eq!(found.len(), 2);
            assert!(found.iter().any(|issue| {
                matches!(issue.file, ConfigFile::Ui) && issue.location.starts_with("行 ")
            }));
            assert!(found.iter().any(|issue| {
                matches!(issue.file, ConfigFile::Engine) && issue.location.starts_with("行 ")
            }));
            std::fs::write(
                root.engine_parameters_path(),
                r#"{"pinyin":{"max_correction_edits":99}}"#,
            )
            .unwrap();
            let validation_issues = issues(&root).unwrap();
            assert!(validation_issues.iter().any(|issue| {
                matches!(issue.file, ConfigFile::Engine)
                    && issue.location == "pinyin.max_correction_edits"
            }));
            // Restoring backs up the corrupt file and persists defaults.
            let ui_restored = restore(&root, ConfigFile::Ui).unwrap();
            assert!(std::path::Path::new(ui_restored.as_ref().unwrap()).is_file());
            let defaults = crate::ui_preferences::UiPreferences::default();
            let persisted = crate::ui_preferences::load(&root);
            assert_eq!(
                (persisted.candidate_ui, persisted.candidate_tags),
                (defaults.candidate_ui, defaults.candidate_tags)
            );
            let engine_restored = restore(&root, ConfigFile::Engine).unwrap();
            assert!(std::path::Path::new(engine_restored.as_ref().unwrap()).is_file());
            assert!(issues(&root).unwrap().is_empty());
        }
    };

    (commands) => {
        use super::*;
        use crate::settings::recovery::ConfigFile;
        use yivacy_host::DataRoot;

        #[test]
        fn restore_actions_and_guide_allowlist_keep_contracts() {
            let dir = crate::settings::tests::TempDir::new("commands");
            let root = DataRoot::from_path(dir.0.join("data")).unwrap();
            root.ensure_layout().unwrap();
            let store = SettingsStateStore::for_root(root);
            // Restoring UI preferences notifies UIs without restarting the engine.
            let mut ui_notified = 0;
            let mut engine_restarted = false;
            let ui_res = restore_config_with_actions(
                &store,
                ConfigFile::Ui,
                || ui_notified += 1,
                || {
                    engine_restarted = true;
                    true
                },
            )
            .unwrap();
            assert_eq!(ui_notified, 1);
            assert!(!engine_restarted);
            assert!(!ui_res.engine_applied);
            // Restoring engine parameters restarts the engine without notifying UIs.
            let engine_res = restore_config_with_actions(
                &store,
                ConfigFile::Engine,
                || ui_notified += 1,
                || {
                    engine_restarted = true;
                    true
                },
            )
            .unwrap();
            assert_eq!(ui_notified, 1);
            assert!(engine_restarted);
            assert!(engine_res.engine_applied);
            // Only the allowlisted guide links deserialize and resolve to their exact URLs.
            let link = serde_json::from_str::<GuideExternalLink>(r#""rime_ice""#).unwrap();
            assert_eq!(link, GuideExternalLink::Ice);
            assert_eq!(link.url(), "https://github.com/iDvel/rime-ice");
            let link = serde_json::from_str::<GuideExternalLink>(r#""rime_wanxiang""#).unwrap();
            assert_eq!(link, GuideExternalLink::Wanxiang);
            assert_eq!(link.url(), "https://github.com/amzxyz/rime-wanxiang");
            let link =
                serde_json::from_str::<GuideExternalLink>(r#""rime_wanxiang_data""#).unwrap();
            assert_eq!(link, GuideExternalLink::WanxiangData);
            assert_eq!(link.url(), "https://github.com/amzxyz/rime-wanxiang-data");
            assert!(
                serde_json::from_str::<GuideExternalLink>(r#""https://evil.example""#).is_err()
            );
        }
    };
}

pub(super) use yivacy_tests;
