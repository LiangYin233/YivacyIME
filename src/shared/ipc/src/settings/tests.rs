use super::*;

fn request(command: SettingsCommand) -> SettingsRequest {
    SettingsRequest {
        protocol_version: SETTINGS_PROTOCOL_VERSION,
        request_id: "req-01".to_owned(),
        deadline_ms: 5000,
        command,
    }
}

#[test]
fn request_round_trip_is_stable_and_bounded() {
    let request = request(SettingsCommand::ImportDictionary {
        path_alias: "imports/base.yaml".to_owned(),
    });
    let encoded = encode_request(&request).expect("request should encode");
    assert_eq!(
        decode_request(&encoded).expect("request should decode"),
        request
    );
}

#[test]
fn rejects_version_deadline_and_path_violations() {
    let mut request = request(SettingsCommand::GetState);
    request.protocol_version = SETTINGS_PROTOCOL_VERSION + 1;
    assert_eq!(request.validate(), Err(ProtocolErrorCode::ProtocolMismatch));
    request.protocol_version = SETTINGS_PROTOCOL_VERSION;
    request.deadline_ms = MAX_DEADLINE_MS + 1;
    assert_eq!(
        request.validate(),
        Err(ProtocolErrorCode::DeadlineOutOfRange)
    );
    request.deadline_ms = 5000;
    request.command = SettingsCommand::ImportDictionary {
        path_alias: "../outside.yvp".to_owned(),
    };
    assert_eq!(request.validate(), Err(ProtocolErrorCode::UnsafePath));
}

#[test]
fn rejects_unsafe_and_unbounded_identifiers() {
    let mut request = request(SettingsCommand::ValidateProfile {
        profile_id: "Pinyin".to_owned(),
    });
    assert_eq!(request.validate(), Err(ProtocolErrorCode::InvalidRequest));
    request.command = SettingsCommand::ResetUserData {
        profile_id: "pinyin".to_owned(),
    };
    assert_eq!(request.validate(), Ok(()));
    request.request_id = "req/01".to_owned();
    assert_eq!(request.validate(), Err(ProtocolErrorCode::InvalidRequest));
}

#[test]
fn oversized_wire_payload_is_rejected_before_deserialization() {
    let bytes = vec![b' '; MAX_REQUEST_BYTES + 1];
    assert_eq!(
        decode_request(&bytes),
        Err(ProtocolErrorCode::RequestTooLarge)
    );
}
