macro_rules! yivacy_tests {
    (candidate) => {
        use super::*;

        fn snapshot(revision: u64) -> CandidateSnapshot {
            CandidateSnapshot {
                protocol_version: CANDIDATE_PROTOCOL_VERSION,
                context_id: "ctx-1".to_owned(),
                revision,
                visible: true,
                anchor: ScreenRect {
                    left: 10,
                    top: 20,
                    right: 30,
                    bottom: 40,
                },
                candidates: vec![CandidateItem {
                    id: 42,
                    ordinal: 1,
                    text: "书".to_owned(),
                    annotation: Some("user".to_owned()),
                }],
            }
        }

        #[test]
        fn candidate_snapshot_and_action_round_trip_with_revision() {
            let snapshot = snapshot(7);
            let encoded = encode_candidate_snapshot(&snapshot).expect("snapshot should encode");
            assert_eq!(decode_candidate_snapshot(&encoded).unwrap(), snapshot);
            let action = CandidateAction::Select {
                context_id: "ctx-1".to_owned(),
                revision: 7,
                candidate_id: 42,
            };
            let encoded = encode_candidate_action(&action).expect("action should encode");
            assert_eq!(decode_candidate_action(&encoded).unwrap(), action);
        }

        #[test]
        fn candidate_protocol_rejects_bad_ordinals_and_zero_revisions() {
            let action = CandidateAction::Cancel {
                context_id: "ctx-1".to_owned(),
                revision: 0,
            };
            assert_eq!(
                action.validate(),
                Err(ProtocolErrorCode::InvalidCandidateAction)
            );
            let mut bad = snapshot(1);
            bad.candidates[0].ordinal = 2;
            assert_eq!(
                bad.validate(),
                Err(ProtocolErrorCode::InvalidCandidateSnapshot)
            );
        }

        #[test]
        fn context_ids_reject_path_and_punctuation_bytes() {
            assert!(validate_context_id("ctx-01ab_CD-2"));
            assert!(!validate_context_id(""));
            assert!(!validate_context_id("ctx/1"));
            assert!(!validate_context_id("ctx.1"));
            assert!(!validate_context_id(&"c".repeat(MAX_CONTEXT_ID_BYTES + 1)));
        }

        #[test]
        fn candidate_page_rejects_control_text_and_oversized_annotation() {
            let mut candidates = vec![CandidateItem {
                id: 1,
                ordinal: 1,
                text: "书".to_owned(),
                annotation: None,
            }];
            assert_eq!(validate_candidates(&candidates), Ok(()));
            candidates[0].text = "a\u{7}".to_owned();
            assert_eq!(
                validate_candidates(&candidates),
                Err(ProtocolErrorCode::InvalidCandidateSnapshot)
            );
            candidates[0].text = "书".to_owned();
            candidates[0].annotation = Some("x".repeat(MAX_CANDIDATE_TEXT_BYTES + 1));
            assert_eq!(
                validate_candidates(&candidates),
                Err(ProtocolErrorCode::InvalidCandidateSnapshot)
            );
        }

        #[test]
        fn viewport_requires_a_numbered_page_and_a_visible_selection() {
            let good = CandidateViewport {
                context_id: "ctx-1".to_owned(),
                revision: 3,
                page_index: 0,
                page_count: 1,
                visible_ids: vec![4, 5],
                selected_id: Some(5),
            };
            assert_eq!(good.validate(), Ok(()));

            let mut empty_page = good.clone();
            empty_page.visible_ids.clear();
            assert_eq!(
                empty_page.validate(),
                Err(ProtocolErrorCode::InvalidCandidateViewport)
            );

            let mut hidden_selection = good.clone();
            hidden_selection.selected_id = Some(9);
            assert_eq!(
                hidden_selection.validate(),
                Err(ProtocolErrorCode::InvalidCandidateViewport)
            );

            let mut page_out_of_range = good;
            page_out_of_range.page_count = 1;
            page_out_of_range.page_index = 2;
            assert_eq!(
                page_out_of_range.validate(),
                Err(ProtocolErrorCode::InvalidCandidateViewport)
            );
        }

        #[test]
        fn messages_round_trip_through_length_prefixed_frames() {
            let messages = [
                CandidateMessage::Snapshot {
                    snapshot: snapshot(2),
                },
                CandidateMessage::Intent {
                    intent: CandidateIntent::new(
                        "ctx-1".to_owned(),
                        2,
                        CandidateNav::Move { delta: 1 },
                    ),
                },
                CandidateMessage::SettingsOpen,
                CandidateMessage::Action {
                    action: CandidateAction::Cancel {
                        context_id: "ctx-1".to_owned(),
                        revision: 2,
                    },
                },
                CandidateMessage::Viewport {
                    viewport: CandidateViewport {
                        context_id: "ctx-1".to_owned(),
                        revision: 2,
                        page_index: 0,
                        page_count: 1,
                        visible_ids: vec![42],
                        selected_id: None,
                    },
                },
            ];
            let mut buffer = Vec::new();
            for message in &messages {
                write_candidate_frame(&mut buffer, message).expect("frame writes");
            }
            let mut reader = std::io::Cursor::new(buffer);
            for message in &messages {
                assert_eq!(
                    read_candidate_frame(&mut reader).unwrap().as_ref(),
                    Some(message)
                );
            }
            assert_eq!(read_candidate_frame(&mut reader).unwrap(), None);
        }

        #[test]
        fn an_intent_without_movement_is_rejected() {
            let message = CandidateMessage::Intent {
                intent: CandidateIntent::new(
                    "ctx-1".to_owned(),
                    2,
                    CandidateNav::Move { delta: 0 },
                ),
            };
            assert_eq!(
                message.validate(),
                Err(ProtocolErrorCode::InvalidCandidateMessage)
            );
        }
    };
    (engine) => {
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
            let encoded =
                encode_engine_response(&EngineResponse::Shutdown).expect("shutdown encodes");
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
    };
    (settings) => {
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
    };
}
