use super::*;
#[test]
fn runtime_control_shares_the_ui_channel_with_candidate_messages() {
    assert_eq!(UI_PIPE_NAME, crate::candidate::UI_PIPE_NAME);
}
#[test]
fn apply_round_trip_is_bounded() {
    let request = ControlRequest {
        protocol_version: CONTROL_PROTOCOL_VERSION,
        command: ControlCommand::Apply {
            request_id: "req-1".into(),
            config: RuntimeConfig {
                generation: 2,
                profile_id: "pinyin".into(),
                dictionary_ids: vec!["custom-1".into()],
                learning_enabled: true,
                log_level: "warn".into(),
            },
        },
    };
    let bytes = encode_request(&request).unwrap();
    assert_eq!(decode_request(&bytes).unwrap(), request);
}
