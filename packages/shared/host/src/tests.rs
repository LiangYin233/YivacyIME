/// Temporary path unique to this process and call.
///
/// This file is included by every owning module's test suite, and only the
/// `host` and `data_transaction` arms call it.
#[allow(dead_code)]
pub(crate) fn temp_root(prefix: &str) -> std::path::PathBuf {
    std::env::temp_dir().join(format!(
        "{prefix}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

macro_rules! tests {
    (config_file) => {
        use super::*;
        use crate::EngineConfig;

        fn config_path(name: &str) -> std::path::PathBuf {
            std::env::temp_dir().join(format!("yivacy-config-{name}-{}-{}", std::process::id(),
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()))
                .join("engine.json")
        }

        #[test]
        fn defaults_are_created_only_for_missing_files() {
            let path = config_path("defaults");
            assert!(read::<EngineConfig>(&path).unwrap().is_none());
            let defaults = read_or_create::<EngineConfig>(&path).unwrap();
            assert_eq!(defaults, EngineConfig::default());
            let example = std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../assets/config/engine.default.json")).unwrap();
            assert_eq!(defaults, EngineConfig::from_json(&example).unwrap());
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
            let error = read_or_create::<EngineConfig>(&path).unwrap_err();
            assert!(error.is_read_error());
            assert_eq!(std::fs::read(&path).unwrap(), br#"{"decoder":{"beam_width":0}}"#);
            let error = EngineConfig::from_json(br#"{"server":{"host_reply_timeout_ms":0}}"#).unwrap_err();
            assert!(error.contains("server.host_reply_timeout_ms"));
            std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
        }

        #[test]
        fn parse_and_io_errors_keep_the_document_and_field() {
            let path = config_path("errors");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, br#"{"decoder":{"beam_width":"wide"}}"#).unwrap();
            let error = read::<EngineConfig>(&path).unwrap_err();
            assert_eq!(error.kind, DataError::Parse);
            assert!(error.is_read_error());
            assert!(error.to_string().contains(&path.display().to_string()));
            assert!(error.message.contains("decoder.beam_width"));
            std::fs::write(&path, b"{} trailing").unwrap();
            assert_eq!(read::<EngineConfig>(&path).unwrap_err().kind, DataError::Parse);
            std::fs::remove_file(&path).unwrap();
            std::fs::create_dir(&path).unwrap();
            let error = read_or_create::<EngineConfig>(&path).unwrap_err();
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

        #[test]
        fn date_time_conversion_computes_cross_day_and_negative_offsets() {
            let utc = super::SystemTime {
                wYear: 2026,
                wMonth: 11,
                wDay: 14,
                wDayOfWeek: 6,
                wHour: 1,
                wMinute: 56,
                wSecond: 22,
                wMilliseconds: 0,
            };
            let plus_eight = super::date_time_from_utc_and_local(
                1_794_621_382,
                &utc,
                &super::SystemTime {
                    wHour: 9,
                    ..utc
                },
            );
            assert_eq!(
                plus_eight,
                super::LocalDateTime {
                    year: 2026,
                    month: 11,
                    day: 14,
                    weekday: 6,
                    hour: 9,
                    minute: 56,
                    second: 22,
                    utc_offset_minutes: 480,
                    unix_seconds: 1_794_621_382,
                }
            );

            let cross_day_minus_five = super::date_time_from_utc_and_local(
                1_794_621_382,
                &utc,
                &super::SystemTime {
                    wDay: 13,
                    wDayOfWeek: 5,
                    wHour: 20,
                    ..utc
                },
            );
            assert_eq!(cross_day_minus_five.utc_offset_minutes, -300);
            assert_eq!(cross_day_minus_five.day, 13);
            assert_eq!(cross_day_minus_five.weekday, 5);
        }

        #[test]
        fn utc_fallback_matches_unix_epoch_and_known_saturday() {
            let epoch = super::utc_date_time_from_unix_seconds(0);
            assert_eq!(
                epoch,
                super::LocalDateTime {
                    year: 1970,
                    month: 1,
                    day: 1,
                    weekday: 4,
                    hour: 0,
                    minute: 0,
                    second: 0,
                    utc_offset_minutes: 0,
                    unix_seconds: 0,
                }
            );
            let sample = super::local_date_time();
            assert!((1..=12).contains(&sample.month));
            assert!((1..=31).contains(&sample.day));
            assert!(sample.weekday < 7);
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
            InputMode, KeyMapping, KeyMappingTrigger, KeyModifiers, KeyOutput, KeyPattern,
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
        }

        #[test]
        fn layout_and_config_are_idempotent() {
            let path = temp_root("yivacy-host-data-test");
            let root = DataRoot::from_path(&path).unwrap();
            root.ensure_layout().unwrap();
            assert_eq!(root.desired_config_path(), path.join("config.json"));
            assert_eq!(root.emoji_overrides_path(), path.join("extensions/emoji.json"));
            assert_eq!(root.dictionary_dir(), path.join("dictionary"));
            assert_eq!(root.dictionary_build_dir(), path.join("dictionary/build"));
            assert_eq!(root.dictionary_cache(), path.join("dictionary/build/dictionary.bin"));
            assert_eq!(root.dictionary_manifest(), path.join("dictionary/build/manifest.json"));
            for name in [
                "dictionary",
                "dictionary/build",
                "octagram",
                "extensions",
                "logs",
                "tmp",
            ] {
                assert!(path.join(name).is_dir(), "{name} should exist");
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
            let path = temp_root("yivacy-host-data-first-config-test");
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
            let path = temp_root("yivacy-host-data-no-default-model-test");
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
            let path = temp_root("yivacy-host-data-stage-model-test");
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
            let path = temp_root("yivacy-host-disabled-import-test");
            let root = DataRoot::from_path(path.join("profile")).unwrap();
            root.transaction()
                .update_runtime_config(|stored| {
                    stored.octagram_model_id = Some("import-1".to_owned());
                    Ok::<_, crate::ConfigError>(())
                })
                .unwrap();
            let before = std::fs::read(root.desired_config_path()).unwrap();
            assert!(!root.octagram_model("import-1").unwrap().is_dir());

            let staged = root
                .stage_resource(
                    crate::ResourceKind::Octagram,
                    b"model bytes".as_slice(),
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
                root.read_runtime_config()
                    .unwrap()
                    .unwrap()
                    .octagram_model_id
                    .as_deref(),
                Some("import-1")
            );
            let _ = std::fs::remove_dir_all(path);
        }

        #[test]
        fn dictionary_sources_stay_flat_and_builds_are_published_together() {
            let path = temp_root("yivacy-host-dictionary-transaction-test");
            let root = DataRoot::from_path(&path).unwrap();
            root.ensure_layout().unwrap();

            let source = root
                .transaction()
                .write_dictionary_source("user-words.dict.yaml", b"name: user\n")
                .unwrap();
            assert_eq!(source, path.join("dictionary/user-words.dict.yaml"));
            assert_eq!(std::fs::read(&source).unwrap(), b"name: user\n");

            assert!(root
                .transaction()
                .write_dictionary_source("../escape.dict.yaml", b"escape")
                .is_err());
            assert!(!path.join("escape.dict.yaml").exists());

            root.transaction()
                .write_dictionary_build(b"compiled image", b"{\"files\":[]}")
                .unwrap();
            assert_eq!(std::fs::read(root.dictionary_cache()).unwrap(), b"compiled image");
            assert_eq!(
                std::fs::read(root.dictionary_manifest()).unwrap(),
                b"{\"files\":[]}"
            );

            root.transaction()
                .remove_dictionary_source("user-words.dict.yaml")
                .unwrap();
            assert!(!source.exists());
            assert!(root
                .transaction()
                .remove_dictionary_source("user-words.dict.yaml")
                .is_err());
            let _ = std::fs::remove_dir_all(path);
        }

        #[test]
        fn install_writes_bundled_resources_and_resets_unusable_configuration() {
            let path = temp_root("yivacy-host-install-resources-test");
            let root = DataRoot::from_path(&path).unwrap();
            let resources = InstalledResources::new(
                crate::DictionaryBundle {
                    source_name: "yivacyime.dict.yaml".to_owned(),
                    source: b"name: yivacyime\n".to_vec(),
                },
                b"bundled emoji".to_vec(),
            );

            resources.install(&mut root.transaction()).unwrap();
            assert_eq!(
                std::fs::read(root.dictionary_source_path("yivacyime.dict.yaml").unwrap()).unwrap(),
                b"name: yivacyime\n"
            );
            assert!(!root.dictionary_cache().exists());
            assert_eq!(
                std::fs::read(root.emoji_overrides_path()).unwrap(),
                b"bundled emoji"
            );
            assert_eq!(root.read_runtime_config().unwrap(), Some(RuntimeConfig::default()));

            let mut custom = RuntimeConfig::default();
            custom.log_level = "info".to_owned();
            root.transaction()
                .update_runtime_config(|stored| {
                    *stored = custom.clone();
                    Ok::<_, crate::ConfigError>(())
                })
                .unwrap();
            std::fs::write(root.emoji_overrides_path(), b"user emoji").unwrap();
            resources.install(&mut root.transaction()).unwrap();
            assert_eq!(root.read_runtime_config().unwrap(), Some(custom.clone()));
            assert_eq!(std::fs::read(root.emoji_overrides_path()).unwrap(), b"user emoji");

            std::fs::write(root.desired_config_path(), br#"{"log_level":"verbose"}"#).unwrap();
            resources.install(&mut root.transaction()).unwrap();
            assert_eq!(root.read_runtime_config().unwrap(), Some(RuntimeConfig::default()));

            std::fs::write(root.desired_config_path(), br#"{"log_level":"verbose"}"#).unwrap();
            resources.restore(&mut root.transaction()).unwrap();
            assert_eq!(root.read_runtime_config().unwrap(), Some(RuntimeConfig::default()));
            // The caller compiles the cache from the installed source.
            assert!(!root.dictionary_cache().exists());
            std::fs::write(root.desired_config_path(), serde_json::to_vec(&custom).unwrap()).unwrap();
            resources.restore(&mut root.transaction()).unwrap();
            assert_eq!(root.read_runtime_config().unwrap(), Some(RuntimeConfig::default()));
            let _ = std::fs::remove_dir_all(path);
        }

        #[test]
        fn runtime_config_rejects_unknown_fields() {
            let path = temp_root("yivacy-host-data-unknown-config");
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
            let mut legacy = serde_json::to_value(RuntimeConfig::default()).unwrap();
            legacy["dictionary_ids"] = serde_json::json!([]);
            std::fs::write(
                root.desired_config_path(),
                serde_json::to_vec_pretty(&legacy).unwrap(),
            )
            .unwrap();
            assert_eq!(root.read_runtime_config().unwrap_err().kind, DataError::Parse);
            let _ = std::fs::remove_dir_all(path);
        }

        #[test]
        fn runtime_config_defaults_and_validates_storage_fields() {
            let defaults = RuntimeConfig::default();
            assert_eq!(defaults.extensions, ExtensionConfig::default());
            assert_eq!(crate::EngineConfig::default().ranking.user_context_weight_percent, 20);
            assert_eq!(crate::EngineConfig::default().ranking.boundary_penalty_units, 32);
            assert_eq!(defaults.validate(), Ok(()));
            let encoded = serde_json::to_value(&defaults).unwrap();
            assert!(encoded.get("protocol_version").is_none());
            assert!(encoded.get("dictionary_ids").is_none());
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
            assert!(root.octagram_model("custom-1").is_ok());
            assert!(root.octagram_model("../outside").is_err());
            assert!(root.octagram_model("UPPER").is_err());
        }

        #[test]
        fn dictionary_source_names_must_be_a_single_flat_file() {
            let root = DataRoot::from_path(std::env::temp_dir()).unwrap();
            assert_eq!(
                root.dictionary_source_path("user-words.dict.yaml").unwrap(),
                root.dictionary_dir().join("user-words.dict.yaml")
            );
            for invalid in [
                "",
                ".dict.yaml",
                "user-words.yaml",
                "user-words.dict.yaml.bak",
                "build/dictionary.bin",
                "build\\extra.dict.yaml",
                ".",
                "..",
                "../outside.dict.yaml",
                "/outside.dict.yaml",
            ] {
                assert_eq!(
                    root.dictionary_source_path(invalid),
                    Err(DataError::InvalidPath),
                    "{invalid:?} must be rejected"
                );
            }
            #[cfg(windows)]
            assert_eq!(
                root.dictionary_source_path("C:escape.dict.yaml"),
                Err(DataError::InvalidPath)
            );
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
        use super::{sha256_bytes, sha256_file, write_atomic, write_temporary_file};
        use std::io::Write;
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicU64, Ordering};

        #[test]
        fn sha256_bytes_matches_sha256_file() {
            let path = temporary_path();
            let payload = b"yivacy-sha256-digest-check";
            std::fs::write(&path, payload).expect("fixture payload should be written");
            assert_eq!(sha256_bytes(payload), sha256_file(&path).unwrap());
            let _ = std::fs::remove_file(path);
        }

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

            assert!(write_temporary_file(&temporary, |file| file.write_all(b"new")).is_err());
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
            let path = temp_root("yivacy-host-staging-sweep");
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
