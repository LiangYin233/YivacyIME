use super::*;
#[test]
fn runtime_control_endpoint_is_separate_from_candidate_channel() {
    assert_ne!(CONTROL_HTTP_ADDR, crate::CANDIDATE_SOCKET_ADDR);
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
