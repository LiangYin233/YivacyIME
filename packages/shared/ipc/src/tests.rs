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
                decode_ui_client_message(&[0xff]).unwrap_err(),
                ProtocolErrorCode::InvalidPayload
            );
            assert_eq!(
                decode_ui_server_message(&[0xff]).unwrap_err(),
                ProtocolErrorCode::InvalidPayload
            );
            assert_eq!(
                decode_ui_client_message(&[]).unwrap_err(),
                ProtocolErrorCode::InvalidPayload
            );

            let huge = vec![0u8; crate::MAX_REQUEST_BYTES + 1];
            assert_eq!(
                decode_ui_client_message(&huge).unwrap_err(),
                ProtocolErrorCode::RequestTooLarge
            );

            let extra = vec![
                CandidateItem {
                    id: 1,
                    text: "甲".into(),
                    annotation: None,
                },
                CandidateItem {
                    id: 2,
                    text: "乙".into(),
                    annotation: Some("user".into()),
                },
            ];
            let anchor = ScreenRect {
                left: 1,
                top: 2,
                right: 3,
                bottom: 4,
            };
            let full = UiClientMessage::Snapshot(CandidateSnapshot {
                revision: 9,
                generation: 4,
                selected_id: Some(2),
                visible: true,
                selectable: true,
                anchor,
                candidates: extra.clone(),
            });
            let mut framed_full = Vec::new();
            encode_framed_ui_client_into(&full, &mut framed_full).unwrap();
            let mut framed_parts = Vec::new();
            encode_framed_ui_snapshot_into(
                &CandidateSnapshotRef {
                    revision: 9,
                    generation: 4,
                    selected_id: Some(2),
                    visible: true,
                    selectable: true,
                    anchor,
                    base_candidates: &extra[..1],
                    extra_chunks: &[&extra[1..]],
                },
                &mut framed_parts,
            )
            .unwrap();
            assert_eq!(framed_full, framed_parts);
        }
    };
    (engine) => {
        use super::*;
        use crate::candidate::{
            decode_ui_client_message, decode_ui_server_message, encode_ui_client_message,
            encode_ui_server_message, UiClientMessage, UiServerMessage, UI_PIPE_NAME,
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
                let value = entry["message"].clone();
                match channel {
                    "engine" if direction.ends_with("-> server") => {
                        let req: EngineRequest = serde_json::from_value(value).unwrap();
                        let encoded = encode_engine_request(&req).unwrap();
                        assert_eq!(decode_engine_request(&encoded).unwrap(), req);
                        let env = EngineRequestEnvelope {
                            request_id: 42,
                            request: req,
                        };
                        let env_bytes = encode_engine_request_envelope(&env).unwrap();
                        assert_eq!(decode_engine_request_envelope(&env_bytes).unwrap(), env);
                        checked += 1;
                    }
                    "engine" if direction.starts_with("server ->") => {
                        let resp: EngineResponse = serde_json::from_value(value).unwrap();
                        let encoded = encode_engine_response(&resp).unwrap();
                        assert_eq!(decode_engine_response(&encoded).unwrap(), resp);
                        let env = EngineResponseEnvelope {
                            request_id: 42,
                            response: resp,
                        };
                        let env_bytes = encode_engine_response_envelope(&env).unwrap();
                        assert_eq!(decode_engine_response_envelope(&env_bytes).unwrap(), env);
                        checked += 1;
                    }
                    "ui" if direction.starts_with("UI ->") => {
                        let ui: UiServerMessage = serde_json::from_value(value).unwrap();
                        let reencoded = encode_ui_server_message(&ui).unwrap();
                        assert_eq!(decode_ui_server_message(&reencoded).unwrap(), ui);
                        checked += 1;
                    }
                    "ui" => {
                        let ui: UiClientMessage = serde_json::from_value(value).unwrap();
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
            let view = SessionView {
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
            };
            let response = EngineResponse::Update(view.clone());
            let bytes = encode_engine_response(&response).unwrap();
            assert_eq!(decode_engine_response(&bytes).unwrap(), response);

            let mut framed = Vec::new();
            encode_framed_engine_response_into(7, &response, &mut framed).unwrap();
            let len = u32::from_be_bytes(framed[..crate::FRAME_HEADER_BYTES].try_into().unwrap())
                as usize;
            let env = decode_engine_response_envelope(&framed[crate::FRAME_HEADER_BYTES..]).unwrap();
            assert_eq!(env.request_id, 7);
            assert_eq!(env.response, response);
            assert_eq!(len, framed.len() - crate::FRAME_HEADER_BYTES);

            // Zero-clone preview and append helpers match owned SessionView encoding byte-for-byte.
            let mut preview_borrowed = Vec::new();
            encode_framed_candidate_preview_into(9, &view, &view.candidates, &mut preview_borrowed)
                .unwrap();
            let mut preview_owned = Vec::new();
            encode_framed_engine_response_into(
                9,
                &EngineResponse::CandidatePreview(view.clone()),
                &mut preview_owned,
            )
            .unwrap();
            assert_eq!(preview_borrowed, preview_owned);

            let mut append_borrowed = Vec::new();
            encode_framed_candidate_append_into(9, &view, &view.candidates, &mut append_borrowed)
                .unwrap();
            let mut append_owned = Vec::new();
            encode_framed_engine_response_into(
                9,
                &EngineResponse::Update(SessionView {
                    candidate_update: CandidateUpdateKind::Append,
                    ..view
                }),
                &mut append_owned,
            )
            .unwrap();
            assert_eq!(append_borrowed, append_owned);

            let tap_decision = EngineResponse::KeyDecision(KeyDecisionResponse {
                disposition: KeyDisposition::PassThrough,
                effect: None,
                view: None,
                awaits_release: true,
            });
            let tap_bytes = encode_engine_response(&tap_decision).unwrap();
            assert_eq!(decode_engine_response(&tap_bytes).unwrap(), tap_decision);

            let hello_response = EngineResponse::Hello(EngineHello {
                debug_logging: true,
                key_preflight: vec![
                    KeyPreflightRule {
                        key: KeyPattern {
                            virtual_key: 0x41,
                            scan_code: Some(0x1e),
                            extended: Some(false),
                            unicode: Some('a'),
                            modifiers: KeyModifiers(KeyModifiers::SHIFT),
                            input_mode: Some(InputMode::Chinese),
                            when_composing: Some(false),
                        },
                        consume: KeyPreflightConsume::Always,
                    },
                    KeyPreflightRule {
                        key: KeyPattern {
                            virtual_key: 0x20,
                            scan_code: None,
                            extended: Some(true),
                            unicode: None,
                            modifiers: KeyModifiers(0),
                            input_mode: Some(InputMode::English),
                            when_composing: Some(true),
                        },
                        consume: KeyPreflightConsume::WhenComposing,
                    },
                ],
            });
            let hello_bytes = encode_engine_response(&hello_response).unwrap();
            assert_eq!(decode_engine_response(&hello_bytes).unwrap(), hello_response);

            // Rejects unknown tag, trailing bytes, invalid UTF-8, recursion depth overflow, truncated frames, and oversized input.
            assert_eq!(
                decode_engine_request(&[0xff]).unwrap_err(),
                ProtocolErrorCode::InvalidPayload
            );
            let mut trailing = encode_engine_request(&EngineRequest::Status).unwrap();
            trailing.push(0);
            assert_eq!(
                decode_engine_request(&trailing).unwrap_err(),
                ProtocolErrorCode::InvalidPayload
            );
            // Invalid UTF-8 string inside payload (TAG_STR=0x07, len=2, 0xff 0xfe).
            assert_eq!(
                decode_engine_request(&[0x07, 2, 0xff, 0xfe]).unwrap_err(),
                ProtocolErrorCode::InvalidPayload
            );
            // Truncated string length exceeding remaining bytes.
            assert_eq!(
                decode_engine_request(&[0x07, 10, b'a', b'b']).unwrap_err(),
                ProtocolErrorCode::InvalidPayload
            );
            // Excessive nesting depth (> 32).
            let mut deep = vec![0x0c; 40];
            deep.extend(std::iter::repeat_n(0x0e, 40));
            assert_eq!(
                decode_engine_request(&deep).unwrap_err(),
                ProtocolErrorCode::InvalidPayload
            );
            assert_eq!(
                decode_engine_request(&vec![0u8; crate::MAX_REQUEST_BYTES + 1]).unwrap_err(),
                ProtocolErrorCode::RequestTooLarge
            );
            assert!(crate::validate_identifier("tsf-2a_1"));
            assert!(!crate::validate_identifier("UPPER"));
        }
    };
}
