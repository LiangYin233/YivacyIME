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
    valid["protocol_version"] = serde_json::json!(PREVIOUS_RUNTIME_CONFIG_VERSION);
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
    invalid["protocol_version"] = serde_json::json!(PREVIOUS_RUNTIME_CONFIG_VERSION);
    invalid["max_correction_edits"] = serde_json::json!(3);
    invalid.as_object_mut().unwrap().remove("key_mappings");
    let original = serde_json::to_vec(&invalid).unwrap();
    std::fs::write(root.desired_config_path(), &original).unwrap();
    assert_eq!(root.read_runtime_config(), Err(DataError::InvalidConfig));
    assert_eq!(std::fs::read(root.desired_config_path()).unwrap(), original);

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
