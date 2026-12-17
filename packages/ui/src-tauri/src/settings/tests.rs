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
        fn model_discovery_uses_installed_identity_while_disabled() {
            let dir = crate::settings::tests::TempDir::new("catalog-model");
            let root = DataRoot::from_path(&dir.0).unwrap();
            root.ensure_layout().unwrap();
            for id in ["import-1", "import-99"] {
                let path = root.octagram_model(id).unwrap();
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, b"model").unwrap();
            }
            let config = RuntimeConfig {
                octagram_model_id: Some("import-1".into()),
                octagram_model_enabled: false,
                ..RuntimeConfig::default()
            };
            let model = discover_octagram_model(&root, &config).unwrap();
            assert_eq!(model.id, "import-1");
            assert!(!model.enabled);
            assert!(discover_octagram_model(&root, &RuntimeConfig::default()).is_none());
        }

        #[test]
        fn requires_an_image_and_a_complete_matching_source_manifest() {
            let dir = crate::settings::tests::TempDir::new("catalog");
            let root = DataRoot::from_path(&dir.0).unwrap();
            root.ensure_layout().unwrap();

            assert!(import_file_name(Path::new("extra.gram"), "gram", "bad").is_ok());
            assert!(import_file_name(Path::new("wrong.yaml"), "gram", "bad").is_err());

            let dict_path = root.dictionary_source_path("base.dict.yaml").unwrap();
            std::fs::write(&dict_path, "---\nname: core\n...\n中\tzhong\t10\n").unwrap();
            let extra_path = root.dictionary_source_path("extra.dict.yaml").unwrap();
            std::fs::write(
                &extra_path,
                "---\nname: extras\n...\n世\tshi\t10\n界\tjie\t10\n",
            )
            .unwrap();

            let assert_stale = || {
                let items = discover_dictionaries(&root);
                assert_eq!(items.len(), 2);
                assert_eq!(items[0].name, "base");
                assert_eq!(items[1].name, "extra");
                assert!(items.iter().all(|item| item.stale && item.rows.is_none()));
            };
            assert_stale();

            let loaded =
                yivacy_host::files::read_dictionary_sources(&root.dictionary_dir()).unwrap();
            let mut report = yivacy_dict::importer::build_sources(
                yivacy_host::files::dictionary_source_inputs(&loaded),
                yivacy_dict::importer::BuildOptions::default(),
            )
            .unwrap();
            let write_build = |manifest: &BuildManifest| {
                root.transaction()
                    .write_dictionary_build(
                        report.dictionary.to_image_bytes(),
                        &serde_json::to_vec(manifest).unwrap(),
                    )
                    .unwrap();
            };
            report
                .manifest
                .files
                .sort_unstable_by(|left, right| right.file.cmp(&left.file));
            write_build(&report.manifest);
            let fresh = discover_dictionaries(&root);
            assert_eq!(fresh.len(), 2);
            assert!(fresh.iter().all(|item| !item.stale));
            assert_eq!(fresh[0].name, "core");
            assert_eq!(fresh[0].rows, Some(1));
            assert_eq!(fresh[1].name, "extras");
            assert_eq!(fresh[1].rows, Some(2));

            let mut invalid = report.manifest.clone();
            invalid.files[1] = invalid.files[0].clone();
            write_build(&invalid);
            assert_stale();

            invalid.files.pop().unwrap();
            write_build(&invalid);
            assert_stale();

            // Appending to source invalidates manifest size match immediately.
            write_build(&report.manifest);
            std::fs::write(
                &dict_path,
                "---\nname: core\n...\n中\tzhong\t10\n国\tguo\t5\n",
            )
            .unwrap();
            assert_stale();
        }
    };

    (octagram) => {
        use super::*;

        #[test]
        fn disabling_and_reenabling_preserve_the_installed_model() {
            let dir = crate::settings::tests::TempDir::new("octagram-toggle");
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

            let disabled = set_octagram_model_enabled(&root, false)
                .unwrap()
                .octagram_model
                .unwrap();
            assert_eq!(disabled.id, id);
            assert!(!disabled.enabled);
            let persisted = root.read_runtime_config().unwrap().unwrap();
            assert_eq!(persisted.octagram_model_id.as_deref(), Some(id.as_str()));
            assert_eq!(persisted.active_octagram_model_id(), None);

            let enabled = set_octagram_model_enabled(&root, true)
                .unwrap()
                .octagram_model
                .unwrap();
            assert_eq!(enabled.id, id);
            assert!(enabled.enabled);
            assert_eq!(
                root.read_runtime_config()
                    .unwrap()
                    .unwrap()
                    .active_octagram_model_id(),
                Some(id.as_str())
            );
        }
    };

    (dictionaries) => {
        use super::*;
        use crate::settings::catalog::discover_dictionaries;
        use crate::settings::tests::TempDir;
        use std::fs;

        #[test]
        fn source_edits_remain_private_when_building_fails() {
            let temp = TempDir::new("dictionary-build-failure");
            let root = DataRoot::from_path(temp.0.join("data")).unwrap();
            root.ensure_layout().unwrap();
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

            let imported = import_dictionary_from_paths(&root, &inputs, |source, _| {
                assert!(source.join(original).is_file());
                assert!(source.join("one.dict.yaml").is_file());
                assert!(source.join("two.dict.yaml").is_file());
                Err(UiError::new("invalid_dictionary_source"))
            });
            assert_eq!(imported.err().unwrap().code, "invalid_dictionary_source");

            let removed = remove_dictionaries(&root, &[original.to_owned()], |source, _| {
                assert!(!source.join(original).exists());
                assert_eq!(fs::read(&original_path).unwrap(), b"original");
                Err(UiError::new("dictionary_build_failed"))
            });
            assert_eq!(removed.err().unwrap().code, "dictionary_build_failed");
            assert_eq!(fs::read(&original_path).unwrap(), b"original");
            assert_eq!(
                discover_dictionary_sources(&root.dictionary_dir())
                    .unwrap()
                    .len(),
                1
            );
            assert_eq!(fs::read(root.dictionary_cache()).unwrap(), b"old image");
            assert_eq!(
                fs::read(root.dictionary_manifest()).unwrap(),
                b"old manifest"
            );
        }

        #[test]
        fn removal_validates_the_whole_batch_and_builds_only_the_survivors() {
            let temp = TempDir::new("dictionary-batch");
            let root = DataRoot::from_path(temp.0.join("data")).unwrap();
            root.ensure_layout().unwrap();
            let files = ["a.dict.yaml", "b.dict.yaml", "c.dict.yaml"].map(String::from);
            for file in &files {
                fs::write(root.dictionary_source_path(file).unwrap(), file).unwrap();
            }
            for (batch, error) in [
                (vec![], "invalid_dictionary_file"),
                (
                    vec![files[0].clone(), files[0].clone()],
                    "invalid_dictionary_file",
                ),
                (
                    vec![files[0].clone(), "../b.dict.yaml".into()],
                    "invalid_dictionary_file",
                ),
                (
                    vec![files[0].clone(), "gone.dict.yaml".into()],
                    "dictionary_not_found",
                ),
            ] {
                assert_eq!(
                    remove_dictionaries(&root, &batch, |_, _| panic!(
                        "invalid batch reached builder"
                    ))
                    .unwrap_err()
                    .code,
                    error
                );
            }
            for n in [2, 3] {
                let result = remove_dictionaries(&root, &files[..n], |source, _| {
                    let staged = discover_dictionary_sources(source).unwrap();
                    assert_eq!(
                        staged.iter().map(|s| &s.file).collect::<Vec<_>>(),
                        files[n..].iter().collect::<Vec<_>>()
                    );
                    assert_eq!(
                        discover_dictionary_sources(&root.dictionary_dir())
                            .unwrap()
                            .len(),
                        3
                    );
                    Err(UiError::new("dictionary_build_failed"))
                });
                assert_eq!(result.unwrap_err().code, "dictionary_build_failed");
            }
        }

        #[test]
        fn published_manifest_matches_kept_and_imported_source_metadata() {
            let temp = TempDir::new("dictionary-build-freshness");
            let root = DataRoot::from_path(temp.0.join("data")).unwrap();
            root.ensure_layout().unwrap();
            let kept = "kept.dict.yaml";
            fs::write(
                root.dictionary_source_path(kept).unwrap(),
                "---\nname: kept\n...\n你\tni\t10\n",
            )
            .unwrap();

            let stage = stage_sources(&root, &[]).unwrap();
            let imported = String::from("added.dict.yaml");
            fs::write(
                stage.directory().join(&imported),
                "---\nname: added\n...\n好\thao\t10\n",
            )
            .unwrap();
            let loaded = yivacy_host::files::read_dictionary_sources(stage.directory()).unwrap();
            let report = yivacy_dict::importer::build_sources(
                yivacy_host::files::dictionary_source_inputs(&loaded),
                yivacy_dict::importer::BuildOptions::default(),
            )
            .unwrap();
            assert!(report.diagnostics.is_empty());
            fs::write(
                stage.directory().join(DataRoot::DICTIONARY_CACHE),
                report.dictionary.to_image_bytes(),
            )
            .unwrap();
            fs::write(
                stage.directory().join(DataRoot::DICTIONARY_MANIFEST),
                serde_json::to_vec(&report.manifest).unwrap(),
            )
            .unwrap();

            root.transaction()
                .publish_dictionary(&stage, DictionaryEdit::Import(&[imported]))
                .unwrap();
            let items = discover_dictionaries(&root);
            assert_eq!(items.len(), 2);
            assert!(items.iter().all(|item| !item.stale && item.rows == Some(1)));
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

            let extensions = yivacy_host::ExtensionConfig {
                emoji_enabled: !initial.extensions.emoji_enabled,
                ..initial.extensions
            };
            let state = store
                .apply(SettingsChange::Extensions { extensions })
                .unwrap();
            assert_eq!(state.extensions, extensions);
            assert_eq!(store.get().unwrap().extensions, extensions);

            let state = store
                .apply(SettingsChange::Learning { enabled: false })
                .unwrap();
            assert!(!state.learning_enabled);

            assert!(initial.octagram_context_enabled);
            let state = store
                .apply(SettingsChange::OctagramContext { enabled: false })
                .unwrap();
            assert!(!state.octagram_context_enabled);

            assert!(initial.reranker_enabled);
            let state = store
                .apply(SettingsChange::Reranker { enabled: false })
                .unwrap();
            assert!(!state.reranker_enabled);

            assert!(initial.reranker_context_enabled);
            let state = store
                .apply(SettingsChange::RerankerContext { enabled: false })
                .unwrap();
            assert!(!state.reranker_context_enabled);
            assert!(!store.get().unwrap().reranker_context_enabled);

            assert_eq!(
                initial.candidate_tags,
                crate::ui_preferences::CandidateTagConfig::DEFAULT
            );
            let custom_tags = crate::ui_preferences::CandidateTagConfig {
                gram: false,
                user: true,
                onnx: false,
                correction: true,
            };
            let state = store
                .apply(SettingsChange::CandidateTags {
                    candidate_tags: custom_tags,
                })
                .unwrap();
            assert_eq!(state.candidate_tags, custom_tags);
            assert_eq!(store.candidate_tags(), custom_tags);

            let state = store
                .apply(SettingsChange::Abbreviation {
                    id: AbbreviationPreset::Retroflex,
                    enabled: true,
                })
                .unwrap();
            assert!(state.retroflex_abbreviation);

            let mut ui = store.candidate_ui();
            ui.candidates_per_page = 5;
            let state = store
                .apply(SettingsChange::CandidateUi {
                    config: Box::new(ui.clone()),
                })
                .unwrap();
            assert_eq!(store.candidate_ui().candidates_per_page, 5);
            assert_eq!(state.candidate_tags, custom_tags);
            assert_eq!(store.candidate_tags(), custom_tags);

            let updated_tags = crate::ui_preferences::CandidateTagConfig {
                gram: true,
                user: false,
                onnx: true,
                correction: false,
            };
            let state = store
                .apply(SettingsChange::CandidateTags {
                    candidate_tags: updated_tags,
                })
                .unwrap();
            assert_eq!(state.candidate_tags, updated_tags);
            assert_eq!(state.candidate_ui.candidates_per_page, 5);

            ui.colors.accent = "bad".into();
            assert_eq!(
                store
                    .apply(SettingsChange::CandidateUi {
                        config: Box::new(ui)
                    })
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
                    .apply(SettingsChange::CandidateUi {
                        config: Box::new(updated_ui),
                    })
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
            assert_eq!(
                store.candidate_tags(),
                crate::ui_preferences::CandidateTagConfig::DEFAULT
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

        #[test]
        fn guide_link_allowlist_and_pending_section_roundtrip() {
            assert_eq!(
                serde_json::from_str::<GuideExternalLink>(r#""rime_ice""#).unwrap(),
                GuideExternalLink::Ice
            );
            assert_eq!(
                GuideExternalLink::Ice.url(),
                "https://github.com/iDvel/rime-ice"
            );
            assert_eq!(
                serde_json::from_str::<GuideExternalLink>(r#""rime_wanxiang""#).unwrap(),
                GuideExternalLink::Wanxiang
            );
            assert_eq!(
                GuideExternalLink::Wanxiang.url(),
                "https://github.com/amzxyz/rime-wanxiang"
            );
            assert_eq!(
                serde_json::from_str::<GuideExternalLink>(r#""rime_wanxiang_data""#).unwrap(),
                GuideExternalLink::WanxiangData
            );
            assert_eq!(
                GuideExternalLink::WanxiangData.url(),
                "https://github.com/amzxyz/rime-wanxiang-data"
            );
            assert!(
                serde_json::from_str::<GuideExternalLink>(r#""https://evil.example""#).is_err()
            );

            let pending = crate::settings::PendingSettingsSection::default();
            assert_eq!(pending.take(), None);
            pending.set("guide");
            assert_eq!(pending.take(), Some("guide"));
            assert_eq!(pending.take(), None);
        }
    };
}

pub(super) use yivacy_tests;
