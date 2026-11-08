macro_rules! tests {
    (config_file) => {
        use super::*;
        use crate::EngineParameters;

        fn config_path(name: &str) -> std::path::PathBuf {
            std::env::temp_dir().join(format!("yivacy-config-{name}-{}-{}", std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()))
                .join("engine.json")
        }

        #[test]
        fn defaults_are_created_only_for_missing_files() {
            let path = config_path("defaults");
            assert!(read::<EngineParameters>(&path).unwrap().is_none());
            let defaults = read_or_create::<EngineParameters>(&path).unwrap();
            assert_eq!(defaults, EngineParameters::default());
            let original = std::fs::read(&path).unwrap();
            let mut invalid = defaults;
            invalid.decoder.beam_width = 0;
            let error = write(&path, &invalid).unwrap_err();
            assert_eq!(error.kind, DataError::InvalidConfig);
            assert!(!error.is_read_error());
            assert_eq!(error.path, path);
            assert!(error.message.contains("decoder.beam_width"));
            assert_eq!(std::fs::read(&path).unwrap(), original);
            std::fs::write(&path, br#"{"decoder":{"beam_width":0}}"#).unwrap();
            let error = read_or_create::<EngineParameters>(&path).unwrap_err();
            assert!(error.is_read_error());
            assert_eq!(std::fs::read(&path).unwrap(), br#"{"decoder":{"beam_width":0}}"#);
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }

        #[test]
        fn parse_and_io_errors_keep_the_document_and_field() {
            let path = config_path("errors");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, br#"{"decoder":{"beam_width":"wide"}}"#).unwrap();
            let error = read::<EngineParameters>(&path).unwrap_err();
            assert_eq!(error.kind, DataError::Parse);
            assert!(error.is_read_error());
            assert!(error.to_string().contains(&path.display().to_string()));
            assert!(error.message.contains("decoder.beam_width"));
            std::fs::write(&path, b"{} trailing").unwrap();
            assert_eq!(read::<EngineParameters>(&path).unwrap_err().kind, DataError::Parse);
            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir(&path).unwrap();
            let error = read_or_create::<EngineParameters>(&path).unwrap_err();
            assert_eq!(error.kind, DataError::Io);
            assert!(error.is_read_error());
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }
    };
    (log_timestamp) => {
        #[test]
        fn log_timestamp_has_millisecond_precision() {
            assert_eq!(
                super::format_fields(2024, 1, 2, 3, 4, 5, 6),
                "2024-01-02 03:04:05.006"
            );
        }
    };
    (host) => {

        #[test]
        fn database_identity_normalizes_aliases_and_case() {
            let root = std::env::temp_dir().join(format!("yivacy-identity-{}", std::process::id()));
            std::fs::create_dir_all(&root).unwrap();
            let database = root.join("user.db");
            assert_eq!(
                crate::database_identity(&database).unwrap(),
                crate::database_identity(&root.join("./user.db")).unwrap()
            );
            let _ = std::fs::remove_dir_all(root);
        }
        #[test]
        fn engine_file_defaults_partial_values_and_invalid_content() {
            let path = std::env::temp_dir().join(format!("yivacy-engine-document-{}", std::process::id()));
            let root = crate::DataRoot::from_path(&path).unwrap();
            let _ = std::fs::remove_dir_all(&path);
            assert_eq!(root.read_engine_parameters().unwrap(), None);
            let defaults = root.transaction().read_or_create_engine_parameters().unwrap();
            assert_eq!(defaults, root.read_engine_parameters().unwrap().unwrap());
            std::fs::write(root.engine_parameters_path(), br#"{"decoder":{"beam_width":19}}"#).unwrap();
            let custom = root.read_engine_parameters().unwrap().unwrap();
            assert_eq!(custom.decoder.beam_width, 19);
            assert_eq!(custom.learning, defaults.learning);
            let invalid = br#"{"decoder":{"beam_width":0}}"#;
            std::fs::write(root.engine_parameters_path(), invalid).unwrap();
            assert!(root.transaction().read_or_create_engine_parameters().unwrap_err().to_string().contains("decoder.beam_width"));
            assert_eq!(std::fs::read(root.engine_parameters_path()).unwrap(), invalid);
            let _ = std::fs::remove_dir_all(path);
        }

        use super::*;
        use crate::key_mappings::default_key_mapping;
        use yivacy_ipc::engine::key_codes::*;
        use yivacy_ipc::engine::{
            validate_key_mappings, InputMode, KeyMapping, KeyMappingTrigger, KeyModifiers, KeyOutput,
            KeyPattern,
        };
        #[test]
        fn composition_conditions_round_trip_and_reject_overlapping_mappings() {
            let mapping = |when_composing| {
                let mut mapping = default_key_mapping(
                    VK_F1,
                    0,
                    Some(InputMode::Chinese),
                    KeyMappingTrigger::Down,
                    KeyOutput::PassThrough,
                );
                mapping.key.when_composing = when_composing;
                mapping
            };
            let config = RuntimeConfig {
                key_mappings: vec![mapping(Some(true)), mapping(Some(false))],
                ..RuntimeConfig::default()
            };
            assert_eq!(config.validate(), Ok(()));
            let encoded = serde_json::to_value(&config).unwrap();
            assert_eq!(
                serde_json::from_value::<RuntimeConfig>(encoded.clone()).unwrap(),
                config
            );
            let mut unspecified = encoded;
            unspecified["key_mappings"][0]["key"]
                .as_object_mut()
                .unwrap()
                .remove("when_composing");
            let unspecified: RuntimeConfig = serde_json::from_value(unspecified).unwrap();
            assert_eq!(unspecified.key_mappings[0].key.when_composing, None);
            assert_eq!(unspecified.validate(), Err(DataError::InvalidConfig));
            for condition in [Some(true), Some(false)] {
                assert!(!validate_key_mappings(&[
                    mapping(condition),
                    mapping(condition)
                ]));
                assert!(!validate_key_mappings(&[mapping(None), mapping(condition)]));
            }
        }

        #[test]
        fn layout_and_config_are_idempotent() {
            let path = std::env::temp_dir().join(format!(
                "yivacy-host-data-test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let root = DataRoot::from_path(&path).unwrap();
            root.ensure_layout().unwrap();
            assert_eq!(root.desired_config_path(), path.join("config.json"));
            assert_eq!(root.emoji_overrides_path(), path.join("extensions/emoji.json"));
            for name in ["dictionaries", "octagram", "extensions", "logs", "tmp"] {
                assert!(path.join(name).is_dir());
            }
            assert_eq!(root.user_db(), path.join("user.db"));

            root.transaction().update_runtime_config(|config| {
                *config = RuntimeConfig::default();
                Ok::<_, crate::ConfigError>(())
            }).unwrap();
            assert!(path.join("config.json").is_file());
            assert_eq!(
                root.read_runtime_config().unwrap(),
                Some(RuntimeConfig::default())
            );
            let _ = std::fs::remove_dir_all(path);
        }

        #[test]
        fn first_runtime_config_creation_writes_struct_defaults_once() {
            let path = std::env::temp_dir().join(format!(
                "yivacy-host-data-first-config-test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&path).unwrap();
            let root = DataRoot::from_path(&path).unwrap();

            assert!(root.read_runtime_config().unwrap().is_none());
            let expected = RuntimeConfig::default();
            let created = root.transaction()
                .read_or_create_runtime_config()
                .expect("the first runtime config should use the struct defaults");
            assert_eq!(created, expected);
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(
                    &std::fs::read(root.desired_config_path()).unwrap()
                )
                .unwrap()["key_mappings"],
                serde_json::to_value(&expected.key_mappings).unwrap()
            );

            let mut explicitly_empty = created;
            explicitly_empty.key_mappings.clear();
            root.transaction().update_runtime_config(|config| {
                *config = explicitly_empty;
                Ok::<_, crate::ConfigError>(())
            }).unwrap();
            assert!(root.transaction()
                .read_or_create_runtime_config()
                .unwrap()
                .key_mappings
                .is_empty());

            let _ = std::fs::remove_dir_all(path);
        }

        #[test]
        fn fresh_runtime_config_does_not_select_or_stage_an_octagram_model() {
            let path = std::env::temp_dir().join(format!(
                "yivacy-host-data-no-default-model-test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let root = DataRoot::from_path(&path).unwrap();
            let fresh = root.transaction().read_or_create_runtime_config().unwrap();
            assert_eq!(fresh.octagram_model_id, None);
            assert!(!root.octagram_models_dir().exists());

            let mut selected = fresh;
            selected.octagram_model_id = Some("import-local-model".to_owned());
            root.transaction().update_runtime_config(|config| {
                *config = selected.clone();
                Ok::<_, crate::ConfigError>(())
            }).unwrap();
            assert_eq!(root.transaction().read_or_create_runtime_config().unwrap(), selected);
            let _ = std::fs::remove_dir_all(path);
        }

        #[test]
        fn model_staging_publishes_a_complete_import_directory() {
            let path = std::env::temp_dir().join(format!(
                "yivacy-host-data-stage-model-test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let source = path.join("source.gram");
            std::fs::create_dir_all(&path).unwrap();
            std::fs::write(&source, b"model bytes").unwrap();
            #[cfg(windows)]
            let original_permissions = {
                let original = std::fs::metadata(&source).unwrap().permissions();
                let mut permissions = original.clone();
                permissions.set_readonly(true);
                std::fs::set_permissions(&source, permissions).unwrap();
                original
            };
            let root = DataRoot::from_path(path.join("profile")).unwrap();
            #[derive(serde::Serialize)]
            struct Metadata<'a> { name: &'a str }
            let staged = root.stage_resource(
                crate::ResourceKind::Octagram,
                std::fs::File::open(&source).unwrap(),
                &Metadata { name: "Imported model" },
            ).unwrap();
            let directory = path.canonicalize().unwrap();
            let payload = staged.payload_path().canonicalize().unwrap();
            assert!(payload.starts_with(&directory));
            assert!(!payload.starts_with(directory.join("profile")));
            assert_eq!(std::fs::read(staged.payload_path()).unwrap(), b"model bytes");
            let published = root.transaction()
                .publish_resource(staged, false).unwrap();
            assert_eq!(published.id, "import-1");
            assert_eq!(published.config, None);
            assert_eq!(
                std::fs::read(root.octagram_model(&published.id).unwrap()).unwrap(),
                b"model bytes"
            );
            let metadata: serde_json::Value = serde_json::from_slice(
                &std::fs::read(root.octagram_model_metadata(&published.id).unwrap()).unwrap(),
            )
            .unwrap();
            assert_eq!(metadata, serde_json::json!({"name": "Imported model"}));
            #[cfg(windows)]
            std::fs::set_permissions(&source, original_permissions).unwrap();
            let _ = std::fs::remove_dir_all(path);
        }

        #[test]
        fn disabled_import_reserves_ids_referenced_by_config_without_writing_it() {
            let path = std::env::temp_dir().join(format!(
                "yivacy-host-disabled-import-test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let root = DataRoot::from_path(path.join("profile")).unwrap();
            root.transaction()
                .update_runtime_config(|stored| {
                    stored.dictionary_ids.push("import-1".to_owned());
                    Ok::<_, crate::ConfigError>(())
                })
                .unwrap();
            let before = std::fs::read(root.desired_config_path()).unwrap();
            assert!(!root.dictionary_pack("import-1").unwrap().exists());

            let staged = root
                .stage_resource(
                    crate::ResourceKind::Dictionary,
                    b"pack bytes".as_slice(),
                    &serde_json::json!({"name": "disabled"}),
                )
                .unwrap();
            let published = root
                .transaction()
                .publish_resource(staged, false)
                .unwrap();

            assert_eq!(published.id, "import-2");
            assert_eq!(published.config, None);
            assert_eq!(std::fs::read(root.desired_config_path()).unwrap(), before);
            assert_eq!(
                root.read_runtime_config().unwrap().unwrap().dictionary_ids,
                ["import-1"]
            );
            let _ = std::fs::remove_dir_all(path);
        }

        #[test]
        fn runtime_config_rejects_older_protocol_version() {
            let unsupported_config = RuntimeConfig {
                protocol_version: RUNTIME_CONFIG_VERSION - 1,
                ..RuntimeConfig::default()
            };
            assert_eq!(unsupported_config.validate(), Err(DataError::InvalidConfig));
        }

        #[test]
        fn runtime_config_rejects_unknown_fields() {
            let path = std::env::temp_dir().join(format!(
                "yivacy-host-data-unknown-config-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&path).unwrap();
            let root = DataRoot::from_path(&path).unwrap();
            let mut unknown = serde_json::to_value(RuntimeConfig::default()).unwrap();
            unknown["unexpected"] = serde_json::Value::from(true);
            std::fs::write(
                root.desired_config_path(),
                serde_json::to_vec_pretty(&unknown).unwrap(),
            )
            .unwrap();

            assert_eq!(root.read_runtime_config().unwrap_err().kind, DataError::Parse);
            let _ = std::fs::remove_dir_all(path);
        }

        #[test]
        fn runtime_config_defaults_and_validates_storage_fields() {
            let defaults = RuntimeConfig::default();
            assert!(defaults.dictionary_ids.is_empty());
            assert_eq!(defaults.protocol_version, 1);
            assert_eq!(defaults.extensions, ExtensionConfig::default());
            assert_eq!(crate::EngineParameters::default().ranking.user_context_weight_percent, 20);
            assert_eq!(crate::EngineParameters::default().ranking.boundary_penalty_units, 32);
            assert_eq!(defaults.validate(), Ok(()));
            let mut dictionary_limit = RuntimeConfig::default();
            dictionary_limit.dictionary_ids = (0..MAX_DICTIONARY_IDS)
                .map(|index| format!("dictionary-{index}"))
                .collect();
            assert_eq!(dictionary_limit.validate(), Ok(()));
            dictionary_limit.dictionary_ids.push("dictionary-overflow".to_owned());
            assert_eq!(dictionary_limit.validate(), Err(DataError::InvalidConfig));
            for ordinal in 1..=9 {
                assert!(defaults.key_mappings.iter().any(|mapping| {
                    mapping.key.virtual_key == VK_0 + u16::from(ordinal)
                        && mapping.key.when_composing == Some(true)
                        && mapping.output == KeyOutput::SelectCandidateAt { ordinal }
                }));
            }

            let debug_logging = RuntimeConfig {
                log_level: "debug".to_owned(),
                ..defaults.clone()
            };
            assert_eq!(debug_logging.validate(), Ok(()));
        }

        #[test]
        fn older_runtime_config_without_extensions_uses_extension_defaults() {
            let mut value = serde_json::to_value(RuntimeConfig::default()).unwrap();
            value.as_object_mut().unwrap().remove("extensions");

            let loaded: RuntimeConfig = serde_json::from_value(value).unwrap();

            assert_eq!(loaded.extensions, ExtensionConfig::default());
            assert!(loaded.extensions.emoji_enabled);
            assert_eq!(loaded.extensions.opencc_profile, OpenCcProfile::Unchanged);
        }

        #[test]
        fn identifiers_cannot_escape_layout() {
            let root = DataRoot::from_path(std::env::temp_dir()).unwrap();
            assert!(root.dictionary_pack("../outside").is_err());
            assert!(root.dictionary_pack("UPPER").is_err());
            assert!(root.dictionary_pack("custom-1").is_ok());
            assert!(root.octagram_model("custom-1").is_ok());
            assert!(root.octagram_model("../outside").is_err());
            assert!(root.octagram_model("UPPER").is_err());
        }

        #[test]
        fn runtime_config_rejects_invalid_octagram_model_id() {
            let invalid_config = RuntimeConfig {
                octagram_model_id: Some("../outside".to_owned()),
                ..RuntimeConfig::default()
            };
            assert_eq!(invalid_config.validate(), Err(DataError::InvalidConfig));
        }

        #[test]
        fn runtime_config_rejects_zero_cursor_move_delta() {
            let mut invalid_config = RuntimeConfig::default();
            invalid_config.key_mappings.push(KeyMapping {
                key: KeyPattern {
                    when_composing: None,
                    virtual_key: VK_F12,
                    scan_code: None,
                    extended: None,
                    unicode: None,
                    modifiers: KeyModifiers::default(),
                    input_mode: Some(InputMode::Chinese),
                },
                trigger: KeyMappingTrigger::Down,
                output: KeyOutput::MoveCursor { delta: 0 },
            });
            assert_eq!(invalid_config.validate(), Err(DataError::InvalidConfig));
        }
    };
    (files) => {
        use super::{write_atomic, write_to_temporary};
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicU64, Ordering};

        #[test]
        fn temporary_file_collision_preserves_the_existing_file() {
            let path = std::env::temp_dir().join(format!(
                "yivacy-host-data-collision-test-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            std::fs::create_dir_all(&path).unwrap();
            let target = path.join("config.json");
            let temporary = path.join(".config.json.collision.tmp");
            std::fs::write(&temporary, b"keep").unwrap();

            assert!(write_to_temporary(&target, &temporary, b"new").is_err());
            assert_eq!(std::fs::read(&temporary).unwrap(), b"keep");
            assert!(!target.exists());
            let _ = std::fs::remove_dir_all(path);
        }

        fn temporary_path() -> PathBuf {
            static NEXT: AtomicU64 = AtomicU64::new(1);
            std::env::temp_dir().join(format!(
                "yivacy-host-file-{}-{}.bin",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ))
        }

        #[test]
        fn atomic_write_creates_and_replaces_the_target() {
            let path = temporary_path();
            write_atomic(&path, b"first").expect("first write should succeed");
            write_atomic(&path, b"second").expect("replacement should succeed");
            assert_eq!(
                std::fs::read(&path).expect("target should exist"),
                b"second"
            );
            let _ = std::fs::remove_file(path);
        }

        #[cfg(windows)]
        #[test]
        fn failed_atomic_replacement_preserves_an_existing_backup() {
            use std::os::windows::fs::OpenOptionsExt;
            let path = temporary_path();
            std::fs::write(&path, b"complete previous backup").unwrap();
            let locked = std::fs::OpenOptions::new().read(true).share_mode(0).open(&path).unwrap();
            assert!(write_atomic(&path, b"new backup").is_err());
            drop(locked);
            assert_eq!(std::fs::read(&path).unwrap(), b"complete previous backup");
            std::fs::remove_file(path).unwrap();
        }
    };
    (debug_log) => {
        use super::{enabled, CACHE_WINDOW};
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::time::Duration;

        static NEXT_PATH: AtomicU64 = AtomicU64::new(1);

        fn config_path() -> PathBuf {
            std::env::temp_dir().join(format!(
                "yivacy-debug-level-{}-{}.json",
                std::process::id(),
                NEXT_PATH.fetch_add(1, Ordering::Relaxed)
            ))
        }

        #[test]
        fn debug_output_follows_the_saved_runtime_log_level() {
            let config = config_path();
            std::fs::write(&config, br#"{"log_level":"debug"}"#).unwrap();

            assert!(enabled(&config));
            std::fs::write(&config, br#"{"log_level":"info"}"#).unwrap();
            std::thread::sleep(CACHE_WINDOW + Duration::from_millis(10));
            assert!(!enabled(&config));

            let _ = std::fs::remove_file(config);
        }
    };
    (data_transaction) => {
        use super::*;

        #[cfg(windows)]
        #[test]
        fn liveness_reads_the_process_table() {
            assert!(process_is_running(std::process::id()));
            assert!(!process_is_running(u32::MAX));
        }

        #[test]
        fn staging_names_round_trip_through_the_owner_parser() {
            let staging = std::env::temp_dir();
            let first = next_staging_directory(&staging, "stage");
            let second = next_staging_directory(&staging, "stage");
            assert_ne!(first, second);
            for path in [&first, &second] {
                let name = path.file_name().unwrap().to_str().unwrap();
                assert_eq!(staging_owner(name), Some(std::process::id()));
            }
            assert_eq!(staging_owner("notes"), None);
            assert_eq!(staging_owner("stage-12"), None);
        }

        #[cfg(windows)]
        #[test]
        fn staging_sweep_removes_dead_owners_and_keeps_live_ones() {
            let path = std::env::temp_dir().join(format!(
                "yivacy-host-staging-sweep-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            let root = DataRoot::from_path(&path).unwrap();
            let staging = staging_parent(&root).unwrap();
            std::fs::create_dir_all(&staging).unwrap();
            let dead = staging.join(format!("stage-{}-1", u32::MAX));
            let quarantine = staging.join(format!("remove-{}-2", u32::MAX));
            let live = staging.join(format!("stage-{}-3", std::process::id()));
            let unrelated = staging.join("notes");
            for directory in [&dead, &quarantine, &live, &unrelated] {
                std::fs::create_dir_all(directory).unwrap();
            }
            root.sweep_stale_staging();
            assert!(!dead.exists());
            assert!(!quarantine.exists());
            assert!(live.exists(), "a running process keeps its stage");
            assert!(unrelated.exists());
            let _ = std::fs::remove_dir_all(&staging);
            let _ = std::fs::remove_dir_all(&path);
        }
    };

}
