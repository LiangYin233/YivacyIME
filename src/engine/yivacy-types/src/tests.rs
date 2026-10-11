use super::{Action, ErrorCode, KeyStroke, Modifiers};

#[test]
fn error_codes_remain_stable() {
    assert_eq!(ErrorCode::StaleSnapshot.as_u32(), 2001);
    assert_eq!(ErrorCode::CorruptPack.as_u32(), 4002);
}

#[test]
fn action_json_is_versionable_and_round_trips() {
    let action = Action::Key(KeyStroke::text('你'));
    let json = serde_json::to_string(&action).expect("action JSON should serialize");
    assert_eq!(
        json,
        r#"{"type":"key","value":{"virtual_key":0,"unicode":"你","modifiers":0,"timestamp_ms":0}}"#
    );
    let decoded: Action = serde_json::from_str(&json).expect("action JSON should deserialize");
    assert_eq!(decoded, action);
}

#[test]
fn shortcut_modifiers_are_not_consumed_by_default() {
    assert!(!Modifiers(Modifiers::SHIFT).has_host_shortcut());
    assert!(Modifiers(Modifiers::CONTROL).has_host_shortcut());
}
