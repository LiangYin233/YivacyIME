use super::*;

#[test]
fn layout_and_config_are_idempotent() {
    let path = std::env::temp_dir().join(format!(
        "yivacy-data-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let root = DataRoot::from_path(&path).unwrap();
    root.ensure_layout().unwrap();
    assert_eq!(root.desired_config_path(), path.join("config.json"));
    for name in ["profiles", "dictionaries", "octagram", "logs", "tmp"] {
        assert!(path.join(name).is_dir());
    }
    assert!(!path.join("runtime").exists());
    assert!(!path.join("config").exists());

    root.write_runtime_config(&RuntimeConfig::default())
        .unwrap();
    assert!(path.join("config.json").is_file());
    assert_eq!(
        root.read_runtime_config().unwrap(),
        Some(RuntimeConfig::default())
    );
    assert!(!path.join("runtime").exists());
    assert!(!path.join("config").exists());
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn runtime_config_defaults_missing_octagram_model_to_disabled() {
    let mut value = serde_json::to_value(RuntimeConfig::default()).unwrap();
    value.as_object_mut().unwrap().remove("octagram_model_id");
    let config: RuntimeConfig = serde_json::from_value(value).unwrap();
    assert_eq!(config.octagram_model_id, None);
}

#[test]
fn v1_runtime_config_is_validated_before_migration_is_written() {
    let path = std::env::temp_dir().join(format!(
        "yivacy-data-v1-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).unwrap();
    let root = DataRoot::from_path(&path).unwrap();

    let mut valid = serde_json::to_value(RuntimeConfig::default()).unwrap();
    valid["protocol_version"] = serde_json::json!(V1_RUNTIME_CONFIG_VERSION);
    valid.as_object_mut().unwrap().remove("key_mappings");
    std::fs::write(
        root.desired_config_path(),
        serde_json::to_vec(&valid).unwrap(),
    )
    .unwrap();
    let migrated = root.read_runtime_config().unwrap().unwrap();
    assert_eq!(migrated.protocol_version, RUNTIME_CONFIG_VERSION);
    assert!(migrated.key_mappings.is_empty());
    let rewritten: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.desired_config_path()).unwrap()).unwrap();
    assert_eq!(rewritten["protocol_version"], RUNTIME_CONFIG_VERSION);
    assert_eq!(rewritten["key_mappings"], serde_json::json!([]));

    let mut invalid = serde_json::to_value(RuntimeConfig::default()).unwrap();
    invalid["protocol_version"] = serde_json::json!(V1_RUNTIME_CONFIG_VERSION);
    invalid["max_correction_edits"] = serde_json::json!(3);
    invalid.as_object_mut().unwrap().remove("key_mappings");
    let original = serde_json::to_vec(&invalid).unwrap();
    std::fs::write(root.desired_config_path(), &original).unwrap();
    assert_eq!(root.read_runtime_config(), Err(DataError::InvalidConfig));
    assert_eq!(std::fs::read(root.desired_config_path()).unwrap(), original);

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn v2_runtime_config_migration_preserves_existing_key_mappings() {
    let path = std::env::temp_dir().join(format!(
        "yivacy-data-v2-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).unwrap();
    let root = DataRoot::from_path(&path).unwrap();

    let mapping = KeyMapping {
        key: KeyPattern {
            virtual_key: 123,
            scan_code: None,
            extended: None,
            unicode: None,
            modifiers: KeyModifiers::default(),
            input_mode: Some(InputMode::Chinese),
        },
        output: KeyOutput::CommitText {
            text: "用户自定义".to_owned(),
        },
    };
    let mut legacy = RuntimeConfig::default();
    legacy.protocol_version = V2_RUNTIME_CONFIG_VERSION;
    legacy.key_mappings = vec![mapping.clone()];
    let mut legacy_json = serde_json::to_value(&legacy).unwrap();
    legacy_json["protocol_version"] = serde_json::json!(V2_RUNTIME_CONFIG_VERSION);
    std::fs::write(
        root.desired_config_path(),
        serde_json::to_vec(&legacy_json).unwrap(),
    )
    .unwrap();

    let migrated = root.read_runtime_config().unwrap().unwrap();
    assert_eq!(migrated.protocol_version, RUNTIME_CONFIG_VERSION);
    assert_eq!(migrated.key_mappings, vec![mapping]);

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn v3_runtime_config_migration_preserves_existing_key_mappings() {
    let path = std::env::temp_dir().join(format!(
        "yivacy-data-v3-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).unwrap();
    let root = DataRoot::from_path(&path).unwrap();

    let mapping = KeyMapping {
        key: KeyPattern {
            virtual_key: 222,
            scan_code: None,
            extended: None,
            unicode: None,
            modifiers: KeyModifiers(1),
            input_mode: Some(InputMode::Chinese),
        },
        output: KeyOutput::CommitTextAfterComposition {
            text: "”".to_owned(),
        },
    };
    let mut legacy = RuntimeConfig::default();
    legacy.protocol_version = V3_RUNTIME_CONFIG_VERSION;
    legacy.key_mappings = vec![mapping.clone()];
    let mut legacy_json = serde_json::to_value(&legacy).unwrap();
    legacy_json["protocol_version"] = serde_json::json!(V3_RUNTIME_CONFIG_VERSION);
    std::fs::write(
        root.desired_config_path(),
        serde_json::to_vec(&legacy_json).unwrap(),
    )
    .unwrap();

    let migrated = root.read_runtime_config().unwrap().unwrap();
    assert_eq!(migrated.protocol_version, RUNTIME_CONFIG_VERSION);
    assert_eq!(migrated.key_mappings, vec![mapping]);
    let rewritten: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.desired_config_path()).unwrap()).unwrap();
    assert_eq!(rewritten["protocol_version"], RUNTIME_CONFIG_VERSION);

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn v4_runtime_config_migration_preserves_existing_key_mappings() {
    let path = std::env::temp_dir().join(format!(
        "yivacy-data-v4-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).unwrap();
    let root = DataRoot::from_path(&path).unwrap();

    let mapping = KeyMapping {
        key: KeyPattern {
            virtual_key: 37,
            scan_code: None,
            extended: None,
            unicode: None,
            modifiers: KeyModifiers::default(),
            input_mode: Some(InputMode::Chinese),
        },
        output: KeyOutput::PassThrough,
    };
    let mut legacy = RuntimeConfig::default();
    legacy.protocol_version = V4_RUNTIME_CONFIG_VERSION;
    legacy.key_mappings = vec![mapping.clone()];
    let mut legacy_json = serde_json::to_value(&legacy).unwrap();
    legacy_json["protocol_version"] = serde_json::json!(V4_RUNTIME_CONFIG_VERSION);
    std::fs::write(
        root.desired_config_path(),
        serde_json::to_vec(&legacy_json).unwrap(),
    )
    .unwrap();

    let migrated = root.read_runtime_config().unwrap().unwrap();
    assert_eq!(migrated.protocol_version, RUNTIME_CONFIG_VERSION);
    assert_eq!(migrated.key_mappings, vec![mapping]);

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn v5_runtime_config_migration_uses_balanced_decode_defaults() {
    let path = std::env::temp_dir().join(format!(
        "yivacy-data-v5-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).unwrap();
    let root = DataRoot::from_path(&path).unwrap();
    let mut legacy = serde_json::to_value(RuntimeConfig::default()).unwrap();
    legacy["protocol_version"] = serde_json::json!(V5_RUNTIME_CONFIG_VERSION);
    let object = legacy.as_object_mut().unwrap();
    object.remove("candidate_preference");
    object.remove("user_context_weight_percent");
    object.remove("boundary_penalty_units");
    std::fs::write(
        root.desired_config_path(),
        serde_json::to_vec(&legacy).unwrap(),
    )
    .unwrap();

    let migrated = root.read_runtime_config().unwrap().unwrap();
    assert_eq!(migrated.protocol_version, RUNTIME_CONFIG_VERSION);
    assert_eq!(migrated.candidate_preference, CandidatePreference::Balanced);
    assert_eq!(migrated.user_context_weight_percent, 20);
    assert_eq!(migrated.boundary_penalty_units, 32);
    assert_eq!(migrated.key_mappings, RuntimeConfig::default().key_mappings);

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn first_runtime_config_creation_writes_json_defaults_once() {
    let path = std::env::temp_dir().join(format!(
        "yivacy-data-first-config-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).unwrap();
    let root = DataRoot::from_path(&path).unwrap();

    assert!(root.read_runtime_config().unwrap().is_none());
    let expected: RuntimeConfig = serde_json::from_str(include_str!("../default-config.json"))
        .expect("the default config JSON should be valid");
    let created = root
        .read_or_create_runtime_config()
        .expect("the first runtime config should be created from its JSON template");
    assert_eq!(created, expected);
    assert_eq!(created.key_mappings.len(), 21);
    assert!(created
        .key_mappings
        .iter()
        .all(|mapping| mapping.key.input_mode == Some(InputMode::Chinese)));
    for (virtual_key, delta) in [(37, -1), (39, 1)] {
        assert!(created.key_mappings.iter().any(|mapping| {
            mapping.key.virtual_key == virtual_key
                && mapping.key.modifiers.0 == 0
                && mapping.output == KeyOutput::MoveCursor { delta }
        }));
    }
    for (virtual_key, delta) in [(38, -1), (40, 1)] {
        assert!(created.key_mappings.iter().any(|mapping| {
            mapping.key.virtual_key == virtual_key
                && mapping.key.modifiers.0 == 0
                && mapping.output
                    == KeyOutput::Navigate {
                        nav: CandidateNav::Move { delta },
                    }
        }));
    }
    assert!(created.key_mappings.iter().any(|mapping| {
        mapping.key.virtual_key == 222
            && mapping.key.modifiers.0 == 0
            && mapping.output
                == KeyOutput::AlternateTextAfterComposition {
                    first: "‘".to_owned(),
                    second: "’".to_owned(),
                }
    }));
    assert!(created.key_mappings.iter().any(|mapping| {
        mapping.key.virtual_key == 222
            && mapping.key.modifiers.0 == 1
            && mapping.output
                == KeyOutput::AlternateTextAfterComposition {
                    first: "“".to_owned(),
                    second: "”".to_owned(),
                }
    }));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(
            &std::fs::read(root.desired_config_path()).unwrap()
        )
        .unwrap()["key_mappings"],
        serde_json::to_value(&expected.key_mappings).unwrap()
    );

    let mut explicitly_empty = created;
    explicitly_empty.key_mappings.clear();
    root.write_runtime_config(&explicitly_empty).unwrap();
    assert!(root
        .read_or_create_runtime_config()
        .unwrap()
        .key_mappings
        .is_empty());

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn legacy_config_is_ignored_and_left_untouched() {
    let path = std::env::temp_dir().join(format!(
        "yivacy-data-legacy-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let root = DataRoot::from_path(&path).unwrap();
    let legacy_config_path = path.join("runtime").join("desired.json");
    std::fs::create_dir_all(legacy_config_path.parent().unwrap()).unwrap();
    std::fs::write(
        &legacy_config_path,
        serde_json::to_vec(&RuntimeConfig::default()).unwrap(),
    )
    .unwrap();
    let legacy_config_directory = path.join("config");
    std::fs::create_dir_all(&legacy_config_directory).unwrap();
    std::fs::write(legacy_config_directory.join("legacy.txt"), "keep").unwrap();

    root.ensure_layout().unwrap();
    assert_eq!(root.read_runtime_config().unwrap(), None);
    assert!(!root.desired_config_path().exists());
    assert!(legacy_config_path.is_file());
    assert!(legacy_config_directory.join("legacy.txt").is_file());

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn runtime_config_rejects_correction_limits_above_two() {
    let invalid_config = RuntimeConfig {
        max_correction_edits: 3,
        ..RuntimeConfig::default()
    };
    assert_eq!(invalid_config.validate(), Err(DataError::InvalidConfig));
}

#[test]
fn runtime_config_defaults_and_validates_decode_preferences() {
    let defaults = RuntimeConfig::default();
    assert_eq!(defaults.candidate_preference, CandidatePreference::Balanced);
    assert_eq!(defaults.user_context_weight_percent, 20);
    assert_eq!(defaults.boundary_penalty_units, 32);
    assert_eq!(defaults.validate(), Ok(()));

    let invalid_context = RuntimeConfig {
        user_context_weight_percent: 51,
        ..defaults.clone()
    };
    assert_eq!(invalid_context.validate(), Err(DataError::InvalidConfig));
    let invalid_boundary = RuntimeConfig {
        boundary_penalty_units: 65,
        ..defaults
    };
    assert_eq!(invalid_boundary.validate(), Err(DataError::InvalidConfig));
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
    let mut invalid_config = default_runtime_config().unwrap();
    invalid_config.key_mappings.push(KeyMapping {
        key: KeyPattern {
            virtual_key: 0x7b,
            scan_code: None,
            extended: None,
            unicode: None,
            modifiers: KeyModifiers::default(),
            input_mode: Some(InputMode::Chinese),
        },
        output: KeyOutput::MoveCursor { delta: 0 },
    });
    assert_eq!(invalid_config.validate(), Err(DataError::InvalidConfig));
}
