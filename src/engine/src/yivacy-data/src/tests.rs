use super::*;

#[test]
fn temporary_file_collision_preserves_the_existing_file() {
    let path = std::env::temp_dir().join(format!(
        "yivacy-data-collision-test-{}-{}",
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

    assert!(write_json_to_temporary(&target, &temporary, b"new").is_err());
    assert_eq!(std::fs::read(&temporary).unwrap(), b"keep");
    assert!(!target.exists());
    let _ = std::fs::remove_dir_all(path);
}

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
    for name in ["dictionaries", "octagram", "logs", "tmp"] {
        assert!(path.join(name).is_dir());
    }
    assert_eq!(root.user_db(), path.join("user.db"));

    root.write_runtime_config(&RuntimeConfig::default())
        .unwrap();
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
    let expected = RuntimeConfig::default();
    let created = root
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
    root.write_runtime_config(&explicitly_empty).unwrap();
    assert!(root
        .read_or_create_runtime_config()
        .unwrap()
        .key_mappings
        .is_empty());

    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn fresh_runtime_config_does_not_select_or_stage_an_octagram_model() {
    let path = std::env::temp_dir().join(format!(
        "yivacy-data-no-default-model-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let root = DataRoot::from_path(&path).unwrap();
    let fresh = root.read_or_create_runtime_config().unwrap();
    assert_eq!(fresh.octagram_model_id, None);
    assert!(!root.octagram_models_dir().exists());

    let mut selected = fresh;
    selected.octagram_model_id = Some("import-local-model".to_owned());
    root.write_runtime_config(&selected).unwrap();
    assert_eq!(root.read_or_create_runtime_config().unwrap(), selected);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn model_staging_requires_an_import_id_and_writes_metadata_with_the_model() {
    let path = std::env::temp_dir().join(format!(
        "yivacy-data-stage-model-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let source = path.join("source.gram");
    std::fs::create_dir_all(&path).unwrap();
    std::fs::write(&source, b"model bytes").unwrap();
    let root = DataRoot::from_path(path.join("profile")).unwrap();
    assert_eq!(
        root.stage_octagram_model(&source, "bundled-model", "Model"),
        Err(DataError::InvalidIdentifier)
    );

    root.stage_octagram_model(&source, "import-1", "Imported model")
        .unwrap();
    assert_eq!(
        std::fs::read(root.octagram_model("import-1").unwrap()).unwrap(),
        b"model bytes"
    );
    let metadata: serde_json::Value = serde_json::from_slice(
        &std::fs::read(root.octagram_model_metadata("import-1").unwrap()).unwrap(),
    )
    .unwrap();
    assert_eq!(metadata, serde_json::json!({"name": "Imported model"}));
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
        "yivacy-data-unknown-config-{}-{}",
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

    assert_eq!(root.read_runtime_config(), Err(DataError::Parse));
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn runtime_config_defaults_and_validates_decode_preferences() {
    let defaults = RuntimeConfig::default();
    assert_eq!(default_runtime_config().unwrap(), defaults);
    assert_eq!(defaults.protocol_version, 1);
    assert_eq!(defaults.candidate_preference, CandidatePreference::Balanced);
    assert_eq!(defaults.user_context_weight_percent, 20);
    assert_eq!(defaults.boundary_penalty_units, 32);
    assert_eq!(defaults.validate(), Ok(()));

    let debug_logging = RuntimeConfig {
        log_level: "debug".to_owned(),
        ..defaults.clone()
    };
    assert_eq!(debug_logging.validate(), Ok(()));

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
        trigger: KeyMappingTrigger::Down,
        output: KeyOutput::MoveCursor { delta: 0 },
    });
    assert_eq!(invalid_config.validate(), Err(DataError::InvalidConfig));
}

#[test]
fn candidate_ui_defaults_in_existing_v1_configs_and_round_trips() {
    let mut json = serde_json::to_value(RuntimeConfig::default()).unwrap();
    json.as_object_mut().unwrap().remove("candidate_ui");
    let mut config: RuntimeConfig = serde_json::from_value(json).unwrap();
    assert_eq!(config.protocol_version, 1);
    assert_eq!(config.candidate_ui, CandidateUiConfig::default());
    assert_eq!(config.candidate_ui.enter_ms, 280);
    config.candidate_ui = CandidateUiConfig {
        theme: "dark".into(),
        enter_ms: 0,
        exit_ms: 2000,
        highlight_ms: 1000,
    };
    config.validate().unwrap();
    let saved: RuntimeConfig =
        serde_json::from_slice(&serde_json::to_vec(&config).unwrap()).unwrap();
    assert_eq!(saved, config);
    config.candidate_ui.exit_ms = 2001;
    assert!(config.validate().is_err());
    config.candidate_ui = CandidateUiConfig {
        theme: "invalid".into(),
        ..CandidateUiConfig::default()
    };
    assert!(config.validate().is_err());
}
