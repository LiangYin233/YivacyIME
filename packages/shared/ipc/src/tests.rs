macro_rules! yivacy_tests {
    (candidate) => {
        use super::*;
        use crate::{decode_ui_message, encode_ui_message, UiMessage};

        fn encode(message: &CandidateMessage) -> Result<Vec<u8>, ProtocolErrorCode> {
            encode_ui_message(&UiMessage::Candidate(message.clone()))
        }

        fn decode(bytes: &[u8]) -> Result<CandidateMessage, ProtocolErrorCode> {
            let UiMessage::Candidate(message) = decode_ui_message(bytes)? else {
                panic!("expected a candidate frame");
            };
            Ok(message)
        }

        fn decode_json(message: &serde_json::Value) -> Result<CandidateMessage, ProtocolErrorCode> {
            decode(&serde_json::to_vec(&serde_json::json!({"channel": "candidate", "payload": message})).unwrap())
        }

        fn snapshot() -> CandidateSnapshot {
            CandidateSnapshot {
                selected_id: None,
                visible: true,
                selectable: true,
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
        fn candidate_state_updates_contain_only_metadata() {
            let message = CandidateMessage::State { state: CandidateStateUpdate {
                visible: true, selectable: false, anchor: snapshot().anchor,
            }};
            let encoded = encode(&message).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
            assert!(value["payload"]["state"].get("candidates").is_none());
            assert!(value["payload"]["state"].get("selected_id").is_none());
            assert_eq!(decode(&encoded).unwrap(), message);
        }

        #[test]
        fn candidate_snapshot_and_action_round_trip_without_semantic_candidate_validation() {
            let mut waiting = snapshot();
            waiting.selectable = false;
            let waiting = CandidateMessage::Snapshot { snapshot: waiting };
            let encoded = encode(&waiting).expect("stale rows should encode");
            assert_eq!(decode(&encoded).unwrap(), waiting);

            let action = CandidateMessage::Action {
                action: CandidateAction::Select { candidate_id: 42 },
            };
            let encoded = encode(&action).expect("action should encode");
            assert_eq!(decode(&encoded).unwrap(), action);

            let mut unrestricted = snapshot();
            unrestricted.candidates = vec![
                CandidateItem {
                    id: 0,
                    ordinal: 9,
                    text: String::new(),
                    annotation: Some("x".repeat(1_025)),
                },
                CandidateItem {
                    id: 0,
                    ordinal: 0,
                    text: "多字".to_owned(),
                    annotation: None,
                },
                CandidateItem {
                    id: 2,
                    ordinal: 4,
                    text: "\u{7}".to_owned(),
                    annotation: None,
                },
                CandidateItem {
                    id: 2,
                    ordinal: 1,
                    text: "many".repeat(257),
                    annotation: None,
                },
            ];
            unrestricted
                .candidates
                .extend((4..=MAX_CANDIDATES).map(|index| CandidateItem {
                    id: 0,
                    ordinal: 0,
                    text: format!("句子{index}"),
                    annotation: None,
                }));

            let message = CandidateMessage::Snapshot {
                snapshot: unrestricted,
            };
            let encoded = encode(&message).expect("message should encode");
            assert_eq!(decode(&encoded).unwrap(), message);
            assert_eq!(
                decode(b"{}"),
                Err(ProtocolErrorCode::InvalidJson)
            );

            let item = serde_json::to_value(&snapshot().candidates[0]).unwrap();
            assert_eq!(
                item,
                serde_json::json!({
                    "id": 42,
                    "ordinal": 1,
                    "text": "书",
                    "annotation": "user"
                })
            );
        }

        #[test]
        fn single_character_rows_can_extend_the_snapshot_beyond_the_word_budget() {
            let mut state = snapshot();
            state.candidates = (0..4_096)
                .map(|index| CandidateItem {
                    id: index + 1,
                    ordinal: (index + 1) as u16,
                    text: if index < 32 {
                        format!("词语{index}")
                    } else {
                        char::from_u32(0x4e00 + index).unwrap().to_string()
                    },
                    annotation: None,
                })
                .collect();
            let expected = state.clone();
            let mut received = Vec::new();
            let mut transferred_bytes = 0;
            for message in state.into_messages() {
                let message = crate::ui::UiMessage::Candidate(message);
                let encoded = crate::ui::encode_ui_message(&message).unwrap();
                assert!(encoded.len() <= crate::MAX_REQUEST_BYTES);
                transferred_bytes += encoded.len();
                match crate::ui::decode_ui_message(&encoded).unwrap() {
                    crate::ui::UiMessage::Candidate(CandidateMessage::CandidatePage {
                        candidates,
                    }) => received.extend(candidates),
                    crate::ui::UiMessage::Candidate(CandidateMessage::Snapshot {
                        mut snapshot,
                    }) => {
                        assert_eq!(snapshot.candidates.len(), crate::CANDIDATES_PER_TRANSFER_PAGE);
                        received.append(&mut snapshot.candidates);
                    }
                    _ => panic!("unexpected candidate transfer message"),
                }
            }
            assert_eq!(received, expected.candidates);
            assert!(transferred_bytes > 64 * 1024);

            let viewport = CandidateViewport {
                page_starts: (0..4_096).step_by(7).collect(),
                navigation_id: 1,
                page_index: 585,
                page_count: 586,
                visible_ids: vec![4_096],
                selected_id: Some(4_096),
            };
            assert_eq!(viewport.validate(), Ok(()));
        }

        #[test]
        fn candidate_transfer_pages_fit_the_ui_frame_with_escaped_text() {
            let mut state = snapshot();
            state.candidates = (1..=80)
                .map(|id| CandidateItem {
                    id,
                    ordinal: id as u16,
                    text: "\u{7}".repeat(1_024),
                    annotation: None,
                })
                .collect();
            let expected = state.candidates.clone();

            let messages = state.into_messages();
            assert_eq!(messages.len(), 2);
            let mut received = Vec::new();
            for message in messages {
                let bytes = crate::ui::encode_ui_message(&crate::ui::UiMessage::Candidate(message)).unwrap();
                assert!(bytes.len() <= crate::MAX_REQUEST_BYTES);
                match crate::ui::decode_ui_message(&bytes).unwrap() {
                    crate::ui::UiMessage::Candidate(CandidateMessage::Snapshot { snapshot }) => {
                        assert!(snapshot.candidates.len() <= CANDIDATES_PER_TRANSFER_PAGE);
                        received.extend(snapshot.candidates);
                    }
                    crate::ui::UiMessage::Candidate(CandidateMessage::CandidatePage {
                        candidates,
                    }) => {
                        assert!(candidates.len() <= CANDIDATES_PER_TRANSFER_PAGE);
                        received.extend(candidates);
                    }
                    _ => panic!("unexpected candidate transfer message"),
                }
            }
            assert_eq!(received, expected);

            let pages = CandidateSnapshot::candidate_pages(expected.clone().into_iter());
            let mut appended = Vec::new();
            for message in pages {
                let bytes = crate::ui::encode_ui_message(&crate::ui::UiMessage::Candidate(message)).unwrap();
                assert!(bytes.len() <= crate::MAX_REQUEST_BYTES);
                let crate::ui::UiMessage::Candidate(CandidateMessage::CandidatePage {
                    candidates,
                }) = crate::ui::decode_ui_message(&bytes).unwrap()
                else {
                    panic!("expected candidate page");
                };
                appended.extend(candidates);
            }
            assert_eq!(appended, expected);
        }

        #[test]
        fn oversized_candidate_batch_is_rejected_by_the_final_encoder() {
            let mut state = snapshot();
            state.candidates[0].text = "x".repeat(crate::MAX_REQUEST_BYTES);
            let messages = state.into_messages();
            assert_eq!(messages.len(), 1);
            assert_eq!(crate::ui::encode_ui_message(&crate::ui::UiMessage::Candidate(messages[0].clone())), Err(ProtocolErrorCode::RequestTooLarge));
        }

        #[test]
        fn candidate_encoder_checks_the_complete_one_mib_payload() {
            let mut state = snapshot();
            state.candidates[0].text.clear();
            let overhead = encode(&CandidateMessage::Snapshot { snapshot: state.clone() }).unwrap().len();
            state.candidates[0].text = "x".repeat(crate::MAX_REQUEST_BYTES - overhead);
            let message = CandidateMessage::Snapshot { snapshot: state.clone() };
            assert_eq!(encode(&message).unwrap().len(), crate::MAX_REQUEST_BYTES);
            state.candidates[0].text.push('x');
            assert_eq!(encode(&CandidateMessage::Snapshot { snapshot: state }), Err(ProtocolErrorCode::RequestTooLarge));
        }

        #[test]
        fn candidate_fields_are_required_even_when_the_selection_is_null() {
            let mut value = serde_json::to_value(snapshot()).unwrap();
            assert!(value["selected_id"].is_null());
            value.as_object_mut().unwrap().remove("selected_id");
            let message = serde_json::json!({"type": "snapshot", "snapshot": value});
            assert!(decode_json(&message).is_err());

            let mut value = serde_json::json!({
                "type": "viewport", "viewport": {
                    "page_starts": [0], "navigation_id": 0,
                    "page_index": 0, "page_count": 1,
                    "visible_ids": [42], "selected_id": null
                }
            });
            assert!(decode_json(&value).is_ok());
            value["viewport"]
                .as_object_mut()
                .unwrap()
                .remove("page_starts");
            assert!(decode_json(&value).is_err());
        }

        #[test]
        fn viewport_requires_a_numbered_page_and_a_visible_selection() {
            let good = CandidateViewport {
                page_starts: vec![0],
                navigation_id: 0,
                page_index: 0,
                page_count: 1,
                visible_ids: vec![4, 5],
                selected_id: Some(5),
            };
            assert_eq!(good.validate(), Ok(()));

            let mut bad_pages = good.clone();
            bad_pages.page_starts.clear();
            assert_eq!(bad_pages.validate(), Err(ProtocolErrorCode::InvalidCandidateViewport));
            bad_pages.page_starts = vec![1];
            assert_eq!(bad_pages.validate(), Err(ProtocolErrorCode::InvalidCandidateViewport));
            bad_pages.page_starts = vec![0, 0];
            bad_pages.page_count = 2;
            assert_eq!(bad_pages.validate(), Err(ProtocolErrorCode::InvalidCandidateViewport));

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
        fn candidate_messages_round_trip() {
            let messages = [
                CandidateMessage::Anchor {
                    anchor: ScreenRect {
                        left: 100,
                        top: 200,
                        right: 100,
                        bottom: 220,
                    },
                },
                CandidateMessage::Snapshot {
                    snapshot: snapshot(),
                },
                CandidateMessage::Intent {
                    intent: CandidateIntent::new(1, CandidateNav::Move { delta: 1 }),
                },
                CandidateMessage::SettingsOpen,
                CandidateMessage::Action {
                    action: CandidateAction::Cancel,
                },
                CandidateMessage::Viewport {
                    viewport: CandidateViewport {
                        page_starts: vec![0],
                        navigation_id: 0,
                        page_index: 0,
                        page_count: 1,
                        visible_ids: vec![42],
                        selected_id: None,
                    },
                },
            ];
            for message in &messages {
                let encoded = encode(message).expect("message should encode");
                assert_eq!(decode(&encoded).unwrap(), *message);
            }
        }

        #[test]
        fn an_intent_without_movement_is_rejected() {
            let message = CandidateMessage::Intent {
                intent: CandidateIntent::new(1, CandidateNav::Move { delta: 0 }),
            };
            assert_eq!(
                message.validate(),
                Err(ProtocolErrorCode::InvalidCandidateMessage)
            );
        }
    };
    (engine) => {
        use super::*;

        #[test]
        fn user_dictionary_management_messages_validate_and_round_trip() {
            let page = EngineRequest::UserDictionaryPage(UserDictionaryPageRequest {
                layer: UserDictionaryLayer::Permanent,
                offset: 32,
                page_size: MAX_USER_DICTIONARY_PAGE_SIZE,
            });
            let encoded = encode_engine_request(&page).unwrap();
            assert_eq!(decode_engine_request(&encoded).unwrap(), page);

            for page_size in [0, MAX_USER_DICTIONARY_PAGE_SIZE + 1] {
                let invalid = EngineRequest::UserDictionaryPage(UserDictionaryPageRequest {
                    layer: UserDictionaryLayer::Frequency,
                    offset: 0,
                    page_size,
                });
                assert_eq!(
                    invalid.validate(),
                    Err(ProtocolErrorCode::InvalidEngineMessage)
                );
            }

            let delete = EngineRequest::UserDictionaryDelete(UserDictionaryDeleteRequest {
                layer: UserDictionaryLayer::Frequency,
                code: "nihao".to_owned(),
                text: "你好".to_owned(),
            });
            let encoded = encode_engine_request(&delete).unwrap();
            assert_eq!(decode_engine_request(&encoded).unwrap(), delete);

            let clear = EngineRequest::UserDictionaryClear(UserDictionaryClearRequest {
                scope: UserDictionaryClearScope::All,
            });
            let encoded = encode_engine_request(&clear).unwrap();
            assert_eq!(decode_engine_request(&encoded).unwrap(), clear);

            let export = EngineRequest::UserDataExport(UserDataExportRequest {
                path: r"C:\Users\example\yivacy-user-data.json".to_owned(),
            });
            let encoded = encode_engine_request(&export).unwrap();
            assert_eq!(decode_engine_request(&encoded).unwrap(), export);
            for path in [String::new(), "bad\0path".to_owned(), "x".repeat(32 * 1024 + 1)] {
                assert_eq!(
                    EngineRequest::UserDataExport(UserDataExportRequest { path }).validate(),
                    Err(ProtocolErrorCode::InvalidEngineMessage)
                );
            }

            let response = EngineResponse::UserDictionaryPage(UserDictionaryPageResponse {
                layer: UserDictionaryLayer::Permanent,
                offset: 0,
                total_count: 1,
                entries: vec![UserDictionaryEntry {
                    code: "nihao".to_owned(),
                    text: "你好".to_owned(),
                    frequency: None,
                }],
            });
            let encoded = encode_engine_response(&response).unwrap();
            assert_eq!(decode_engine_response(&encoded).unwrap(), response);
        }

        fn view() -> SessionView {
            SessionView {
                composing: true,
                preedit_utf16: "shu".encode_utf16().collect(),
                cursor_utf16: 3,
                commit_utf16: None,
                end_composition: false,
                teardown_policy: crate::engine::TeardownPolicy::CommitPreedit,
                candidates_selectable: true,
                candidate_update: CandidateUpdateKind::Replace,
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
            for request in [
                EngineRequest::Input(InputRequest { action: EngineAction::Key(KeyStrokeView::text('s')) }),
                EngineRequest::Edit(EditRequest { action: EditAction::Key(KeyStrokeView::text('s')) }),
                EngineRequest::RefreshCandidates { refresh_id: 17 },
                EngineRequest::QueryCandidates { client_id: "client".into(), refresh_id: 17 },
            ] {
                let encoded = encode_engine_request(&request).unwrap();
                assert_eq!(decode_engine_request(&encoded).unwrap(), request);
            }
            for kind in [CandidateUpdateKind::Keep, CandidateUpdateKind::Replace, CandidateUpdateKind::Append] {
                let mut state = view();
                state.candidate_update = kind;
                if kind == CandidateUpdateKind::Keep { state.candidates.clear(); }
                let response = EngineResponse::Update(UpdateResponse { view: state });
                let encoded = encode_engine_response(&response).unwrap();
                assert_eq!(decode_engine_response(&encoded).unwrap(), response);
            }
        }

        #[test]
        fn generated_label_size_uses_the_engine_frame_limit() {
            let response = EngineResponse::CandidatePage(CandidatePageResponse {
                candidates: vec![CandidateItem {
                    id: 1,
                    ordinal: 1,
                    text: "😊".to_owned(),
                    annotation: Some("label".repeat(MAX_ENGINE_FRAME_BYTES)),
                }],
            });
            assert_eq!(
                encode_engine_response(&response),
                Err(ProtocolErrorCode::RequestTooLarge)
            );
        }

        #[test]
        fn session_view_carries_teardown_policy() {
            let mut response = EngineResponse::Update(UpdateResponse { view: view() });
            let EngineResponse::Update(update) = &mut response else {
                unreachable!();
            };
            update.view.teardown_policy = crate::engine::TeardownPolicy::CancelComposition;
            let encoded = encode_engine_response(&response).unwrap();
            assert!(std::str::from_utf8(&encoded)
                .unwrap()
                .contains("\"teardown_policy\":\"cancel_composition\""));
            assert_eq!(decode_engine_response(&encoded).unwrap(), response);
        }

        #[test]
        fn key_routing_transmits_only_the_shown_candidate_identities() {
            let viewport = KeyCandidateViewport { visible_ids: vec![7, 9], selected_id: Some(9) };
            let request = EngineRequest::RouteKeyEvent(KeyRouteRequest {
                stroke: KeyStrokeView::text('s'), phase: KeyEventPhase::Down,
                context: KeyContext { input_mode: InputMode::Chinese, viewport: Some(viewport), navigation_pending: false },
            });
            let encoded = encode_engine_request(&request).unwrap();
            let value: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
            let fields = value["payload"]["context"]["viewport"].as_object().unwrap();
            assert_eq!(fields.len(), 2);
            assert_eq!(fields["visible_ids"], serde_json::json!([7, 9]));
            assert_eq!(fields["selected_id"], 9);
            assert_eq!(decode_engine_request(&encoded).unwrap(), request);
        }

        #[test]
        fn key_event_phases_and_key_state_reset_round_trip_and_validate() {
            let route = |phase| EngineRequest::RouteKeyEvent(KeyRouteRequest {
                stroke: KeyStrokeView {
                    virtual_key: 0xbc,
                    scan_code: 0x33,
                    extended: false,
                    repeat: false,
                    caps_lock: false,
                    unicode: Some('<'),
                    modifiers: KeyModifiers(KeyModifiers::SHIFT),
                },
                phase,
                context: KeyContext {
                    input_mode: InputMode::Chinese,
                    viewport: None,
                    navigation_pending: false,
                },
            });

            for phase in [KeyEventPhase::Down, KeyEventPhase::Up] {
                let request = route(phase);
                let encoded = encode_engine_request(&request).expect("key event should encode");
                let json: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
                assert_eq!(json["kind"], "route_key_event");
                assert_eq!(json["payload"]["phase"], match phase {
                    KeyEventPhase::Down => "down",
                    KeyEventPhase::Up => "up",
                });
                assert_eq!(decode_engine_request(&encoded).unwrap(), request);
                assert_eq!(request.validate(), Ok(()));
            }

            let mut invalid_release = route(KeyEventPhase::Up);
            let EngineRequest::RouteKeyEvent(route) = &mut invalid_release else {
                unreachable!();
            };
            route.stroke.virtual_key = 0;
            route.stroke.unicode = None;
            assert_eq!(
                invalid_release.validate(),
                Err(ProtocolErrorCode::InvalidEngineMessage)
            );

            let reset = EngineRequest::ResetKeyState;
            let encoded = encode_engine_request(&reset).expect("reset should encode");
            assert_eq!(String::from_utf8(encoded.clone()).unwrap(), r#"{"kind":"reset_key_state"}"#);
            assert_eq!(decode_engine_request(&encoded).unwrap(), reset);
            assert_eq!(reset.validate(), Ok(()));
        }

        #[test]
        fn runtime_settings_use_the_engine_request_response_channel() {
            let config = RuntimeConfig {
                dictionary_ids: vec!["custom-1".into()],
                learning_enabled: false,
                max_correction_edits: 2,
                log_level: "warn".into(),
                key_mappings: Vec::new(),
                extensions: yivacy_rules::ExtensionConfig::default(),
            };
            let request = EngineRequest::Apply(config.clone());
            assert_eq!(
                decode_engine_request(&encode_engine_request(&request).unwrap()).unwrap(),
                request
            );
            let response = EngineResponse::Applied;
            assert_eq!(
                decode_engine_response(&encode_engine_response(&response).unwrap()).unwrap(),
                response
            );
            let mut invalid = config;
            invalid.dictionary_ids = vec!["../outside".into()];
            assert!(encode_engine_request(&EngineRequest::Apply(invalid)).is_err());

            let mut maximum = RuntimeConfig {
                dictionary_ids: (0..65).map(|index| format!("dictionary-{index}")).collect(),
                learning_enabled: true,
                max_correction_edits: 0,
                log_level: "warn".into(),
                key_mappings: Vec::new(),
                extensions: yivacy_rules::ExtensionConfig::default(),
            };
            assert!(encode_engine_request(&EngineRequest::Apply(maximum.clone())).is_ok());
            maximum.dictionary_ids.push("dictionary-overflow".into());
            assert!(encode_engine_request(&EngineRequest::Apply(maximum)).is_err());
        }

        #[test]
        fn older_runtime_config_without_extensions_uses_extension_defaults() {
            let mut value = serde_json::to_value(RuntimeConfig {
                dictionary_ids: Vec::new(),
                learning_enabled: true,
                max_correction_edits: 0,
                log_level: "warn".into(),
                key_mappings: Vec::new(),
                extensions: yivacy_rules::ExtensionConfig::default(),
            })
            .unwrap();
            value.as_object_mut().unwrap().remove("extensions");

            let config: RuntimeConfig = serde_json::from_value(value).unwrap();
            assert_eq!(config.extensions, yivacy_rules::ExtensionConfig::default());
        }

        #[test]
        fn alternating_text_key_mappings_round_trip_and_validate() {
            let mapping = KeyMapping {
                key: KeyPattern {
                    when_composing: None,
                    virtual_key: 222,
                    scan_code: None,
                    extended: None,
                    unicode: None,
                    modifiers: KeyModifiers(KeyModifiers::SHIFT),
                    input_mode: Some(InputMode::Chinese),
                },
                trigger: KeyMappingTrigger::Tap,
                output: KeyOutput::AlternateTextAfterComposition {
                    first: "“".to_owned(),
                    second: "”".to_owned(),
                },
            };
            let encoded = serde_json::to_vec(&mapping).expect("mapping should serialize");
            let json: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
            assert_eq!(json["trigger"], "tap");
            assert_eq!(
                json["output"],
                serde_json::json!({
                    "type": "alternate_text_after_composition",
                    "first": "“",
                    "second": "”"
                })
            );
            assert_eq!(serde_json::from_slice::<KeyMapping>(&encoded).unwrap(), mapping);
            assert!(validate_key_mappings(std::slice::from_ref(&mapping)));

            let invalid = KeyMapping {
                output: KeyOutput::AlternateTextAfterComposition {
                    first: String::new(),
                    second: "”".to_owned(),
                },
                ..mapping
            };
            assert!(!validate_key_mappings(&[invalid]));
        }

        #[test]
        fn composition_conditioned_key_mappings_round_trip_and_validate_overlap() {
            let mapping = |when_composing| KeyMapping {
                key: KeyPattern {
                    virtual_key: 222,
                    scan_code: None,
                    extended: None,
                    unicode: Some('\''),
                    modifiers: KeyModifiers(0),
                    input_mode: Some(InputMode::Chinese),
                    when_composing,
                },
                trigger: KeyMappingTrigger::Down,
                output: KeyOutput::InsertCode { text: "'".to_owned() },
            };
            let mappings = vec![mapping(Some(true)), mapping(Some(false))];
            assert!(validate_key_mappings(&mappings));
            let encoded = serde_json::to_vec(&mappings).unwrap();
            assert_eq!(serde_json::from_slice::<Vec<KeyMapping>>(&encoded).unwrap(), mappings);
            let mut unspecified = serde_json::to_value(mapping(None)).unwrap();
            unspecified["key"].as_object_mut().unwrap().remove("when_composing");
            assert_eq!(serde_json::from_value::<KeyMapping>(unspecified).unwrap().key.when_composing, None);
            for condition in [Some(true), Some(false)] {
                assert!(!validate_key_mappings(&[mapping(condition), mapping(condition)]));
                assert!(!validate_key_mappings(&[mapping(None), mapping(condition)]));
            }
        }

        #[test]
        fn cursor_move_key_mappings_round_trip_and_reject_zero_delta() {
            let mapping = KeyMapping {
                key: KeyPattern {
                    when_composing: None,
                    virtual_key: 37,
                    scan_code: None,
                    extended: None,
                    unicode: None,
                    modifiers: KeyModifiers::default(),
                    input_mode: Some(InputMode::Chinese),
                },
                trigger: KeyMappingTrigger::Down,
                output: KeyOutput::MoveCursor { delta: -1 },
            };
            let encoded = serde_json::to_vec(&mapping).expect("mapping should serialize");
            let json: serde_json::Value = serde_json::from_slice(&encoded).unwrap();
            assert!(json.get("trigger").is_none());
            assert_eq!(
                json["output"],
                serde_json::json!({"type": "move_cursor", "delta": -1})
            );
            assert_eq!(serde_json::from_slice::<KeyMapping>(&encoded).unwrap(), mapping);
            assert!(validate_key_mappings(std::slice::from_ref(&mapping)));

            let invalid = KeyMapping {
                output: KeyOutput::MoveCursor { delta: 0 },
                ..mapping
            };
            assert!(!validate_key_mappings(&[invalid]));
        }

        #[test]
        fn candidate_ordinal_and_consume_mappings_round_trip_and_validate() {
            let mut mapping = KeyMapping {
                key: KeyPattern {
                    virtual_key: 0x31, scan_code: None, extended: None, unicode: None,
                    modifiers: KeyModifiers(0), input_mode: Some(InputMode::Chinese), when_composing: Some(true),
                },
                trigger: KeyMappingTrigger::Down,
                output: KeyOutput::SelectCandidateAt { ordinal: 1 },
            };
            for output in [KeyOutput::SelectCandidateAt { ordinal: 1 }, KeyOutput::Consume] {
                mapping.output = output;
                assert!(validate_key_mappings(std::slice::from_ref(&mapping)));
                let encoded = serde_json::to_vec(&mapping).unwrap();
                assert_eq!(serde_json::from_slice::<KeyMapping>(&encoded).unwrap(), mapping);
            }
            mapping.output = KeyOutput::SelectCandidateAt { ordinal: 0 };
            assert!(!validate_key_mappings(&[mapping]));
        }

        #[test]
        fn runtime_settings_validate_the_correction_limit() {
            let config = RuntimeConfig {
                dictionary_ids: Vec::new(),
                learning_enabled: true,
                max_correction_edits: 3,
                log_level: "warn".into(),
                key_mappings: Vec::new(),
                extensions: yivacy_rules::ExtensionConfig::default(),
            };
            assert!(encode_engine_request(&EngineRequest::Apply(config)).is_err());
        }

        #[test]
        fn runtime_settings_accept_debug_log_level() {
            let config = RuntimeConfig {
                dictionary_ids: Vec::new(),
                learning_enabled: true,
                max_correction_edits: 0,
                log_level: "debug".into(),
                key_mappings: Vec::new(),
                extensions: yivacy_rules::ExtensionConfig::default(),
            };
            assert!(encode_engine_request(&EngineRequest::Apply(config)).is_ok());
        }

        #[test]
        fn hello_and_status_frames_round_trip() {
            let hello = EngineRequest::Hello(HelloRequest {
                client_id: "3f9a".to_owned(),
            });
            let encoded = encode_engine_request(&hello).expect("hello should encode");
            let hello_json = String::from_utf8(encoded.clone()).unwrap();
            assert_eq!(hello_json, r#"{"kind":"hello","payload":{"client_id":"3f9a"}}"#);
            assert_eq!(decode_engine_request(&encoded).unwrap(), hello);

            let status = EngineResponse::Status(StatusResponse {
                status: EngineStatus {
                    engine_version: "0.1.0".to_owned(),
                    engine_commit: "abcdef0".to_owned(),
                    started_ms: 42,
                    learning_available: true,
                    learning_accepted: 7,
                    learning_persisted: 5,
                    learning_pending: 2,
                    pack_id: None,
                    dictionary_size: 12,
                    session_count: 1,
                    clients: vec![ClientStatus {
                        client_id: "3f9a".to_owned(),
                    }],
                },
            });
            let encoded = encode_engine_response(&status).expect("status should encode");
            let status_json = String::from_utf8(encoded.clone()).unwrap();
            assert!(status_json.contains(r#""engine_version":"0.1.0""#));
            assert!(status_json.contains(r#""engine_commit":"abcdef0""#));
            assert!(!status_json.contains("protocol_version"));
            assert!(!status_json.contains("engine_build"));
            assert!(!status_json.contains("client_build"));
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
                decode_engine_request(br#"{"kind":"route_key","payload":{}}"#),
                Err(ProtocolErrorCode::InvalidEngineMessage)
            );
            assert_eq!(
                decode_engine_request(br#"{"kind":"route_key_event","payload":{"stroke":{"virtual_key":65,"scan_code":0,"extended":false,"repeat":false,"caps_lock":false,"unicode":null,"modifiers":0},"context":{"input_mode":"chinese","viewport":null,"navigation_pending":false}}}"#),
                Err(ProtocolErrorCode::InvalidEngineMessage)
            );
            assert_eq!(
                decode_engine_request(br#"{"kind":"route_key_event","payload":{"stroke":{"virtual_key":65,"scan_code":0,"extended":false,"repeat":false,"caps_lock":false,"unicode":null,"modifiers":0},"phase":"down"}}"#),
                Err(ProtocolErrorCode::InvalidEngineMessage)
            );
            assert_eq!(
                decode_engine_request(
                    br#"{"kind":"attach","payload":{"unexpected":"value"}}"#
                ),
                Err(ProtocolErrorCode::InvalidEngineMessage)
            );
            assert_eq!(
                decode_engine_request(br#"{"kind":"apply","payload":{"unexpected":"value","dictionary_ids":[],"learning_enabled":true,"max_correction_edits":0,"log_level":"warn","key_mappings":[]}}"#),
                Err(ProtocolErrorCode::InvalidEngineMessage)
            );
            assert_eq!(
                decode_engine_response(br#"{"kind":"unknown"}"#),
                Err(ProtocolErrorCode::InvalidEngineMessage)
            );
        }

        #[test]
        fn attach_has_an_empty_payload() {
            let encoded = encode_engine_request(&EngineRequest::Attach(AttachRequest {}))
                .expect("attach should encode");
            assert_eq!(
                String::from_utf8(encoded.clone()).unwrap(),
                r#"{"kind":"attach","payload":{}}"#
            );
            assert_eq!(decode_engine_request(&encoded).unwrap(), EngineRequest::Attach(AttachRequest {}));
        }

        #[test]
        fn invalid_actions_and_view_bounds_are_rejected_but_candidate_content_is_accepted() {
            let request = EngineRequest::Input(InputRequest {
                action: EngineAction::Key(KeyStrokeView {
                    modifiers: KeyModifiers(1 << 15),
                    ..KeyStrokeView::text('s')
                }),
            });
            assert_eq!(
                request.validate(),
                Err(ProtocolErrorCode::InvalidEngineMessage)
            );

            let invalid_edit = EngineRequest::Edit(EditRequest {
                action: EditAction::Key(KeyStrokeView {
                    modifiers: KeyModifiers(1 << 15),
                    ..KeyStrokeView::text('s')
                }),
            });
            assert_eq!(
                invalid_edit.validate(),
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
            assert_eq!(invalid.validate(), Ok(()));
            let response = EngineResponse::Update(UpdateResponse { view: invalid });
            let encoded = encode_engine_response(&response).unwrap();
            assert_eq!(decode_engine_response(&encoded).unwrap(), response);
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

        #[test]
        fn response_encoders_and_decoders_agree_on_text_bounds() {
            for length in [255, 256, 257] {
                let mut view = view();
                view.preedit_utf16 = vec![b'x' as u16; length];
                view.cursor_utf16 = length as u32;
                let response = EngineResponse::Update(UpdateResponse { view });
                let raw = serde_json::to_vec(&response).unwrap();
                if length <= MAX_PREEDIT_UTF16 {
                    assert_eq!(decode_engine_response(&encode_engine_response(&response).unwrap()).unwrap(), response);
                } else {
                    assert_eq!(encode_engine_response(&response), Err(ProtocolErrorCode::InvalidEngineMessage));
                    assert_eq!(decode_engine_response(&raw), Err(ProtocolErrorCode::InvalidEngineMessage));
                }
            }
            for length in [1023, 1024, 1025] {
                let mut view = view();
                view.commit_utf16 = Some(vec![b'x' as u16; length]);
                let response = EngineResponse::Update(UpdateResponse { view });
                let raw = serde_json::to_vec(&response).unwrap();
                if length <= MAX_COMMIT_UTF16 {
                    assert_eq!(decode_engine_response(&encode_engine_response(&response).unwrap()).unwrap(), response);
                } else {
                    assert_eq!(encode_engine_response(&response), Err(ProtocolErrorCode::InvalidEngineMessage));
                    assert_eq!(decode_engine_response(&raw), Err(ProtocolErrorCode::InvalidEngineMessage));
                }
            }
        }

        #[test]
        fn engine_frame_limit_counts_the_complete_json_payload() {
            let response = |length| EngineResponse::CandidatePage(CandidatePageResponse {
                candidates: vec![CandidateItem {
                    id: 1,
                    ordinal: 1,
                    text: "x".repeat(length),
                    annotation: None,
                }],
            });
            let overhead = serde_json::to_vec(&response(0)).unwrap().len();
            for length in [MAX_ENGINE_FRAME_BYTES - 1, MAX_ENGINE_FRAME_BYTES, MAX_ENGINE_FRAME_BYTES + 1] {
                let response = response(length - overhead);
                let raw = serde_json::to_vec(&response).unwrap();
                assert_eq!(raw.len(), length);
                if length <= MAX_ENGINE_FRAME_BYTES {
                    assert_eq!(encode_engine_response(&response).unwrap(), raw);
                    assert_eq!(decode_engine_response(&raw).unwrap(), response);
                } else {
                    assert_eq!(encode_engine_response(&response), Err(ProtocolErrorCode::RequestTooLarge));
                    assert_eq!(decode_engine_response(&raw), Err(ProtocolErrorCode::RequestTooLarge));
                }
            }
        }

        #[test]
        fn refresh_requests_validate_ids_and_client_identity() {
            assert!(encode_engine_request(&EngineRequest::RefreshCandidates { refresh_id: 0 }).is_err());
            for (client_id, refresh_id) in [("../bad", 1), ("client", 0)] {
                assert!(encode_engine_request(&EngineRequest::QueryCandidates { client_id: client_id.into(), refresh_id }).is_err());
            }
        }

        #[test]
        fn candidate_page_response_is_bounded_and_round_trips() {
            let item = |id| CandidateItem {
                id,
                ordinal: id as u16,
                text: format!("词{id}"),
                annotation: None,
            };
            let response = EngineResponse::CandidatePage(CandidatePageResponse {
                candidates: (0..crate::CANDIDATES_PER_TRANSFER_PAGE as u32)
                    .map(item)
                    .collect(),
            });
            let bytes = encode_engine_response(&response).unwrap();
            assert_eq!(decode_engine_response(&bytes).unwrap(), response);

            let too_many = EngineResponse::CandidatePage(CandidatePageResponse {
                candidates: (0..=crate::CANDIDATES_PER_TRANSFER_PAGE as u32)
                    .map(item)
                    .collect(),
            });
            let bytes = serde_json::to_vec(&too_many).unwrap();
            assert_eq!(
                decode_engine_response(&bytes),
                Err(ProtocolErrorCode::InvalidEngineMessage)
            );
        }
    };
    (ui) => {
        use super::*;

        #[test]
        fn protocol_reference_examples_match_the_current_encoders() {
            use crate::engine::{decode_engine_request, decode_engine_response, encode_engine_request, encode_engine_response};
            let references: serde_json::Value = serde_json::from_str(include_str!(
                "../../../../tests/fixtures/protocol-examples.json"
            )).unwrap();
            assert_eq!(references["ui_pipe"], crate::UI_PIPE_NAME);
            assert_eq!(references["engine_pipe"], crate::engine::ENGINE_PIPE_NAME);
            for example in references["pipe_examples"].as_array().unwrap() {
                let bytes = serde_json::to_vec(&example["message"]).unwrap();
                let label = example["label"].as_str().unwrap_or("unnamed");
                let encoded = if example["channel"] == "ui" {
                    encode_ui_message(&decode_ui_message(&bytes).unwrap_or_else(|error| panic!("{label}: {error:?}"))).unwrap()
                } else if example["direction"].as_str().is_some_and(|direction| direction.starts_with("server ->")) {
                    let parsed: crate::engine::EngineResponse = serde_json::from_value(example["message"].clone()).unwrap_or_else(|error| panic!("{label} deserialize: {error}"));
                    encode_engine_response(&decode_engine_response(&bytes).unwrap_or_else(|error| panic!("{label}: {error:?}; parsed {parsed:?}"))).unwrap()
                } else {
                    encode_engine_request(&decode_engine_request(&bytes).unwrap_or_else(|error| panic!("{label}: {error:?}"))).unwrap()
                };
                assert_eq!(serde_json::from_slice::<serde_json::Value>(&encoded).unwrap(), example["message"], "{}", example["label"]);
            }
            for example in references["tauri_examples"].as_array().unwrap() {
                let name = example["name"].as_str().unwrap();
                let message = match name {
                    "candidate_content_size" => {
                        assert!(example["result"].is_boolean());
                        Some(crate::CandidateMessage::Snapshot {
                            snapshot: serde_json::from_value(example["arguments"]["snapshot"].clone()).unwrap(),
                        })
                    }
                    "candidate-intent" => Some(crate::CandidateMessage::Intent { intent: serde_json::from_value(example["payload"].clone()).unwrap() }),
                    "candidate-anchor" => Some(crate::CandidateMessage::Anchor { anchor: serde_json::from_value(example["payload"].clone()).unwrap() }),
                    "candidate-state" => Some(crate::CandidateMessage::State { state: serde_json::from_value(example["payload"].clone()).unwrap() }),
                    "candidate-snapshot" => Some(crate::CandidateMessage::Snapshot { snapshot: serde_json::from_value(example["payload"].clone()).unwrap() }),
                    "candidate_viewport" => Some(crate::CandidateMessage::Viewport { viewport: serde_json::from_value(example["arguments"]["viewport"].clone()).unwrap() }),
                    _ => None,
                };
                if let Some(message) = message { message.validate().unwrap_or_else(|error| panic!("{}: {error:?}", example["name"])); }
            }
        }

        #[test]
        fn ui_hello_round_trips_without_protocol_version() {
            let message = UiMessage::Hello { client_id: "settings-ui".to_owned() };
            let bytes = encode_ui_message(&message).unwrap();
            assert_eq!(decode_ui_message(&bytes).unwrap(), message);
            assert_eq!(
                String::from_utf8(bytes).unwrap(),
                r#"{"channel":"hello","payload":{"client_id":"settings-ui"}}"#
            );
        }
    };
}
