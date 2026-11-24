macro_rules! yivacy_tests {
    (candidate) => {
        use super::*;

        #[test]
        fn candidate_navigation_fixture_round_trips() {
            let raw = include_str!("../../../../tests/fixtures/candidate-navigation.json");
            let doc: serde_json::Value = serde_json::from_str(raw).unwrap();

            let snapshot: CandidateSnapshot =
                serde_json::from_value(doc["snapshot"].clone()).unwrap();
            let snap_msg = UiClientMessage::Snapshot(snapshot.clone());
            let encoded = encode_ui_client_message(&snap_msg).unwrap();
            assert_eq!(decode_ui_client_message(&encoded).unwrap(), snap_msg);

            let initial: CandidateViewport =
                serde_json::from_value(doc["initial"].clone()).unwrap();
            let viewport_msg = UiServerMessage::Viewport(initial);
            assert_eq!(
                decode_ui_server_message(&encode_ui_server_message(&viewport_msg).unwrap())
                    .unwrap(),
                viewport_msg
            );

            for step in doc["steps"].as_array().unwrap() {
                let intent: CandidateIntent =
                    serde_json::from_value(step["intent"].clone()).unwrap();
                let expected: CandidateViewport =
                    serde_json::from_value(step["expected"].clone()).unwrap();
                let intent_msg = UiClientMessage::Intent(intent);
                let vp_msg = UiServerMessage::Viewport(expected);
                assert_eq!(
                    decode_ui_client_message(&encode_ui_client_message(&intent_msg).unwrap())
                        .unwrap(),
                    intent_msg
                );
                assert_eq!(
                    decode_ui_server_message(&encode_ui_server_message(&vp_msg).unwrap()).unwrap(),
                    vp_msg
                );
            }
        }

        #[test]
        fn candidate_frames_round_trip_and_reject_malformed_or_oversize_payloads() {
            let hello = UiClientMessage::Hello {
                client_id: "../bad".into(),
            };
            assert_eq!(
                decode_ui_client_message(&encode_ui_client_message(&hello).unwrap()).unwrap(),
                hello
            );

            let append = UiClientMessage::Append {
                candidates: Vec::new(),
            };
            assert_eq!(
                decode_ui_client_message(&encode_ui_client_message(&append).unwrap()).unwrap(),
                append
            );

            let shutdown = UiClientMessage::Shutdown;
            assert_eq!(
                decode_ui_client_message(&encode_ui_client_message(&shutdown).unwrap()).unwrap(),
                shutdown
            );

            let select = UiServerMessage::Select {
                candidate_id: 7,
                snapshot_revision: 3,
            };
            assert_eq!(
                decode_ui_server_message(&encode_ui_server_message(&select).unwrap()).unwrap(),
                select
            );

            assert_eq!(
                decode_ui_client_message(b"{\"type\":\"unknown\"}").unwrap_err(),
                ProtocolErrorCode::InvalidPayload
            );
            assert_eq!(
                decode_ui_server_message(b"{\"type\":\"shutdown\"}").unwrap_err(),
                ProtocolErrorCode::InvalidPayload
            );

            let huge = vec![b' '; crate::MAX_REQUEST_BYTES + 1];
            assert_eq!(
                decode_ui_client_message(&huge).unwrap_err(),
                ProtocolErrorCode::RequestTooLarge
            );
        }
    };
    (engine) => {
        use super::*;
        use crate::candidate::{
            decode_ui_client_message, decode_ui_server_message, encode_ui_client_message,
            encode_ui_server_message, UI_PIPE_NAME,
        };

        #[test]
        fn protocol_examples_fixture_round_trips_all_pipe_frames() {
            let raw = include_str!("../../../../tests/fixtures/protocol-examples.json");
            let doc: serde_json::Value = serde_json::from_str(raw).unwrap();
            assert_eq!(doc["engine_pipe"].as_str().unwrap(), ENGINE_PIPE_NAME);
            assert_eq!(doc["ui_pipe"].as_str().unwrap(), UI_PIPE_NAME);

            let mut checked = 0usize;
            for entry in doc["pipe_examples"].as_array().unwrap() {
                let channel = entry["channel"].as_str().unwrap();
                let direction = entry["direction"].as_str().unwrap();
                let bytes = serde_json::to_vec(&entry["message"]).unwrap();
                match channel {
                    "engine" if direction.ends_with("-> server") => {
                        let req = decode_engine_request(&bytes).unwrap();
                        let reencoded = encode_engine_request(&req).unwrap();
                        assert_eq!(decode_engine_request(&reencoded).unwrap(), req);
                        checked += 1;
                    }
                    "engine" if direction.starts_with("server ->") => {
                        let resp = decode_engine_response(&bytes).unwrap();
                        let reencoded = encode_engine_response(&resp).unwrap();
                        assert_eq!(decode_engine_response(&reencoded).unwrap(), resp);
                        checked += 1;
                    }
                    "ui" if direction.starts_with("UI ->") => {
                        let ui = decode_ui_server_message(&bytes).unwrap();
                        let reencoded = encode_ui_server_message(&ui).unwrap();
                        assert_eq!(decode_ui_server_message(&reencoded).unwrap(), ui);
                        checked += 1;
                    }
                    "ui" => {
                        let ui = decode_ui_client_message(&bytes).unwrap();
                        let reencoded = encode_ui_client_message(&ui).unwrap();
                        assert_eq!(decode_ui_client_message(&reencoded).unwrap(), ui);
                        checked += 1;
                    }
                    other => panic!("unexpected channel {other} in protocol-examples.json"),
                }
            }
            assert!(
                checked >= 20,
                "expected >= 20 round-tripped protocol examples, got {checked}"
            );
        }

        #[test]
        fn engine_frames_round_trip_and_reject_malformed_or_oversize_payloads() {
            let response = EngineResponse::Update(SessionView {
                composing: true,
                preedit: "ni".into(),
                cursor_utf16: 2,
                commit: None,
                end_composition: false,
                teardown_policy: yivacy_rules::TeardownPolicy::CommitPreedit,
                candidates_selectable: true,
                generation: 1,
                candidate_update: CandidateUpdateKind::Replace,
                candidates: vec![crate::CandidateItem {
                    id: 1,
                    text: "你".into(),
                    annotation: None,
                }],
            });
            let bytes = encode_engine_response(&response).unwrap();
            assert_eq!(decode_engine_response(&bytes).unwrap(), response);

            let framed = crate::encode_framed_message(&response).unwrap();
            let len = u32::from_be_bytes(framed[..crate::FRAME_HEADER_BYTES].try_into().unwrap())
                as usize;
            assert_eq!(&framed[crate::FRAME_HEADER_BYTES..], bytes.as_slice());
            assert_eq!(len, bytes.len());

            let tap_decision = EngineResponse::KeyDecision(KeyDecisionResponse {
                disposition: KeyDisposition::PassThrough,
                effect: None,
                view: None,
                awaits_release: true,
            });
            let tap_bytes = encode_engine_response(&tap_decision).unwrap();
            assert_eq!(decode_engine_response(&tap_bytes).unwrap(), tap_decision);

            assert_eq!(
                decode_engine_request(b"{\"kind\":\"unknown\"}").unwrap_err(),
                ProtocolErrorCode::InvalidPayload
            );
            assert_eq!(
                decode_engine_request(&vec![b' '; crate::MAX_REQUEST_BYTES + 1]).unwrap_err(),
                ProtocolErrorCode::RequestTooLarge
            );
            assert!(crate::validate_identifier("tsf-2a_1"));
            assert!(!crate::validate_identifier("UPPER"));
        }
    };
}
