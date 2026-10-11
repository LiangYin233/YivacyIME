use super::*;

#[test]
fn layout_and_config_are_idempotent() {
    let path = std::env::temp_dir().join(format!("yivacy-data-test-{}", std::process::id()));
    let root = DataRoot::from_path(&path).unwrap();
    root.ensure_layout().unwrap();
    root.write_runtime_config(&RuntimeConfig::default())
        .unwrap();
    assert_eq!(
        root.read_runtime_config().unwrap(),
        Some(RuntimeConfig::default())
    );
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn identifiers_cannot_escape_layout() {
    let root = DataRoot::from_path(std::env::temp_dir()).unwrap();
    assert!(root.dictionary_pack("../outside").is_err());
    assert!(root.dictionary_pack("UPPER").is_err());
    assert!(root.dictionary_pack("custom-1").is_ok());
}
