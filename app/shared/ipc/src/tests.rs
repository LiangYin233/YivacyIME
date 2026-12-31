macro_rules! yivacy_tests {
    (candidate) => {
        use super::*;
        use crate::engine::{
            decode_engine_response_frame, encode_framed_engine_response_into,
            encode_ui_push_frames_into, EngineResponse,
        };
        use serde::Serialize;
        use std::sync::Arc;

        fn candidate(id: u32) -> CandidateItem {
            CandidateItem {
                id,
                text: format!("候{id}"),
                tags: if id == 2 {
                    vec![CandidateTag::Onnx, CandidateTag::User]
                } else {
                    Vec::new()
                },
                annotation: (id == 2).then(|| "user".into()),
                actionable: id != 2,
                pinned: id == 2,
            }
        }

        fn snapshot(candidates: Vec<CandidateItem>, visible: bool) -> CandidateSnapshot {
            CandidateSnapshot {
                revision: 9,
                generation: 4,
                selected_id: Some(2),
                visible,
                selectable: true,
                anchor: ScreenRect {
                    left: 1,
                    top: 2,
                    right: 3,
                    bottom: 4,
                },
                candidates,
            }
        }

        fn encode_push<C: AsRef<[CandidateItem]> + Serialize>(push: &UiPush<C>) -> Vec<u8> {
            let mut frame = Vec::new();
            encode_ui_push_frames_into(push, &mut frame).unwrap();
            frame
        }

        fn decode_frames(mut bytes: &[u8]) -> Vec<(u64, EngineResponse)> {
            let mut frames = Vec::new();
            while !bytes.is_empty() {
                let len = u32::from_be_bytes(
                    bytes[..crate::FRAME_HEADER_BYTES].try_into().unwrap(),
                ) as usize;
                let end = crate::FRAME_HEADER_BYTES + len;
                frames.push(
                    decode_engine_response_frame(&bytes[crate::FRAME_HEADER_BYTES..end]).unwrap(),
                );
                bytes = &bytes[end..];
            }
            frames
        }

        #[test]
        fn viewport_validation_and_candidate_navigation_fixture_round_trip() {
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

            let raw = include_str!("../../../../tests/fixtures/candidate-navigation.json");
            let doc: serde_json::Value = serde_json::from_str(raw).unwrap();
            let snapshot: CandidateSnapshot =
                serde_json::from_value(doc["snapshot"].clone()).unwrap();
            let mut framed = Vec::new();
            encode_framed_engine_response_into(
                0,
                &EngineResponse::UiPush(UiPush::Snapshot(snapshot.clone())),
                &mut framed,
            )
            .unwrap();
            let (request_id, response) =
                decode_engine_response_frame(&framed[crate::FRAME_HEADER_BYTES..]).unwrap();
            assert_eq!(request_id, 0);
            assert!(matches!(
                response,
                EngineResponse::UiPush(UiPush::Snapshot(ref s)) if s == &snapshot
            ));
        }

        #[test]
        fn ui_push_encoding_matches_owned_frames_and_shards_large_batches() {
            let page = CANDIDATES_PER_TRANSFER_PAGE;
            let candidates: Vec<CandidateItem> = (1..=page * 2 + 2)
                .map(|id| candidate(id as u32))
                .collect();
            let full = snapshot(candidates.clone(), true);

            let frames = decode_frames(&encode_push(&UiPush::Snapshot(full.clone())));
            assert_eq!(frames.len(), 2);
            assert!(matches!(
                &frames[0],
                (0, EngineResponse::UiPush(UiPush::Snapshot(s)))
                    if s.visible && s.candidates.len() == page && s.candidates[0].id == 1
            ));
            assert!(matches!(
                &frames[1],
                (0, EngineResponse::UiPush(UiPush::Append { candidates }))
                    if candidates.len() == page + 2
            ));

            // An exact page, a hidden oversized snapshot, and an append stay single frames.
            let exact = snapshot(candidates[..page].to_vec(), true);
            let hidden = snapshot(candidates.clone(), false);
            for push in [
                UiPush::Snapshot(exact),
                UiPush::Snapshot(hidden),
                UiPush::Append {
                    candidates: candidates.clone(),
                },
            ] {
                let mut owned = Vec::new();
                encode_framed_engine_response_into(
                    0,
                    &EngineResponse::UiPush(push.clone()),
                    &mut owned,
                )
                .unwrap();
                let borrowed = match &push {
                    UiPush::Snapshot(s) => encode_push(&UiPush::Snapshot(
                        s.with_candidates(s.candidates.as_slice()),
                    )),
                    UiPush::Append { candidates } => {
                        encode_push(&UiPush::Append {
                            candidates: candidates.as_slice(),
                        })
                    }
                    _ => unreachable!(),
                };
                assert_eq!(borrowed, owned, "{push:?}");
                assert_eq!(decode_frames(&borrowed).len(), 1);
            }

            // A shared Arc slice shards like the owned candidate list.
            let shared = full.with_candidates(Arc::<[CandidateItem]>::from(candidates.as_slice()));
            assert_eq!(
                encode_push(&UiPush::Snapshot(shared)),
                encode_push(&UiPush::Snapshot(full))
            );
        }
    };
    (engine) => {
        use super::*;

        #[test]
        fn page_responses_match_messagepack_fixtures() {
            let frames: &[&[u8]] = &[
                b"\x92\x01\x82\xa4kind\xa9user_data\xa7payload\x82\xa4kind\xa7entries\xa4data\x82\xabtotal_count\x0c\xa7entries\x91\x84\xa4code\xa2ni\xa4text\xa3you\xa9frequency\x07\xa9probation\xc3",
                b"\x92\x01\x82\xa4kind\xa9user_data\xa7payload\x82\xa4kind\xa9overrides\xa4data\x82\xabtotal_count\x04\xa7entries\x91\x84\xa4code\xa2ni\xa4text\xa3you\xa4kind\xa7blocked\xa6weight\x00",
                b"\x92\x01\x82\xa4kind\xa9user_data\xa7payload\x82\xa4kind\xa7bigrams\xa4data\x82\xabtotal_count\x05\xa7entries\x90",
            ];
            for &frame in frames {
                let (id, response) = decode_engine_response_frame(frame).unwrap();
                let mut encoded = Vec::new();
                encode_framed_engine_response_into(id, &response, &mut encoded).unwrap();
                assert_eq!(&encoded[crate::FRAME_HEADER_BYTES..], frame);
            }
        }

        #[test]
        fn route_key_host_context_round_trips_without_entering_debug_output() {
            let mut route = KeyRouteRequest {
                stroke: KeyStroke::default(),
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
                assert_eq!(entry["channel"].as_str().unwrap(), "engine");
                let value = entry["message"].clone();
                if entry["direction"].as_str().unwrap().ends_with("-> server") {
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
        fn engine_frames_round_trip_extra_variants_and_reject_malformed_payloads() {
            fn round_trip(response: EngineResponse) {
                let bytes = encode_engine_response(&response).unwrap();
                assert_eq!(decode_engine_response(&bytes).unwrap(), response);
                let mut framed = Vec::new();
                encode_framed_engine_response_into(5, &response, &mut framed).unwrap();
                assert_eq!(
                    decode_engine_response_frame(&framed[crate::FRAME_HEADER_BYTES..]).unwrap(),
                    (5, response)
                );
            }

            let edit = TextEdit {
                composing: true,
                preedit: "ni".into(),
                cursor_utf16: 2,
                commit: None,
                end_composition: false,
                teardown_policy: yivacy_types::TeardownPolicy::CommitPreedit,
            };

            round_trip(EngineResponse::KeyDecision(KeyDecisionResponse {
                disposition: KeyDisposition::PassThrough,
                effect: None,
                edit: Some(edit),
                guide_triggered: true,
            }));
            round_trip(EngineResponse::Hello(EngineHello {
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
            }));

            let mut trailing = encode_engine_request(&EngineRequest::Status).unwrap();
            trailing.push(0);
            let mut deep = vec![0x91; 40];
            deep.push(0x00);
            for bytes in [
                vec![0xff],
                trailing,
                vec![0xa2, 0xff, 0xfe],
                vec![0xaa, b'a', b'b'],
                deep,
            ] {
                assert_eq!(
                    decode_engine_request(&bytes).unwrap_err(),
                    ProtocolErrorCode::InvalidPayload,
                    "accepted malformed request bytes: {bytes:?}"
                );
            }
            assert_eq!(
                decode_engine_request(&vec![0u8; crate::MAX_REQUEST_BYTES + 1]).unwrap_err(),
                ProtocolErrorCode::RequestTooLarge
            );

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
                let mut framed = Vec::new();
                encode_framed_engine_request_into(0, &request, &mut framed).unwrap();
                assert_eq!(
                    decode_engine_request_frame(&framed[crate::FRAME_HEADER_BYTES..]).unwrap(),
                    (0, request)
                );
            }
            for request in [
                EngineRequest::UserData(UserDataRequest::ListOverrides {
                    offset: 8,
                    page_size: 4,
                }),
                EngineRequest::UserData(UserDataRequest::ClearOverride {
                    code: "nihao".into(),
                    text: "你好".into(),
                }),
                EngineRequest::UserData(UserDataRequest::ClearOverrides),
                EngineRequest::ReloadUiPreferences,
            ] {
                let bytes = encode_engine_request(&request).unwrap();
                assert_eq!(decode_engine_request(&bytes).unwrap(), request);
            }
            let response = EngineResponse::UserData(UserDataResponse::Overrides(
                CandidateOverridePageResponse {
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
                },
            ));
            let bytes = encode_engine_response(&response).unwrap();
            assert_eq!(decode_engine_response(&bytes).unwrap(), response);
        }
    };
    (key_mapping) => {
        use super::*;

        #[test]
        fn key_patterns_match_modifiers_and_navigation_requires_nonzero_delta() {
            for (generic, side, scan_code, extended) in [
                (VK_SHIFT, VK_LSHIFT, SC_LSHIFT, false),
                (VK_SHIFT, VK_RSHIFT, SC_RSHIFT, false),
                (VK_CONTROL, VK_LCONTROL, SC_CONTROL, false),
                (VK_CONTROL, VK_RCONTROL, SC_CONTROL, true),
                (VK_MENU, VK_LMENU, SC_ALT, false),
                (VK_MENU, VK_RMENU, SC_ALT, true),
            ] {
                assert!(virtual_key_matches(side, generic, scan_code, extended));
                assert!(virtual_key_matches(generic, side, scan_code, extended));
                assert!(!virtual_key_matches(side, generic, scan_code, !extended));
                assert!(!virtual_key_matches(side, generic, scan_code ^ 1, extended));
            }

            assert!(CandidateNav::Move { delta: 1 }.is_valid());
            assert!(CandidateNav::Page { delta: -1 }.is_valid());
            assert!(!CandidateNav::Move { delta: 0 }.is_valid());
            assert!(!CandidateNav::Page { delta: 0 }.is_valid());

            let pattern = KeyPattern {
                virtual_key: VK_A,
                scan_code: None,
                extended: None,
                unicode: Some('a'),
                modifiers: KeyModifiers(0),
                input_mode: Some(InputMode::Chinese),
                when_composing: Some(false),
            };
            let stroke = KeyStroke {
                virtual_key: VK_A,
                scan_code: 0x1e,
                unicode: Some('a'),
                modifiers: KeyModifiers(0),
                ..KeyStroke::default()
            };
            assert!(pattern.matches(stroke, InputMode::Chinese, false));
            assert!(!pattern.matches(stroke, InputMode::English, false));
            assert!(!pattern.matches(stroke, InputMode::Chinese, true));
            assert!(!pattern.matches(KeyStroke { unicode: Some('A'), ..stroke }, InputMode::Chinese, false));
        }

        #[test]
        fn preflight_rule_classifies_tap_toggle_as_non_consuming() {
            let key = KeyPattern {
                virtual_key: VK_A,
                scan_code: None,
                extended: None,
                unicode: None,
                modifiers: KeyModifiers(0),
                input_mode: None,
                when_composing: None,
            };
            let toggle_rule = KeyMapping {
                key,
                output: KeyOutput::TapToggle,
            }
            .preflight_rule();
            assert_eq!(toggle_rule.consume, KeyPreflightConsume::TapToggle);
            assert!(!toggle_rule.consume.consumes(false) && !toggle_rule.consume.consumes(true));
        }
    };
}
