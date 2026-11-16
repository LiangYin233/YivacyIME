macro_rules! yivacy_tests {
    (candidate) => {
        use super::*;
        use yivacy_rules::CandidateNav;

        #[test]
        fn candidate_navigation_fixture_and_transfer_paging_round_trip() {
            let raw = include_str!("../../../../tests/fixtures/candidate-navigation.json");
            let doc: serde_json::Value = serde_json::from_str(raw).unwrap();

            let snapshot: CandidateSnapshot =
                serde_json::from_value(doc["snapshot"].clone()).unwrap();
            let snap_msg = UiMessage::Candidate(CandidateMessage::Snapshot {
                snapshot: snapshot.clone(),
            });
            let encoded = encode_ui_message(&snap_msg).unwrap();
            assert_eq!(decode_ui_message(&encoded).unwrap(), snap_msg);

            let initial: CandidateViewport =
                serde_json::from_value(doc["initial"].clone()).unwrap();
            initial.validate().unwrap();

            for step in doc["steps"].as_array().unwrap() {
                let intent: CandidateIntent =
                    serde_json::from_value(step["intent"].clone()).unwrap();
                let expected: CandidateViewport =
                    serde_json::from_value(step["expected"].clone()).unwrap();
                let intent_msg = UiMessage::Candidate(CandidateMessage::Intent { intent });
                let vp_msg = UiMessage::Candidate(CandidateMessage::Viewport {
                    viewport: expected,
                });
                assert_eq!(
                    decode_ui_message(&encode_ui_message(&intent_msg).unwrap()).unwrap(),
                    intent_msg
                );
                assert_eq!(
                    decode_ui_message(&encode_ui_message(&vp_msg).unwrap()).unwrap(),
                    vp_msg
                );
            }

            // Splits > CANDIDATES_PER_TRANSFER_PAGE into Snapshot + CandidatePage batches.
            let oversized = CandidateSnapshot {
                candidates: (1..=(CANDIDATES_PER_TRANSFER_PAGE as u32 + 3))
                    .map(|id| CandidateItem {
                        id,
                        text: format!("候{id}"),
                        annotation: None,
                    })
                    .collect(),
                ..snapshot
            };
            let frames = oversized.into_messages();
            assert_eq!(frames.len(), 2);
            assert!(matches!(
                &frames[0],
                CandidateMessage::Snapshot { snapshot }
                    if snapshot.candidates.len() == CANDIDATES_PER_TRANSFER_PAGE
            ));
            assert!(matches!(
                &frames[1],
                CandidateMessage::CandidatePage { candidates } if candidates.len() == 3
            ));
        }

        #[test]
        fn candidate_validation_rejects_bad_viewports_batches_identifiers_and_oversize_frames() {
            let bad_selected = CandidateViewport {
                page_starts: vec![0, 2],
                navigation_id: 1,
                page_index: 0,
                visible_ids: vec![101, 102],
                selected_id: Some(999),
            };
            assert_eq!(
                bad_selected.validate().unwrap_err(),
                ProtocolErrorCode::InvalidCandidateViewport
            );

            let bad_starts = CandidateViewport {
                page_starts: vec![1, 2],
                navigation_id: 1,
                page_index: 0,
                visible_ids: vec![101],
                selected_id: Some(101),
            };
            assert_eq!(
                bad_starts.validate().unwrap_err(),
                ProtocolErrorCode::InvalidCandidateViewport
            );

            let empty_page = UiMessage::Candidate(CandidateMessage::CandidatePage {
                candidates: Vec::new(),
            });
            assert_eq!(
                encode_ui_message(&empty_page).unwrap_err(),
                ProtocolErrorCode::InvalidCandidateMessage
            );

            let zero_nav = UiMessage::Candidate(CandidateMessage::Intent {
                intent: CandidateIntent::new(0, CandidateNav::Move { delta: 1 }),
            });
            assert_eq!(
                encode_ui_message(&zero_nav).unwrap_err(),
                ProtocolErrorCode::InvalidCandidateMessage
            );

            let bad_hello = UiMessage::Hello {
                client_id: "../bad".into(),
            };
            assert_eq!(
                encode_ui_message(&bad_hello).unwrap_err(),
                ProtocolErrorCode::InvalidRequest
            );

            let huge = vec![b' '; crate::MAX_REQUEST_BYTES + 1];
            assert_eq!(
                decode_ui_message(&huge).unwrap_err(),
                ProtocolErrorCode::RequestTooLarge
            );
        }
    };
    (engine) => {
        use super::*;
        use crate::candidate::{decode_ui_message, encode_ui_message, CANDIDATES_PER_TRANSFER_PAGE, UI_PIPE_NAME};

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
                    "ui" => {
                        let ui = decode_ui_message(&bytes).unwrap();
                        let reencoded = encode_ui_message(&ui).unwrap();
                        assert_eq!(decode_ui_message(&reencoded).unwrap(), ui);
                        checked += 1;
                    }
                    other => panic!("unexpected channel {other} in protocol-examples.json"),
                }
            }
            assert!(checked >= 20, "expected >= 20 validated protocol examples, got {checked}");
        }

        #[test]
        fn engine_message_validation_enforces_bounds_and_rejects_malformed_frames() {
            let valid_view = SessionView {
                composing: true,
                preedit_utf16: vec![b'n' as u16, b'i' as u16],
                cursor_utf16: 2,
                commit_utf16: None,
                end_composition: false,
                teardown_policy: yivacy_rules::TeardownPolicy::CommitPreedit,
                candidates_selectable: true,
                candidate_update: CandidateUpdateKind::Replace,
                candidates: vec![crate::CandidateItem {
                    id: 1,
                    text: "你".into(),
                    annotation: None,
                }],
            };
            valid_view.validate().unwrap();

            let bad_cursor = SessionView {
                cursor_utf16: 3,
                ..valid_view.clone()
            };
            assert_eq!(
                bad_cursor.validate().unwrap_err(),
                ProtocolErrorCode::InvalidEngineMessage
            );

            let too_long_preedit = SessionView {
                preedit_utf16: vec![b'a' as u16; MAX_PREEDIT_UTF16 + 1],
                cursor_utf16: 0,
                ..valid_view.clone()
            };
            assert_eq!(
                too_long_preedit.validate().unwrap_err(),
                ProtocolErrorCode::InvalidEngineMessage
            );

            let preview_with_commit = EngineResponse::CandidatePreview(UpdateResponse {
                view: SessionView {
                    commit_utf16: Some(vec![b'x' as u16]),
                    ..valid_view.clone()
                },
            });
            assert_eq!(
                encode_engine_response(&preview_with_commit).unwrap_err(),
                ProtocolErrorCode::InvalidEngineMessage
            );

            let empty_page = EngineResponse::CandidatePage(CandidatePageResponse {
                candidates: Vec::new(),
            });
            assert_eq!(
                empty_page.validate().unwrap_err(),
                ProtocolErrorCode::InvalidEngineMessage
            );

            let oversized_page = EngineResponse::CandidatePage(CandidatePageResponse {
                candidates: (0..=CANDIDATES_PER_TRANSFER_PAGE as u32)
                    .map(|id| crate::CandidateItem {
                        id,
                        text: "x".into(),
                        annotation: None,
                    })
                    .collect(),
            });
            assert_eq!(
                oversized_page.validate().unwrap_err(),
                ProtocolErrorCode::InvalidEngineMessage
            );

            let zero_nav_decision = EngineResponse::KeyDecision(KeyDecisionResponse {
                disposition: KeyDisposition::Consume,
                effect: Some(KeyEffect::Navigate {
                    nav: crate::CandidateNav::Move { delta: 0 },
                }),
                view: None,
            });
            assert_eq!(
                zero_nav_decision.validate().unwrap_err(),
                ProtocolErrorCode::InvalidEngineMessage
            );

            assert_eq!(
                decode_engine_request(b"{\"kind\":\"unknown\"}").unwrap_err(),
                ProtocolErrorCode::InvalidEngineMessage
            );
            assert_eq!(
                decode_engine_request(&vec![b' '; crate::MAX_REQUEST_BYTES + 1]).unwrap_err(),
                ProtocolErrorCode::RequestTooLarge
            );
            assert!(!crate::validate_identifier("UPPER"));
            assert!(!validate_client_id(""));
            assert!(!validate_client_id("bad/id"));
            assert!(!validate_client_id(&"a".repeat(MAX_CLIENT_ID_BYTES + 1)));
            assert!(validate_client_id("tsf-2A_1"));
        }
    };
}
