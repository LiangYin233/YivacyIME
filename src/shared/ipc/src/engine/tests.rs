use super::*;

fn view() -> SessionView {
    SessionView {
        revision: 3,
        composing: true,
        preedit_utf16: "shu".encode_utf16().collect(),
        cursor_utf16: 3,
        commit_utf16: None,
        end_composition: false,
        candidates: vec![CandidateItem {
            id: 4,
            ordinal: 1,
            text: "书".to_owned(),
            annotation: None,
        }],
    }
}

#[test]
fn request_and_response_frames_round_trip() {
    let request = EngineRequest::Input(InputRequest {
        context_id: "ab12-00000000000000ff".to_owned(),
        revision: 3,
        action: EngineAction::Key(KeyStrokeView::text('s')),
    });
    let encoded = encode_engine_request(&request).expect("request should encode");
    assert_eq!(decode_engine_request(&encoded).unwrap(), request);

    let response = EngineResponse::Update(UpdateResponse {
        context_id: "ab12-00000000000000ff".to_owned(),
        view: view(),
    });
    let encoded = encode_engine_response(&response).expect("response should encode");
    assert_eq!(decode_engine_response(&encoded).unwrap(), response);
}

#[test]
fn runtime_settings_use_the_engine_request_response_channel() {
    let config = RuntimeConfig {
        profile_id: "pinyin".into(),
        dictionary_ids: vec!["custom-1".into()],
        learning_enabled: false,
        log_level: "warn".into(),
    };
    let request = EngineRequest::Apply(config.clone());
    assert_eq!(
        decode_engine_request(&encode_engine_request(&request).unwrap()).unwrap(),
        request
    );
    let response = EngineResponse::Applied { generation: 2 };
    assert_eq!(
        decode_engine_response(&encode_engine_response(&response).unwrap()).unwrap(),
        response
    );
    let mut invalid = config;
    invalid.dictionary_ids = vec!["../outside".into()];
    assert!(encode_engine_request(&EngineRequest::Apply(invalid)).is_err());
}

#[test]
fn hello_and_status_frames_round_trip() {
    let hello = EngineRequest::Hello(HelloRequest {
        protocol_version: ENGINE_PROTOCOL_VERSION,
        client_id: "3f9a".to_owned(),
        client_build: "0.1.0".to_owned(),
    });
    let encoded = encode_engine_request(&hello).expect("hello should encode");
    assert_eq!(decode_engine_request(&encoded).unwrap(), hello);

    let status = EngineResponse::Status(StatusResponse {
        status: EngineStatus {
            engine_build: "0.1.0".to_owned(),
            started_ms: 42,
            protocol_version: ENGINE_PROTOCOL_VERSION,
            config_generation: 0,
            profile_id: "pinyin".to_owned(),
            pack_id: None,
            dictionary_size: 12,
            session_count: 1,
            clients: vec![ClientStatus {
                client_id: "3f9a".to_owned(),
                client_build: "0.1.0".to_owned(),
                contexts: 1,
            }],
        },
    });
    let encoded = encode_engine_response(&status).expect("status should encode");
    assert_eq!(decode_engine_response(&encoded).unwrap(), status);
}

#[test]
fn unit_variants_use_the_same_tagged_envelope() {
    let encoded = encode_engine_request(&EngineRequest::Status).expect("status encodes");
    assert_eq!(String::from_utf8(encoded).unwrap(), r#"{"kind":"status"}"#);
    let encoded = encode_engine_response(&EngineResponse::Shutdown).expect("shutdown encodes");
    assert_eq!(
        String::from_utf8(encoded).unwrap(),
        r#"{"kind":"shutdown"}"#
    );
    let encoded = encode_engine_response(&EngineResponse::Ack).expect("ack encodes");
    assert_eq!(String::from_utf8(encoded).unwrap(), r#"{"kind":"ack"}"#);
}

#[test]
fn oversized_and_malformed_frames_are_rejected() {
    let bytes = vec![b' '; MAX_ENGINE_FRAME_BYTES + 1];
    assert_eq!(
        decode_engine_request(&bytes),
        Err(ProtocolErrorCode::RequestTooLarge)
    );
    assert_eq!(
        decode_engine_request(
            br#"{"kind":"attach","payload":{"context_id":"ctx 1","profile_id":"pinyin"}}"#
        ),
        Err(ProtocolErrorCode::InvalidEngineMessage)
    );
    assert_eq!(
        decode_engine_response(br#"{"kind":"unknown"}"#),
        Err(ProtocolErrorCode::InvalidEngineMessage)
    );
}

#[test]
fn invalid_actions_and_views_are_rejected() {
    let request = EngineRequest::Input(InputRequest {
        context_id: "ctx-1".to_owned(),
        revision: 1,
        action: EngineAction::Key(KeyStrokeView {
            modifiers: KeyModifiers(1 << 15),
            ..KeyStrokeView::text('s')
        }),
    });
    assert_eq!(
        request.validate(),
        Err(ProtocolErrorCode::InvalidEngineMessage)
    );

    let mut invalid = view();
    invalid.cursor_utf16 = 4;
    assert_eq!(
        invalid.validate(),
        Err(ProtocolErrorCode::InvalidEngineMessage)
    );

    let mut invalid = view();
    invalid.candidates[0].ordinal = 2;
    assert_eq!(
        invalid.validate(),
        Err(ProtocolErrorCode::InvalidCandidateSnapshot)
    );
}

#[test]
fn modifier_bits_match_the_documented_layout() {
    assert_eq!(KeyModifiers::SHIFT, 1);
    assert_eq!(KeyModifiers::CONTROL, 2);
    assert_eq!(KeyModifiers::ALT, 4);
    assert_eq!(KeyModifiers::SUPER, 8);
    assert!(KeyModifiers(KeyModifiers::SUPER | KeyModifiers::SHIFT).has_host_shortcut());
    assert!(!KeyModifiers(KeyModifiers::SHIFT).has_host_shortcut());
    assert!(!KeyModifiers(0x10).is_valid());
}
