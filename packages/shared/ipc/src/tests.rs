macro_rules! yivacy_tests {
    (candidate) => {
        use super::*;
        use crate::engine::{
            decode_engine_response_frame, encode_framed_engine_response_into,
            encode_ui_push_frames_into,
            EngineResponse,
        };

        #[test]
        fn viewport_validates_pages_and_resolves_absolute_selection() {
            let mut viewport = CandidateViewport {
                page_starts: vec![0, 7],
                navigation_id: 0,
                page_index: 1,
                generation: 3,
                selected_index: Some(2),
            };
            assert_eq!(viewport.resolve(10), Some((1, Some(9))));
            assert_eq!(viewport.resolve(9), None);
            assert_eq!(viewport.resolve(0), None);

            viewport.selected_index = None;
            assert_eq!(viewport.resolve(10), Some((1, None)));
            viewport.page_index = 2;
            assert_eq!(viewport.resolve(10), None);

            viewport.page_index = 0;
            for invalid in [vec![], vec![1], vec![0, 0], vec![0, 12], vec![0, 65]] {
                viewport.page_starts = invalid;
                assert_eq!(viewport.resolve(10), None);
            }
            assert_eq!(viewport.resolve(70), None);
        }

        #[test]
        fn candidate_navigation_fixture_round_trips() {
            let raw = include_str!("../../../../tests/fixtures/candidate-navigation.json");
            let doc: serde_json::Value = serde_json::from_str(raw).unwrap();

            let snapshot: CandidateSnapshot =
                serde_json::from_value(doc["snapshot"].clone()).unwrap();
            let snap_push = UiPush::Snapshot(snapshot.clone());
            let mut framed = Vec::new();
            encode_framed_engine_response_into(0, &EngineResponse::UiPush(snap_push), &mut framed)
                .unwrap();
            let (request_id, response) =
                decode_engine_response_frame(&framed[crate::FRAME_HEADER_BYTES..]).unwrap();
            assert_eq!(request_id, 0);
            assert!(matches!(
                response,
                EngineResponse::UiPush(UiPush::Snapshot(ref s)) if s == &snapshot
            ));

            let initial: CandidateViewport =
                serde_json::from_value(doc["initial"].clone()).unwrap();
            let encoded_vp =
                crate::codec::encode_payload_bytes(&crate::engine::EngineRequest::UiViewport(
                    initial.clone(),
                ))
                .unwrap();
            assert_eq!(
                crate::codec::decode_payload_bytes::<crate::engine::EngineRequest>(&encoded_vp)
                    .unwrap(),
                crate::engine::EngineRequest::UiViewport(initial)
            );
        }

        #[test]
        fn borrowed_ui_push_snapshot_and_append_match_owned_encoding() {
            let candidates = vec![
                CandidateItem {
                    id: 1,
                    text: "甲".into(),
                    tags: Vec::new(),
                    annotation: None,
                    actionable: true,
                    pinned: false,
                },
                CandidateItem {
                    id: 2,
                    text: "乙".into(),
                    tags: vec![CandidateTag::Onnx, CandidateTag::User],
                    annotation: Some("user".into()),
                    actionable: false,
                    pinned: true,
                },
            ];
            let anchor = ScreenRect {
                left: 1,
                top: 2,
                right: 3,
                bottom: 4,
            };
            let full = CandidateSnapshot {
                revision: 9,
                generation: 4,
                selected_id: Some(2),
                visible: true,
                selectable: true,
                anchor,
                candidates: candidates.clone(),
            };
            let mut framed_owned = Vec::new();
            encode_framed_engine_response_into(
                0,
                &EngineResponse::UiPush(UiPush::Snapshot(full.clone())),
                &mut framed_owned,
            )
            .unwrap();
            let mut framed_borrowed = Vec::new();
            let borrowed = full.with_candidates(candidates.as_slice());
            encode_ui_push_frames_into(&UiPush::Snapshot(borrowed), &mut framed_borrowed).unwrap();
            assert_eq!(framed_owned, framed_borrowed);
            let shared = full.with_candidates(std::sync::Arc::<[CandidateItem]>::from(candidates.as_slice()));
            let mut framed_shared = Vec::new();
            encode_ui_push_frames_into(&UiPush::Snapshot(shared), &mut framed_shared).unwrap();
            assert_eq!(framed_owned, framed_shared);

            let mut append_owned = Vec::new();
            encode_framed_engine_response_into(
                0,
                &EngineResponse::UiPush(UiPush::Append {
                    candidates: candidates.clone(),
                }),
                &mut append_owned,
            )
            .unwrap();
            let mut append_borrowed = Vec::new();
            encode_ui_push_frames_into(
                &UiPush::Append { candidates: candidates.as_slice() },
                &mut append_borrowed,
            ).unwrap();
            assert_eq!(append_owned, append_borrowed);
        }
    };
    (engine) => {
        use super::*;

        #[test]
        fn shared_pages_keep_legacy_messagepack_frames() {
            #[derive(Serialize)]
            struct LegacyPage<T> {
                total_count: u64,
                entries: Vec<T>,
            }

            #[derive(Serialize)]
            #[serde(tag = "kind", content = "payload", rename_all = "snake_case")]
            #[allow(clippy::enum_variant_names)]
            enum LegacyResponse {
                UserDictionaryPage(LegacyPage<UserDictionaryRow>),
                CandidateOverridePage(LegacyPage<CandidateOverrideRow>),
                UserContextBigramPage(LegacyPage<UserContextBigramRow>),
            }

            let dictionary = UserDictionaryRow {
                code: "ni".into(),
                text: "you".into(),
                frequency: Some(7),
                probation: true,
            };
            let candidate_override = CandidateOverrideRow {
                code: "ni".into(),
                text: "you".into(),
                kind: CandidateOverrideKind::Blocked,
                weight: 0,
            };
            let empty = yivacy_rules::UserContextBigramPage::default();
            assert_eq!(empty.total_count, 0);
            assert!(empty.entries.is_empty());

            for (legacy, shared) in [
                (
                    LegacyResponse::UserDictionaryPage(LegacyPage {
                        total_count: 12,
                        entries: vec![dictionary.clone()],
                    }),
                    EngineResponse::UserDictionaryPage(yivacy_rules::UserDictionaryPage {
                        total_count: 12,
                        entries: vec![dictionary],
                    }),
                ),
                (
                    LegacyResponse::CandidateOverridePage(LegacyPage {
                        total_count: 4,
                        entries: vec![candidate_override.clone()],
                    }),
                    EngineResponse::CandidateOverridePage(yivacy_rules::CandidateOverridePage {
                        total_count: 4,
                        entries: vec![candidate_override],
                    }),
                ),
                (
                    LegacyResponse::UserContextBigramPage(LegacyPage {
                        total_count: 5,
                        entries: Vec::new(),
                    }),
                    EngineResponse::UserContextBigramPage(yivacy_rules::UserContextBigramPage {
                        total_count: 5,
                        entries: empty.entries,
                    }),
                ),
            ] {
                let legacy = rmp_serde::to_vec_named(&(1u64, legacy)).unwrap();
                let mut framed = Vec::new();
                encode_framed_engine_response_into(1, &shared, &mut framed).unwrap();
                assert_eq!(&framed[crate::FRAME_HEADER_BYTES..], legacy);
                assert_eq!(decode_engine_response_frame(&legacy).unwrap(), (1, shared));
            }
        }

        #[test]
        fn route_key_host_context_round_trips_without_entering_debug_output() {
            let mut route = KeyRouteRequest {
                stroke: KeyStroke::default(),
                phase: KeyEventPhase::Down,
                context: KeyRoutingContext::default(),
                left_context: None,
            };
            assert!(serde_json::to_value(&route)
                .unwrap()
                .get("left_context")
                .is_none());
            for left_context in [None, Some(String::new()), Some("private prefix".into())] {
                route.left_context = left_context;
                let request = EngineRequest::RouteKeyEvent(route.clone());
                let encoded = encode_engine_request(&request).unwrap();
                assert_eq!(decode_engine_request(&encoded).unwrap(), request);
                assert!(!format!("{request:?}").contains("private prefix"));
            }
        }

        #[test]
        fn protocol_examples_fixture_round_trips_all_pipe_frames() {
            let raw = include_str!("../../../../tests/fixtures/protocol-examples.json");
            let doc: serde_json::Value = serde_json::from_str(raw).unwrap();
            assert_eq!(doc["engine_pipe"].as_str().unwrap(), ENGINE_PIPE_NAME);

            let mut checked = 0usize;
            for entry in doc["pipe_examples"].as_array().unwrap() {
                let channel = entry["channel"].as_str().unwrap();
                assert_eq!(channel, "engine");
                let direction = entry["direction"].as_str().unwrap();
                let value = entry["message"].clone();
                if direction.ends_with("-> server") {
                    let req: EngineRequest = serde_json::from_value(value).unwrap();
                    let encoded = encode_engine_request(&req).unwrap();
                    assert_eq!(decode_engine_request(&encoded).unwrap(), req);
                    let mut framed = Vec::new();
                    encode_framed_engine_request_into(42, &req, &mut framed).unwrap();
                    assert_eq!(
                        decode_engine_request_frame(&framed[crate::FRAME_HEADER_BYTES..]).unwrap(),
                        (42, req)
                    );
                    checked += 1;
                } else {
                    let resp: EngineResponse = serde_json::from_value(value).unwrap();
                    let encoded = encode_engine_response(&resp).unwrap();
                    assert_eq!(decode_engine_response(&encoded).unwrap(), resp);
                    let mut framed = Vec::new();
                    encode_framed_engine_response_into(42, &resp, &mut framed).unwrap();
                    assert_eq!(
                        decode_engine_response_frame(&framed[crate::FRAME_HEADER_BYTES..]).unwrap(),
                        (42, resp)
                    );
                    checked += 1;
                }
            }
            assert!(
                checked >= 25,
                "expected >= 25 round-tripped protocol examples, got {checked}"
            );
        }

        #[test]
        fn engine_frames_round_trip_and_reject_malformed_or_oversize_payloads() {
            let edit = TextEdit {
                composing: true,
                preedit: "ni".into(),
                cursor_utf16: 2,
                commit: None,
                end_composition: false,
                teardown_policy: yivacy_rules::TeardownPolicy::CommitPreedit,
            };
            let response = EngineResponse::Update(edit.clone());
            let bytes = encode_engine_response(&response).unwrap();
            assert_eq!(decode_engine_response(&bytes).unwrap(), response);

            let mut framed = Vec::new();
            encode_framed_engine_response_into(7, &response, &mut framed).unwrap();
            let len = u32::from_be_bytes(framed[..crate::FRAME_HEADER_BYTES].try_into().unwrap())
                as usize;
            let (request_id, decoded_response) =
                decode_engine_response_frame(&framed[crate::FRAME_HEADER_BYTES..]).unwrap();
            assert_eq!(request_id, 7);
            assert_eq!(decoded_response, response);
            assert_eq!(len, framed.len() - crate::FRAME_HEADER_BYTES);

            let tap_decision = EngineResponse::KeyDecision(KeyDecisionResponse {
                disposition: KeyDisposition::PassThrough,
                effect: None,
                edit: Some(edit),
                awaits_release: true,
                guide_triggered: true,
            });
            let tap_bytes = encode_engine_response(&tap_decision).unwrap();
            assert_eq!(decode_engine_response(&tap_bytes).unwrap(), tap_decision);

            let hello_response = EngineResponse::Hello(EngineHello {
                debug_logging: true,
                needs_dictionary_guide: true,
                key_preflight: vec![KeyPreflightRule {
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
                }],
            });
            let hello_bytes = encode_engine_response(&hello_response).unwrap();
            assert_eq!(decode_engine_response(&hello_bytes).unwrap(), hello_response);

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
            assert_eq!(
                decode_engine_request(&[0xa2, 0xff, 0xfe]).unwrap_err(),
                ProtocolErrorCode::InvalidPayload
            );
            assert_eq!(
                decode_engine_request(&[0xaa, b'a', b'b']).unwrap_err(),
                ProtocolErrorCode::InvalidPayload
            );
            let mut deep = vec![0x91; 40];
            deep.push(0x00);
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

        #[test]
        fn candidate_action_and_override_management_frames_round_trip() {
            for action in [
                CandidateAction::Block,
                CandidateAction::Pin,
                CandidateAction::DeleteUserEntry,
                CandidateAction::AdjustCount { delta: -1 },
            ] {
                let request = EngineRequest::UiCandidateAction(CandidateActionRequest {
                    candidate_id: 7,
                    snapshot_revision: 3,
                    action,
                });
                let bytes = encode_engine_request(&request).unwrap();
                assert_eq!(decode_engine_request(&bytes).unwrap(), request);
                let mut framed = Vec::new();
                encode_framed_engine_request_into(0, &request, &mut framed).unwrap();
                assert_eq!(
                    decode_engine_request_frame(&framed[crate::FRAME_HEADER_BYTES..]).unwrap(),
                    (0, request)
                );
            }

            let page_request = EngineRequest::CandidateOverridePage {
                offset: 8,
                page_size: 4,
            };
            let bytes = encode_engine_request(&page_request).unwrap();
            assert_eq!(decode_engine_request(&bytes).unwrap(), page_request);

            let clear = EngineRequest::CandidateOverrideClear {
                code: "nihao".into(),
                text: "你好".into(),
            };
            let bytes = encode_engine_request(&clear).unwrap();
            assert_eq!(decode_engine_request(&bytes).unwrap(), clear);

            let clear_all = EngineRequest::CandidateOverrideClearAll;
            let bytes = encode_engine_request(&clear_all).unwrap();
            assert_eq!(decode_engine_request(&bytes).unwrap(), clear_all);

            let response = EngineResponse::CandidateOverridePage(CandidateOverridePageResponse {
                total_count: 2,
                entries: vec![
                    CandidateOverrideRow {
                        code: "nihao".into(),
                        text: "你好".into(),
                        kind: CandidateOverrideKind::Pinned,
                        weight: 0,
                    },
                    CandidateOverrideRow {
                        code: "zhongguo".into(),
                        text: "中国".into(),
                        kind: CandidateOverrideKind::Blocked,
                        weight: 0,
                    },
                ],
            });
            let bytes = encode_engine_response(&response).unwrap();
            assert_eq!(decode_engine_response(&bytes).unwrap(), response);
        }
    };
}
