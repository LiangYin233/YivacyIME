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
