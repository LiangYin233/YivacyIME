macro_rules! yivacy_tests {
    (support) => {
        use std::sync::atomic::{AtomicU64, Ordering};

        struct TempDir(std::path::PathBuf);
        impl TempDir {
            fn new(label: &str) -> Self {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let path = std::env::temp_dir().join(format!(
                    "yivacy-host-{label}-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::create_dir_all(&path).unwrap();
                Self(path)
            }
            fn path(&self) -> &std::path::Path { &self.0 }
        }
        impl Drop for TempDir {
            fn drop(&mut self) { let _ = std::fs::remove_dir_all(&self.0); }
        }
    };
    (config_file) => {
        yivacy_tests!(support);
        use super::*;
        use serde::{Deserialize, Serialize};

        #[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
        #[serde(deny_unknown_fields)]
        struct SampleDoc {
            count: u32,
        }

        impl Validate for SampleDoc {
            fn validate(&self) -> Result<(), String> {
                if self.count >= 1 { Ok(()) } else { Err("count: lower than 1".to_owned()) }
            }
        }

        impl SampleDoc {
            fn ten() -> Self { Self { count: 10 } }
        }

        #[test]
        fn read_write_and_error_classification_preserve_valid_files_and_detect_bad_inputs() {
            let dir = TempDir::new("cfgfile");
            let path = dir.path().join("sample.json");
            assert!(read::<SampleDoc>(&path).unwrap().is_none());

            // Invalid defaults and writes fail validation without changing the file.
            let invalid_create = read_or_create::<SampleDoc>(&path).unwrap_err();
            assert_eq!(
                (invalid_create.kind, invalid_create.is_read_error()),
                (DataError::InvalidConfig, false)
            );
            assert!(!path.exists());
            write(&path, &SampleDoc::ten()).unwrap();
            let invalid_write = write(&path, &SampleDoc { count: 0 }).unwrap_err();
            assert_eq!(
                (invalid_write.kind, invalid_write.is_read_error()),
                (DataError::InvalidConfig, false)
            );
            assert_eq!(read::<SampleDoc>(&path).unwrap(), Some(SampleDoc::ten()));

            // Trailing bytes and invalid documents classify as read errors.
            std::fs::write(&path, b"{\"count\":10} trailing").unwrap();
            let trailing = read::<SampleDoc>(&path).unwrap_err();
            assert_eq!(
                (trailing.kind, trailing.is_read_error()),
                (DataError::Parse, true)
            );
            std::fs::write(&path, b"{\"count\":0}").unwrap();
            let invalid_read = read::<SampleDoc>(&path).unwrap_err();
            assert_eq!(
                (invalid_read.kind, invalid_read.is_read_error()),
                (DataError::InvalidConfig, true)
            );
        }
    };
    (config) => {
        use super::*;

        #[test]
        fn runtime_and_engine_configs_validate_and_round_trip() {
            let runtime = RuntimeConfig::default();
            runtime.validate().unwrap();
            assert_eq!(runtime.active_octagram_model_id(), None);
            let mut model = RuntimeConfig {
                octagram_model_id: Some("import-1".into()),
                ..runtime.clone()
            };
            assert_eq!(model.active_octagram_model_id(), Some("import-1"));
            model.octagram_model_enabled = false;
            assert_eq!(model.active_octagram_model_id(), None);
            let decoded: RuntimeConfig =
                serde_json::from_slice(&serde_json::to_vec(&model).unwrap()).unwrap();
            assert_eq!(decoded, model);
            assert_eq!(decoded.octagram_model_id.as_deref(), Some("import-1"));

            for invalid in [
                RuntimeConfig {
                    toggle_input_shortcuts: vec![ToggleShortcutKey::LeftShift; 2],
                    ..runtime.clone()
                },
                RuntimeConfig {
                    paging_shortcuts: vec![PagingShortcut::PageUpDown; 2],
                    ..runtime.clone()
                },
                RuntimeConfig {
                    octagram_model_id: Some("INVALID".into()),
                    ..runtime.clone()
                },
                RuntimeConfig {
                    log_level: "trace".into(),
                    ..runtime
                },
            ] {
                assert!(invalid.validate().is_err(), "accepted {invalid:?}");
            }

            let engine_cfg = EngineConfig::default();
            let json = serde_json::to_vec(&engine_cfg).unwrap();
            let parsed: EngineConfig = crate::config_file::parse_validated_json(&json).unwrap();
            let (params, server) = parsed.into_parts();
            assert_eq!(server, ServerParameters::DEFAULT);
            assert_eq!(params.pinyin, engine_cfg.pinyin);

            let rejected: [&[u8]; 4] = [
                br#"{"unknown":1}"#,
                br#"{"server":{"frame_timeout_ms":0}}"#,
                br#"{"pinyin":{"max_correction_edits":3}}"#,
                br#"{"pinyin":{"abbreviations":[{"kind":"initial_prefixes","prefixes":["xyz"]}]}}"#,
            ];
            for invalid in rejected {
                assert!(
                    crate::config_file::parse_validated_json::<EngineConfig>(invalid).is_err(),
                    "accepted {}",
                    String::from_utf8_lossy(invalid)
                );
            }
        }

        #[test]
        fn build_key_mappings_projects_toggle_and_paging_shortcuts() {
            use yivacy_rules::key_codes::{VK_LSHIFT, VK_OEM_MINUS, VK_OEM_PLUS, VK_RSHIFT, VK_SHIFT};
            use yivacy_rules::{CandidateNav, KeyOutput};

            let all_defaults = crate::key_mappings::build_key_mappings(
                &[ToggleShortcutKey::LeftShift, ToggleShortcutKey::RightShift],
                &[PagingShortcut::PageUpDown, PagingShortcut::MinusEquals],
            );
            for key in [VK_SHIFT, VK_LSHIFT, VK_RSHIFT] {
                assert!(
                    all_defaults
                        .iter()
                        .any(|m| m.key.virtual_key == key && m.output == KeyOutput::ToggleInputMode),
                    "missing toggle mapping for {key}"
                );
            }
            assert!(all_defaults.iter().any(|m| {
                m.key.virtual_key == VK_OEM_MINUS
                    && m.key.modifiers.0 == 0
                    && m.output
                        == KeyOutput::Navigate {
                            nav: CandidateNav::Page { delta: -1 },
                        }
            }));

            let left_only_no_minus = crate::key_mappings::build_key_mappings(
                &[ToggleShortcutKey::LeftShift],
                &[PagingShortcut::PageUpDown],
            );
            assert!(left_only_no_minus
                .iter()
                .filter(|m| m.output == KeyOutput::ToggleInputMode)
                .all(|m| m.key.virtual_key == VK_LSHIFT));
            assert_eq!(
                left_only_no_minus
                    .iter()
                    .filter(|m| {
                        m.output == KeyOutput::PassThrough
                            && m.key.modifiers.0 == 0
                            && matches!(m.key.virtual_key, VK_OEM_MINUS | VK_OEM_PLUS)
                    })
                    .count(),
                2
            );
        }
    };
    (files) => {
        yivacy_tests!(support);
        use super::*;

        #[test]
        fn atomic_writes_if_absent_and_sha256_match_contracts() {
            let dir = TempDir::new("files");
            let target = dir.path().join("nested").join("payload.bin");

            write_atomic(&target, b"first").unwrap();
            write_atomic(&target, b"abc").unwrap();
            assert_eq!(std::fs::read(&target).unwrap(), b"abc");

            // No leftover temp files remain next to target.
            let entries: Vec<_> = std::fs::read_dir(target.parent().unwrap())
                .unwrap()
                .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            assert_eq!(entries, vec!["payload.bin"]);

            // SHA-256 matches standard NIST vector for "abc".
            let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
            assert_eq!(sha256_bytes(b"abc"), expected);
            assert_eq!(sha256_file(&target).unwrap(), expected);

            let guard_target = dir.path().join("once.txt");
            assert!(atomic_copy_bytes_if_absent(&guard_target, b"initial").unwrap());
            assert!(!atomic_copy_bytes_if_absent(&guard_target, b"overwrite").unwrap());
            assert_eq!(std::fs::read(&guard_target).unwrap(), b"initial");

            let dict_dir = dir.path().join("dicts");
            assert!(!has_dictionary_sources(&dict_dir));
            std::fs::create_dir_all(dict_dir.join("nested.dict.yaml")).unwrap();
            std::fs::write(dict_dir.join(".dict.yaml"), b"ignored").unwrap();
            std::fs::write(dict_dir.join("notes.yaml"), b"ignored").unwrap();
            assert!(!has_dictionary_sources(&dict_dir));
            std::fs::write(dict_dir.join("base.dict.yaml"), b"---\nname: base\n...\n").unwrap();
            assert!(has_dictionary_sources(&dict_dir));
        }
    };
    (log_timestamp) => {
        use super::*;

        #[test]
        fn calendar_fields_follow_the_unix_epoch_and_offset() {
            assert_eq!(utc_iso8601(0), "1970-01-01T00:00:00Z");
            assert_eq!(utc_iso8601(1_700_000_000), "2023-11-14T22:13:20Z");
            assert_eq!(utc_iso8601(951_782_400), "2000-02-29T00:00:00Z");
            assert_eq!(utc_iso8601(-1), "1969-12-31T23:59:59Z");
            let time = date_time_at(1_700_000_000, 480);
            assert_eq!(
                (time.year, time.month, time.day, time.hour, time.minute, time.second),
                (2023, 11, 15, 6, 13, 20)
            );
            assert_eq!((time.weekday, time.unix_seconds), (3, 1_700_000_000));
            assert_eq!(date_time_at(0, 0).weekday, 4);
        }
    };
    (data_transaction) => {
        yivacy_tests!(support);
        use super::*;

        #[test]
        fn failed_dictionary_publication_reverses_source_moves_before_image_replacement() {
            let dir = TempDir::new("dictionary-publish");
            let root = DataRoot::from_path(dir.path().join("data")).unwrap();
            root.ensure_layout().unwrap();
            let mut tx = root.transaction();
            tx.write_dictionary_build(b"old image", b"old manifest").unwrap();

            let stage = root.stage_resource().unwrap();
            let first = "first.dict.yaml".to_owned();
            let missing = "missing.dict.yaml".to_owned();
            fs::write(stage.directory().join(&first), b"first").unwrap();
            fs::write(stage.directory().join(DataRoot::DICTIONARY_CACHE), b"new image").unwrap();
            assert!(tx
                .publish_dictionary(&stage, DictionaryEdit::Import(&[first.clone(), missing]))
                .is_err());
            assert!(!root.dictionary_source_path(&first).unwrap().exists());
            assert_eq!(fs::read(stage.directory().join(&first)).unwrap(), b"first");

            let original = "original.dict.yaml";
            let original_path = root.dictionary_source_path(original).unwrap();
            fs::write(&original_path, b"original").unwrap();
            let failed = root.stage_resource().unwrap();
            let second = "second.dict.yaml";
            let second_path = root.dictionary_source_path(second).unwrap();
            let files = [original.to_owned(), second.to_owned()];
            // The second move fails, then both moves succeed but image replacement fails.
            for populated in [false, true] {
                if populated {
                    fs::write(&second_path, b"second").unwrap();
                }
                assert!(matches!(
                    tx.publish_dictionary(&failed, DictionaryEdit::Remove(&files)),
                    Err(DictionaryPublishError::Write(_))
                ));
                assert_eq!(fs::read(&original_path).unwrap(), b"original");
                if populated {
                    assert_eq!(fs::read(&second_path).unwrap(), b"second");
                }
                assert_eq!(fs::read(root.dictionary_cache()).unwrap(), b"old image");
                assert_eq!(fs::read(root.dictionary_manifest()).unwrap(), b"old manifest");
            }

            // A missing manifest is past the commit point: do not restore old sources.
            fs::write(failed.directory().join(DataRoot::DICTIONARY_CACHE), b"new image").unwrap();
            assert!(matches!(
                tx.publish_dictionary(&failed, DictionaryEdit::Remove(&files)),
                Err(DictionaryPublishError::Manifest(_))
            ));
            assert!(!original_path.exists() && !second_path.exists());
            assert_eq!(fs::read(root.dictionary_cache()).unwrap(), b"new image");
            assert_eq!(fs::read(root.dictionary_manifest()).unwrap(), b"old manifest");
            assert!(!fs::read_dir(root.dictionary_dir()).unwrap().any(|entry| {
                entry.unwrap().file_name().to_string_lossy().starts_with("removed-")
            }));
        }

        #[test]
        fn data_root_paths_and_atomic_staging_transactions_maintain_crash_invariants() {
            let dir = TempDir::new("tx");
            let root = DataRoot::from_path(dir.path()).unwrap();
            root.ensure_layout().unwrap();

            // Path validation prevents escaping dictionary/ or models/.
            assert!(root.dictionary_source_path("custom.dict.yaml").is_ok());
            for bad in ["../escape.dict.yaml", "sub/a.dict.yaml", ".dict.yaml", "plain.txt"] {
                assert_eq!(root.dictionary_source_path(bad).unwrap_err(), DataError::InvalidPath);
            }
            assert_eq!(root.octagram_model("UPPER").unwrap_err(), DataError::InvalidIdentifier);
            assert_eq!(root.octagram_model("../bad").unwrap_err(), DataError::InvalidIdentifier);

            // Dropping an unpublished StagedResource cleans up its staging folder.
            let unstaged_payload = {
                let staged = root
                    .stage_octagram_model(&b"temp"[..], &serde_json::json!({"id":"t"}))
                    .unwrap();
                let payload = staged.payload_path();
                assert!(payload.is_file());
                payload
            };
            assert!(!unstaged_payload.exists());

            // Staged -> replaced (published and selected) -> removed cleanly.
            let staged = root
                .stage_octagram_model(&b"gram-bytes"[..], &serde_json::json!({"name":"m1"}))
                .unwrap();
            let mut tx = root.transaction();
            let published = tx.replace_octagram_model(staged).unwrap();
            let published_id = published.octagram_model_id.unwrap();
            assert!(published_id.starts_with("import-"));
            assert_eq!(
                tx.root
                    .read_runtime_config()
                    .unwrap()
                    .unwrap()
                    .octagram_model_id
                    .as_deref(),
                Some(published_id.as_str())
            );
            assert_eq!(
                std::fs::read(tx.root.octagram_model(&published_id).unwrap()).unwrap(),
                b"gram-bytes"
            );

            // Replacing the installed model leaves a single model directory.
            let staged_replacement = root
                .stage_octagram_model(&b"gram-replacement"[..], &serde_json::json!({"name":"m2"}))
                .unwrap();
            let replaced = tx.replace_octagram_model(staged_replacement).unwrap();
            let replaced_id = replaced.octagram_model_id.unwrap();
            assert_ne!(replaced_id, published_id);
            assert!(!tx.root.octagram_model(&published_id).unwrap().exists());
            assert_eq!(
                std::fs::read(tx.root.octagram_model(&replaced_id).unwrap()).unwrap(),
                b"gram-replacement"
            );

            tx.update_runtime_config(|config| {
                config.octagram_model_enabled = false;
                Ok::<(), crate::ConfigError>(())
            })
            .unwrap();
            let disabled = tx.root.read_runtime_config().unwrap().unwrap();
            assert_eq!(disabled.octagram_model_id.as_deref(), Some(replaced_id.as_str()));
            assert_eq!(disabled.active_octagram_model_id(), None);

            // Removal skips an existing non-empty quarantine directory matching the next serial.
            let staging = staging_parent(tx.root).unwrap();
            let colliding_serial = NEXT_STAGE.load(std::sync::atomic::Ordering::Relaxed);
            let colliding_dir = staging.join(format!("remove-{}-{colliding_serial}", std::process::id()));
            std::fs::create_dir_all(&colliding_dir).unwrap();
            std::fs::write(colliding_dir.join("leftover"), b"stale").unwrap();
            tx.remove_octagram_model().unwrap();
            assert!(!tx.root.octagram_model(&replaced_id).unwrap().exists());
            assert!(colliding_dir.is_dir());
            let _ = std::fs::remove_dir_all(&colliding_dir);

            // A configured non-import id cannot be removed.
            tx.update_runtime_config(|config| {
                config.octagram_model_id = Some("builtin".to_owned());
                Ok::<(), crate::ConfigError>(())
            })
            .unwrap();
            assert_eq!(
                tx.remove_octagram_model().unwrap_err().kind,
                DataError::InvalidIdentifier
            );

            // Dead-PID leftover staging dir is swept while current PID staging dir survives.
            let dead = staging.join("stage-4294967290-99");
            let live = staging.join(format!("stage-{}-99", std::process::id()));
            std::fs::create_dir_all(&dead).unwrap();
            std::fs::create_dir_all(&live).unwrap();
            drop(tx);
            root.sweep_stale_staging();
            assert!(!dead.exists());
            assert!(live.exists());
            let _ = std::fs::remove_dir_all(&staging);

            // Dictionary build writes binary image and manifest atomically.
            let mut tx = root.transaction();
            tx.write_dictionary_build(b"bin", b"{}").unwrap();
            assert_eq!(std::fs::read(tx.root.dictionary_cache()).unwrap(), b"bin");
            assert_eq!(std::fs::read(tx.root.dictionary_manifest()).unwrap(), b"{}");
        }
    };
}
