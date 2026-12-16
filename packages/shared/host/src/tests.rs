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
        use garde::Validate;
        use serde::{Deserialize, Serialize};

        #[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize, Validate)]
        #[serde(deny_unknown_fields)]
        struct SampleDoc {
            #[garde(range(min = 1))]
            count: u32,
        }

        impl SampleDoc {
            fn ten() -> Self { Self { count: 10 } }
        }

        #[test]
        fn read_write_and_error_classification_preserve_valid_files_and_detect_bad_inputs() {
            let dir = TempDir::new("cfgfile");
            let path = dir.path().join("sample.json");

            assert!(read::<SampleDoc>(&path).unwrap().is_none());

            // Invalid default fails validation without writing a file.
            let invalid_create = read_or_create::<SampleDoc>(&path).unwrap_err();
            assert_eq!(invalid_create.kind, DataError::InvalidConfig);
            assert!(!invalid_create.is_read_error());
            assert!(!path.exists());

            // Valid write followed by invalid write preserves the valid document on disk.
            write(&path, &SampleDoc::ten()).unwrap();
            let err = write(&path, &SampleDoc { count: 0 }).unwrap_err();
            assert_eq!(err.kind, DataError::InvalidConfig);
            assert!(!err.is_read_error());
            assert_eq!(read::<SampleDoc>(&path).unwrap(), Some(SampleDoc::ten()));

            // Malformed JSON and trailing bytes classify as read Parse errors.
            std::fs::write(&path, b"{\"count\":10} trailing").unwrap();
            let trailing = read::<SampleDoc>(&path).unwrap_err();
            assert_eq!(trailing.kind, DataError::Parse);
            assert!(trailing.is_read_error());

            std::fs::write(&path, b"{\"count\":0}").unwrap();
            let invalid_read = read::<SampleDoc>(&path).unwrap_err();
            assert_eq!(invalid_read.kind, DataError::InvalidConfig);
            assert!(invalid_read.is_read_error());
        }
    };
    (config) => {
        use super::*;
        use garde::Validate;

        #[test]
        fn runtime_and_engine_configs_validate_defaults_and_reject_invalid_values() {
            let runtime = RuntimeConfig::default();
            Validate::validate(&runtime).unwrap();
            assert_eq!(runtime.log_level, "warn");
            assert!(runtime.octagram_model_enabled);
            assert_eq!(runtime.active_octagram_model_id(), None);
            let mut model = RuntimeConfig {
                octagram_model_id: Some("import-1".into()),
                ..runtime.clone()
            };
            assert_eq!(model.active_octagram_model_id(), Some("import-1"));
            model.octagram_model_enabled = false;
            assert_eq!(model.active_octagram_model_id(), None);
            let decoded: RuntimeConfig = serde_json::from_slice(&serde_json::to_vec(&model).unwrap()).unwrap();
            assert_eq!(decoded, model);
            assert_eq!(decoded.octagram_model_id.as_deref(), Some("import-1"));
            assert_eq!(
                runtime.toggle_input_shortcuts,
                vec![ToggleShortcutKey::LeftShift, ToggleShortcutKey::RightShift]
            );
            assert_eq!(
                runtime.paging_shortcuts,
                vec![PagingShortcut::PageUpDown, PagingShortcut::MinusEquals]
            );

            let dup_toggle = RuntimeConfig {
                toggle_input_shortcuts: vec![
                    ToggleShortcutKey::LeftShift,
                    ToggleShortcutKey::LeftShift,
                ],
                ..runtime.clone()
            };
            assert!(Validate::validate(&dup_toggle).is_err());

            let dup_paging = RuntimeConfig {
                paging_shortcuts: vec![PagingShortcut::PageUpDown, PagingShortcut::PageUpDown],
                ..runtime.clone()
            };
            assert!(Validate::validate(&dup_paging).is_err());

            let bad_model = RuntimeConfig {
                octagram_model_id: Some("INVALID".into()),
                ..runtime.clone()
            };
            assert!(Validate::validate(&bad_model).is_err());

            let bad_level = RuntimeConfig {
                log_level: "trace".into(),
                ..runtime
            };
            assert!(Validate::validate(&bad_level).is_err());

            let engine_cfg = EngineConfig::default();
            let json = serde_json::to_vec(&engine_cfg).unwrap();
            let parsed: EngineConfig = crate::config_file::parse_validated_json(&json).unwrap();
            let (params, server) = parsed.into_parts();
            assert_eq!(server, ServerParameters::DEFAULT);
            assert_eq!(params.pinyin, engine_cfg.pinyin);

            assert!(crate::config_file::parse_validated_json::<EngineConfig>(br#"{"unknown":1}"#).is_err());
            assert!(
                crate::config_file::parse_validated_json::<EngineConfig>(
                    br#"{"server":{"frame_timeout_ms":0}}"#
                )
                .is_err()
            );
            assert!(
                crate::config_file::parse_validated_json::<EngineConfig>(
                    br#"{"pinyin":{"max_correction_edits":3}}"#
                )
                .is_err()
            );
            assert!(
                crate::config_file::parse_validated_json::<EngineConfig>(
                    br#"{"pinyin":{"abbreviations":[{"kind":"initial_prefixes","prefixes":["xyz"]}]}}"#
                )
                .is_err()
            );
        }

        #[test]
        fn build_key_mappings_projects_toggle_and_paging_shortcuts() {
            use yivacy_rules::key_codes::{
                VK_LSHIFT, VK_OEM_MINUS, VK_OEM_PLUS, VK_RSHIFT, VK_SHIFT,
            };
            use yivacy_rules::{CandidateNav, KeyOutput};

            let all_defaults = crate::key_mappings::build_key_mappings(
                &[ToggleShortcutKey::LeftShift, ToggleShortcutKey::RightShift],
                &[PagingShortcut::PageUpDown, PagingShortcut::MinusEquals],
            );
            assert!(all_defaults.iter().any(|m| {
                m.key.virtual_key == VK_SHIFT && m.output == KeyOutput::ToggleInputMode
            }));
            assert!(all_defaults.iter().any(|m| {
                m.key.virtual_key == VK_LSHIFT && m.output == KeyOutput::ToggleInputMode
            }));
            assert!(all_defaults.iter().any(|m| {
                m.key.virtual_key == VK_RSHIFT && m.output == KeyOutput::ToggleInputMode
            }));
            assert!(all_defaults.iter().any(|m| {
                m.key.virtual_key == VK_OEM_MINUS
                    && m.key.modifiers.0 == 0
                    && matches!(
                        m.output,
                        KeyOutput::Navigate {
                            nav: CandidateNav::Page { delta: -1 }
                        }
                    )
            }));

            let left_only_no_minus = crate::key_mappings::build_key_mappings(
                &[ToggleShortcutKey::LeftShift],
                &[PagingShortcut::PageUpDown],
            );
            assert!(!left_only_no_minus
                .iter()
                .any(|m| m.output == KeyOutput::ToggleInputMode && m.key.virtual_key != VK_LSHIFT));
            assert_eq!(
                left_only_no_minus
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
    (debug_log) => {
        yivacy_tests!(support);
        use super::*;

        #[test]
        fn enabled_tracks_debug_log_level_across_paths_and_append_writes_lines() {
            let dir = TempDir::new("dbg");
            let on_cfg = dir.path().join("debug.json");
            let off_cfg = dir.path().join("warn.json");
            let bad_cfg = dir.path().join("bad.json");
            std::fs::write(&on_cfg, br#"{"log_level":"debug"}"#).unwrap();
            std::fs::write(&off_cfg, br#"{"log_level":"warn"}"#).unwrap();
            std::fs::write(&bad_cfg, b"{broken").unwrap();

            assert!(enabled(&on_cfg));
            assert!(!enabled(&off_cfg));
            assert!(!enabled(&bad_cfg));
            assert!(!enabled(&dir.path().join("missing.json")));

            let log_path = dir.path().join("logs").join("host.log");
            append_line(&log_path, "line-one");
            append_line(&log_path, "line-two");
            let content = std::fs::read_to_string(&log_path).unwrap();
            assert_eq!(content.lines().collect::<Vec<_>>(), vec!["line-one", "line-two"]);
        }
    };
    (log_timestamp) => {
        use super::*;

        #[test]
        fn timestamps_use_a_fixed_layout_and_local_date_time_is_consistent() {
            let stamp = timestamp();
            assert_eq!(stamp.len(), 23);
            assert_eq!(&stamp[4..5], "-");
            assert_eq!(&stamp[10..11], " ");
            assert_eq!(&stamp[19..20], ".");
            assert!(timestamped("hello").ends_with(" hello"));

            let now = local_date_time();
            assert!((1..=12).contains(&now.month));
            assert!((1..=31).contains(&now.day));
            assert!(now.weekday < 7);
            assert!(now.hour < 24 && now.minute < 60 && now.second < 61);
            assert!(now.unix_seconds > 1_700_000_000);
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
            assert!(tx.publish_dictionary(&stage, DictionaryEdit::Import(&[first.clone(), missing])).is_err());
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
                tx.root.read_runtime_config().unwrap().unwrap().octagram_model_id.as_deref(),
                Some(published_id.as_str())
            );
            assert_eq!(std::fs::read(tx.root.octagram_model(&published_id).unwrap()).unwrap(), b"gram-bytes");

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
    (tsf_registration) => {
        use super::*;

        #[test]
        fn guid_registry_formatting_uses_uppercase_braced_layout() {
            let formatted = guid_registry_text(&CLSID_YIVACY_IME);
            assert_eq!(formatted, "{81071AD1-BCF4-4EE4-A598-93CC8954DC01}");
        }

        #[test]
        fn parse_reg_sz_rejects_empty_malformed_and_unterminated_values() {
            assert_eq!(parse_reg_sz(&[b'C' as u16, 0]).unwrap(), &[b'C' as u16]);
            assert_eq!(parse_reg_sz(&[]).unwrap_err().code(), E_INVALIDARG);
            assert_eq!(parse_reg_sz(&[0]).unwrap_err().code(), E_POINTER);
            assert_eq!(
                parse_reg_sz(&[b'C' as u16, 0, b'R' as u16]).unwrap_err().code(),
                E_INVALIDARG
            );
            assert_eq!(parse_reg_sz(&[b'C' as u16]).unwrap_err().code(), E_INVALIDARG);
        }
    };
}
