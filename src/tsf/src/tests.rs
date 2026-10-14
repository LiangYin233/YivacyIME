macro_rules! yivacy_tests {
    (data) => {
        use super::ensure_layout;
        use std::time::{SystemTime, UNIX_EPOCH};

        fn temporary_data_root() -> std::path::PathBuf {
            std::env::temp_dir().join(format!(
                "yivacy-tsf-data-test-{}-{}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ))
        }

        #[test]
        fn layout_creates_data_directories_without_config_or_runtime() {
            let root = temporary_data_root();
            ensure_layout(&root).unwrap();

            for name in ["profiles", "dictionaries", "logs", "tmp"] {
                assert!(root.join(name).is_dir());
            }
            assert!(!root.join("runtime").exists());
            assert!(!root.join("config").exists());

            std::fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn layout_leaves_existing_legacy_directories_untouched() {
            let root = temporary_data_root();
            let legacy_config = root.join("runtime").join("desired.json");
            std::fs::create_dir_all(legacy_config.parent().unwrap()).unwrap();
            std::fs::write(&legacy_config, "legacy").unwrap();
            let legacy_directory = root.join("config");
            std::fs::create_dir_all(&legacy_directory).unwrap();
            std::fs::write(legacy_directory.join("legacy.txt"), "keep").unwrap();

            ensure_layout(&root).unwrap();

            assert!(legacy_config.is_file());
            assert!(legacy_directory.join("legacy.txt").is_file());
            std::fs::remove_dir_all(root).unwrap();
        }
    };
    (bridge) => {
        use super::{
            ascii_from_virtual_key, candidate_snapshot, connection_changed, ended_view,
            letter_from_virtual_key, literal_commit_view, route_for_key, route_for_mode, virtual_key,
            CandidateDebounce, CandidateNavigation,
            CandidateVisibility, CompositionState, InputMode, KeyRoute, TsfAction, TsfKeyEvent,
        };
        use yivacy_ipc::engine::{KeyModifiers, KeyStrokeView, SessionView};
        use yivacy_ipc::{CandidateItem, CandidateKind, CandidateNav, CandidateViewport, ScreenRect};
        use std::time::{Duration, Instant};

        #[test]
        fn candidate_refresh_debounce_resets_from_the_latest_edit() {
            let started = Instant::now();
            let mut debounce = CandidateDebounce::default();
            debounce.schedule(started);
            assert!(debounce.pending());
            assert_eq!(
                debounce.due_deadline(started + Duration::from_millis(149)),
                None
            );

            let latest_edit = started + Duration::from_millis(100);
            debounce.schedule(latest_edit);
            assert_eq!(
                debounce.due_deadline(latest_edit + Duration::from_millis(149)),
                None
            );
            let deadline = latest_edit + Duration::from_millis(150);
            assert_eq!(debounce.due_deadline(deadline), Some(deadline));
            assert!(debounce.matches(deadline));
            debounce.cancel();
            assert!(!debounce.pending());
        }

        #[test]
        fn first_and_followup_input_both_wait_for_the_trailing_debounce() {
            let started = Instant::now();
            let mut debounce = CandidateDebounce::default();
            debounce.schedule(started);
            assert_eq!(debounce.due_deadline(started), None);
            assert_eq!(
                debounce.due_deadline(started + Duration::from_millis(149)),
                None
            );
            assert_eq!(
                debounce.due_deadline(started + Duration::from_millis(150)),
                Some(started + Duration::from_millis(150))
            );

            let later_edit = started + Duration::from_millis(10);
            debounce.schedule(later_edit);
            assert_eq!(
                debounce.due_deadline(later_edit + Duration::from_millis(149)),
                None
            );
            assert_eq!(
                debounce.due_deadline(later_edit + Duration::from_millis(150)),
                Some(later_edit + Duration::from_millis(150))
            );
        }

        #[test]
        fn navigation_waits_for_the_new_page_before_resolving_enter_or_digits() {
            let view = view(true, (1..=12).map(|id| CandidateItem {
                id, ordinal: id as u16, kind: CandidateKind::Character,
                text: id.to_string(), annotation: None,
            }).collect());
            let old = CandidateViewport {
                navigation_id: 0, page_index: 0, page_count: 2,
                visible_ids: vec![1, 2], selected_id: Some(2),
            };
            let mut navigation = CandidateNavigation::default();
            navigation.begin(1);
            let enter = TsfKeyEvent { virtual_key: virtual_key::ENTER, ..Default::default() };
            assert!(navigation.push(enter));
            assert!(navigation.push(TsfKeyEvent::text('1')));
            assert!(!navigation.acknowledge(old.navigation_id));
            assert!(navigation.take_ready_keys().is_empty());
            assert_eq!(navigation.candidate_id(&view, Some(&old), 1), None);

            let new = CandidateViewport {
                navigation_id: 1, page_index: 1, visible_ids: vec![10, 11],
                selected_id: Some(11), ..old.clone()
            };
            assert!(navigation.acknowledge(new.navigation_id));
            let keys = navigation.take_ready_keys();
            assert_eq!(keys, vec![enter, TsfKeyEvent::text('1')]);
            assert_eq!(route_for_key(keys[0], navigation.key_state(&view, Some(&new))),
                KeyRoute::Action(TsfAction::CommitCandidate { ordinal: 2 }));
            assert_eq!(navigation.candidate_id(&view, Some(&new), 2), Some(11));
            assert_eq!(navigation.candidate_id(&view, Some(&new), 1), Some(10));

            navigation.begin(2);
            assert!(!navigation.acknowledge(new.navigation_id));
            assert_eq!(navigation.candidate_id(&view, Some(&new), 1), None);
            assert!(navigation.acknowledge(2));
        }

        #[test]
        fn deferred_keys_stay_ordered_across_view_updates_and_are_bounded() {
            let mut navigation = CandidateNavigation::default();
            navigation.begin(1);
            for _ in 0..64 { assert!(navigation.push(TsfKeyEvent::text('a'))); }
            assert!(!navigation.push(TsfKeyEvent::text('b')));
            assert!(navigation.take_ready_keys().is_empty());
            assert!(navigation.acknowledge(1));
            navigation.reset_view();
            assert_eq!(navigation.take_ready_keys(), vec![TsfKeyEvent::text('a'); 64]);
            navigation.begin(1);
            assert!(navigation.push(TsfKeyEvent::text('b')));
            navigation.clear();
            assert!(navigation.take_ready_keys().is_empty());
            assert!(!navigation.pending());
        }

        const IDLE: CompositionState = CompositionState {
            composing: false,
            page_ordinals: 0,
            selected_ordinal: 0,
            candidates_selectable: false,
        };

        fn composing(page_ordinals: u16) -> CompositionState {
            CompositionState {
                composing: true,
                page_ordinals,
                selected_ordinal: 0,
                candidates_selectable: true,
            }
        }

        fn highlighted(page_ordinals: u16, selected_ordinal: u16) -> CompositionState {
            CompositionState {
                composing: true,
                page_ordinals,
                selected_ordinal,
                candidates_selectable: true,
            }
        }

        #[test]
        fn enter_and_numbered_selection_are_dropped_while_candidates_are_stale() {
            let pending = CompositionState {
                candidates_selectable: false,
                ..composing(3)
            };
            assert_eq!(
                route_for_key(key(virtual_key::ENTER), pending),
                KeyRoute::Drop
            );
            assert_eq!(route_for_key(key(b'2' as u16), pending), KeyRoute::Drop);
            assert_eq!(
                route_for_key(TsfKeyEvent::text('a'), pending),
                KeyRoute::Action(TsfAction::Key(KeyStrokeView::text('a')))
            );
        }

        fn key(code: u16) -> TsfKeyEvent {
            TsfKeyEvent {
                virtual_key: code,
                ..TsfKeyEvent::default()
            }
        }

        fn shifted(code: u16) -> TsfKeyEvent {
            TsfKeyEvent {
                virtual_key: code,
                modifiers: KeyModifiers(KeyModifiers::SHIFT),
                ..TsfKeyEvent::default()
            }
        }

        fn caps_locked(character: char) -> TsfKeyEvent {
            TsfKeyEvent {
                unicode: Some(character),
                caps_lock: true,
                ..TsfKeyEvent::default()
            }
        }

        /// CapsLock on and Shift held, which types a lowercase letter.
        fn caps_locked_shifted(character: char) -> TsfKeyEvent {
            TsfKeyEvent {
                unicode: Some(character),
                modifiers: KeyModifiers(KeyModifiers::SHIFT),
                caps_lock: true,
                ..TsfKeyEvent::default()
            }
        }

        fn view(composing: bool, candidates: Vec<CandidateItem>) -> SessionView {
            SessionView {
                composing,
                preedit_utf16: if composing {
                    "shu".encode_utf16().collect()
                } else {
                    Vec::new()
                },
                cursor_utf16: if composing { 3 } else { 0 },
                commit_utf16: None,
                end_composition: !composing,
                candidates_selectable: composing,
                candidates,
            }
        }

        fn candidate(id: u32, ordinal: u16, text: &str) -> CandidateItem {
            CandidateItem {
                id,
                ordinal,
                kind: if text.chars().count() == 1 {
                    CandidateKind::Character
                } else {
                    CandidateKind::Word
                },
                text: text.to_owned(),
                annotation: None,
            }
        }

        #[test]
        fn host_shortcuts_and_control_keys_are_never_claimed() {
            for state in [IDLE, composing(9)] {
                assert_eq!(
                    route_for_key(TsfKeyEvent::text('s'), state),
                    KeyRoute::Action(TsfAction::Key(KeyStrokeView::text('s')))
                );
                for modifier in [
                    KeyModifiers::CONTROL,
                    KeyModifiers::ALT,
                    KeyModifiers::SUPER,
                ] {
                    assert_eq!(
                        route_for_key(
                            TsfKeyEvent {
                                unicode: Some('a'),
                                modifiers: KeyModifiers(modifier),
                                ..TsfKeyEvent::default()
                            },
                            state
                        ),
                        KeyRoute::PassThrough
                    );
                }
                // An unassigned function key types no text at all.
                assert_eq!(route_for_key(key(0x70), state), KeyRoute::PassThrough);
            }
        }

        #[test]
        fn input_mode_switch_controls_key_consumption() {
            assert!(matches!(
                route_for_mode(InputMode::Chinese, TsfKeyEvent::text('a'), IDLE),
                KeyRoute::Action(TsfAction::Key(_))
            ));
            assert_eq!(
                route_for_mode(InputMode::English, TsfKeyEvent::text('a'), IDLE),
                KeyRoute::PassThrough
            );
            assert_eq!(
                route_for_mode(
                    InputMode::English,
                    key(virtual_key::BACKSPACE),
                    composing(9)
                ),
                KeyRoute::PassThrough
            );
            assert_eq!(
                route_for_mode(InputMode::Chinese, key(virtual_key::SHIFT), composing(9)),
                KeyRoute::ToggleMode
            );
            assert_eq!(
                route_for_mode(InputMode::English, key(virtual_key::SHIFT), IDLE),
                KeyRoute::ToggleMode
            );
        }

        #[test]
        fn editing_keys_are_claimed_only_while_composing() {
            for (code, action) in [
                (virtual_key::BACKSPACE, TsfAction::Backspace),
                (virtual_key::DELETE, TsfAction::Delete),
                (virtual_key::ESCAPE, TsfAction::Cancel),
            ] {
                assert_eq!(route_for_key(key(code), IDLE), KeyRoute::PassThrough);
                assert_eq!(
                    route_for_key(key(code), composing(9)),
                    KeyRoute::Action(action)
                );
            }
            // Enter and the navigation keys depend on the page the window reports, so
            // they are covered separately.
            assert_eq!(
                route_for_key(key(virtual_key::ENTER), IDLE),
                KeyRoute::PassThrough
            );
            assert_eq!(
                route_for_key(key(virtual_key::ENTER), composing(9)),
                KeyRoute::Action(TsfAction::CommitCandidate { ordinal: 1 })
            );
        }

        #[test]
        fn page_keys_and_arrows_forward_navigation_to_the_window() {
            for (code, nav) in [
                (virtual_key::PAGE_UP, CandidateNav::Page { delta: -1 }),
                (virtual_key::PAGE_DOWN, CandidateNav::Page { delta: 1 }),
                (virtual_key::LEFT, CandidateNav::Move { delta: -1 }),
                (virtual_key::UP, CandidateNav::Move { delta: -1 }),
                (virtual_key::RIGHT, CandidateNav::Move { delta: 1 }),
                (virtual_key::DOWN, CandidateNav::Move { delta: 1 }),
            ] {
                // Without a live page the key keeps its host meaning.
                assert_eq!(route_for_key(key(code), IDLE), KeyRoute::PassThrough);
                assert_eq!(
                    route_for_key(key(code), composing(0)),
                    KeyRoute::PassThrough
                );
                assert_eq!(
                    route_for_key(key(code), composing(9)),
                    KeyRoute::Action(TsfAction::Navigate { nav })
                );
            }
        }

        #[test]
        fn number_keys_put_the_candidate_they_number_on_screen() {
            assert_eq!(
                route_for_key(key(b'3' as u16), composing(9)),
                KeyRoute::Action(TsfAction::CommitCandidate { ordinal: 3 })
            );
            // A digit the page does not number cannot pick a candidate.
            assert_eq!(
                route_for_key(key(b'3' as u16), composing(2)),
                KeyRoute::EndComposition
            );
            // Without a composition a digit belongs to the host.
            assert_eq!(route_for_key(key(b'3' as u16), IDLE), KeyRoute::PassThrough);
            // Shift turns the digit into a symbol, which ends the composition.
            assert_eq!(
                route_for_key(shifted(b'3' as u16), composing(9)),
                KeyRoute::EndComposition
            );
        }

        #[test]
        fn enter_commits_the_row_the_window_reports_highlighted() {
            assert_eq!(
                route_for_key(key(virtual_key::ENTER), highlighted(9, 4)),
                KeyRoute::Action(TsfAction::CommitCandidate { ordinal: 4 })
            );
            // With no highlight the first row is the implicit commit target.
            assert_eq!(
                route_for_key(key(virtual_key::ENTER), composing(9)),
                KeyRoute::Action(TsfAction::CommitCandidate { ordinal: 1 })
            );
            // Without a page there is nothing to resolve, so the engine picks.
            assert_eq!(
                route_for_key(key(virtual_key::ENTER), composing(0)),
                KeyRoute::Action(TsfAction::Commit)
            );
        }

        #[test]
        fn shift_ends_the_composition() {
            for code in [
                virtual_key::SHIFT,
                virtual_key::LEFT_SHIFT,
                virtual_key::RIGHT_SHIFT,
            ] {
                assert_eq!(
                    route_for_key(key(code), composing(9)),
                    KeyRoute::EndComposition
                );
                assert_eq!(route_for_key(key(code), IDLE), KeyRoute::PassThrough);
            }
        }

        #[test]
        fn text_keys_outside_the_code_alphabet_end_the_composition() {
            // `0`, an OEM punctuation key, an apostrophe, and the space bar all type
            // text the pinyin code alphabet does not contain.
            for event in [
                key(b'0' as u16),
                key(0xbb),
                key(0xde),
                key(0x20),
                TsfKeyEvent::text('😀'),
            ] {
                assert_eq!(
                    route_for_key(event, composing(9)),
                    KeyRoute::EndComposition,
                    "{event:?} must end the composition"
                );
                assert_eq!(
                    route_for_key(event, IDLE),
                    KeyRoute::PassThrough,
                    "{event:?} belongs to the host while nothing is composing"
                );
            }
        }

        #[test]
        fn a_letter_only_starts_a_composition_when_the_code_alphabet_takes_it() {
            assert_eq!(
                route_for_key(TsfKeyEvent::text('a'), IDLE),
                KeyRoute::Action(TsfAction::Key(KeyStrokeView::text('a')))
            );
            // CapsLock on, or Shift held, types English text: the host gets the
            // letter and no composition starts. CapsLock decides on its own, so a
            // shifted letter under CapsLock is host text as well.
            for event in [
                TsfKeyEvent::text('A'),
                caps_locked('A'),
                caps_locked('a'),
                caps_locked_shifted('a'),
            ] {
                assert_eq!(
                    route_for_key(event, IDLE),
                    KeyRoute::PassThrough,
                    "{event:?}"
                );
            }
        }

        #[test]
        fn a_literal_commit_inserts_the_pending_preedit_verbatim() {
            let preedit: Vec<u16> = "shu".encode_utf16().collect();
            let view = literal_commit_view(preedit.clone(), 3);
            assert!(view.validate().is_ok());
            assert_eq!(view.commit_utf16, Some(preedit.clone()));
            assert_eq!(view.preedit_utf16, preedit);
            assert!(view.end_composition);
            assert!(!view.composing);
            assert_eq!(view.cursor_utf16, 3);
            // The document write is the same pre-edit, so ending a composition never
            // loses what the user typed, and the surface hides with it.
            let snapshot = candidate_snapshot(&view, ScreenRect::default())
                .expect("a literal commit publishes");
            assert!(!snapshot.visible);

            // A cursor past the pre-edit cannot produce an invalid update.
            let clamped = literal_commit_view("shu".encode_utf16().collect(), 99);
            assert_eq!(clamped.cursor_utf16, 3);
            assert!(clamped.validate().is_ok());
        }

        #[test]
        fn caps_mode_never_pushes_a_live_composition_on_screen() {
            // A letter in caps mode keeps feeding the open code buffer instead of
            // ending the composition.
            for event in [caps_locked('A'), caps_locked('a')] {
                assert_eq!(
                    route_for_key(event, composing(9)),
                    KeyRoute::Action(TsfAction::Key(KeyStrokeView {
                        caps_lock: true,
                        ..KeyStrokeView::text('a')
                    })),
                    "{event:?}"
                );
            }
            // CapsLock itself types no text, so the composition stays untouched.
            assert_eq!(
                route_for_key(key(0x14), composing(9)),
                KeyRoute::PassThrough
            );
        }

        #[test]
        fn letter_case_follows_the_uppercase_state() {
            assert_eq!(letter_from_virtual_key(0x41, false, false), Some('a'));
            assert_eq!(letter_from_virtual_key(0x41, true, false), Some('A'));
            assert_eq!(letter_from_virtual_key(0x41, false, true), Some('A'));
            assert_eq!(letter_from_virtual_key(0x41, true, true), Some('a'));
            assert_eq!(letter_from_virtual_key(b'1' as u16, true, true), None);
            assert_eq!(ascii_from_virtual_key(0x41), Some('a'));
            assert_eq!(ascii_from_virtual_key(b'7' as u16), Some('7'));
            assert_eq!(ascii_from_virtual_key(0xbb), None);
        }

        #[test]
        fn keys_that_type_no_text_stay_outside_the_composition() {
            // Tab, Home, End, Insert, and function keys keep their host meaning.
            for code in [0x09, 0x23, 0x24, 0x2d, 0x70] {
                assert_eq!(
                    route_for_key(key(code), composing(9)),
                    KeyRoute::PassThrough
                );
            }
        }

        #[test]
        fn an_ended_view_hides_the_candidate_surface() {
            let view = ended_view();
            assert!(view.validate().is_ok());
            let snapshot =
                candidate_snapshot(&view, ScreenRect::default()).expect("an ended view publishes");
            assert!(!snapshot.visible);
            assert!(snapshot.candidates.is_empty());
        }

        #[test]
        fn candidate_snapshot_preserves_candidate_ids_anchor_and_visibility() {
            let snapshot = candidate_snapshot(
                &view(true, vec![candidate(4, 1, "书"), candidate(5, 2, "数")]),
                ScreenRect {
                    left: 10,
                    top: 20,
                    right: 30,
                    bottom: 40,
                },
            )
            .expect("candidate snapshot should validate");
            assert!(snapshot.visible);
            assert_eq!(snapshot.candidates[0].id, 4);
            assert_eq!(snapshot.anchor.bottom, 40);

            let empty_page = candidate_snapshot(&view(true, Vec::new()), ScreenRect::default())
                .expect("empty page should validate");
            assert!(empty_page.visible, "an empty page still shows the surface");
            assert!(empty_page.candidates.is_empty());
            assert!(empty_page.selectable);

            let waiting_view = SessionView {
                candidates_selectable: false,
                ..view(true, vec![candidate(4, 1, "旧候选")])
            };
            let waiting = candidate_snapshot(&waiting_view, ScreenRect::default())
                .expect("retained rows should validate");
            assert!(waiting.visible);
            assert!(!waiting.selectable);

            let ended = candidate_snapshot(&view(false, Vec::new()), ScreenRect::default())
                .expect("ended composition should validate");
            assert!(!ended.visible);
        }

        #[test]
        fn candidate_visibility_follows_content_and_document_focus_events() {
            let mut visibility = CandidateVisibility::default();
            assert_eq!(visibility, CandidateVisibility::default());

            assert!(visibility.on_view_update(true));
            assert!(!visibility.on_document_focus(false));
            // Returning to the old document does not restore the ended surface.
            assert!(!visibility.on_document_focus(true));
            // A later content update starts a fresh visible composition.
            assert!(visibility.on_view_update(true));
            assert!(!visibility.on_view_update(false));
        }

        #[test]
        fn candidate_visibility_host_termination_matches_composition_state() {
            let mut visibility = CandidateVisibility::default();
            assert!(visibility.on_view_update(true));
            assert!(visibility.on_composition_terminated(true));
            assert!(!visibility.on_composition_terminated(false));

            assert!(!visibility.on_document_focus(true));
            assert!(!visibility.on_service_focus_lost());
        }

        #[test]
        fn cached_state_is_only_valid_for_the_same_live_connection() {
            assert!(!connection_changed(3, 3, true));
            assert!(connection_changed(3, 3, false));
            assert!(connection_changed(3, 4, true));
            assert!(connection_changed(0, 1, true));
        }

    };
    (engine_client) => {
        use super::*;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::mpsc;
        use std::time::Instant;
        use yivacy_ipc::engine::{
            decode_engine_request, encode_engine_response, EngineStatus, HelloResponse,
            InputInterruptRequest, InputInterruptResponse, InputMode, KeyStrokeView,
            SessionView, StatusResponse, UpdateResponse,
        };

        #[test]
        fn default_engine_request_timeout_is_five_seconds() {
            assert_eq!(DEFAULT_REQUEST_TIMEOUT, Duration::from_secs(5));
            assert_eq!(KEY_ROUTE_TIMEOUT, Duration::from_secs(5));
        }

        static NEXT_PIPE: AtomicU64 = AtomicU64::new(0);

        fn pipe_name() -> String {
            let id = NEXT_PIPE.fetch_add(1, Ordering::Relaxed);
            format!(
                r"\\.\pipe\YivacyEngineClientTest-{}-{id}",
                std::process::id()
            )
        }

        fn accept(name: &str, first: bool) -> PipeStream {
            PipeStream::server(name, first).expect("create test named pipe")
        }

        fn read_request(stream: &mut PipeStream) -> EngineRequest {
            let frame = read_frame_timeout(stream, Duration::from_secs(3))
                .expect("read request frame")
                .expect("request frame is present");
            decode_engine_request(&frame).expect("decode request")
        }

        fn write_response(stream: &mut PipeStream, response: &EngineResponse) {
            let bytes = encode_engine_response(response).expect("encode response");
            write_frame_timeout(stream, &bytes, Duration::from_secs(3)).expect("write response frame");
        }

        fn greet(stream: &mut PipeStream) {
            assert!(matches!(read_request(stream), EngineRequest::Hello(_)));
            write_response(
                stream,
                &EngineResponse::Hello(HelloResponse {
                    started_ms: 1,
                }),
            );
        }

        fn status(generation: u64) -> EngineResponse {
            EngineResponse::Status(StatusResponse {
                status: EngineStatus {
                    engine_commit: "abcdef0".to_owned(),
                    started_ms: 1,
                    config_generation: generation,
                    profile_id: "pinyin".to_owned(),
                    pack_id: None,
                    dictionary_size: 0,
                    session_count: 0,
                    clients: Vec::new(),
                },
            })
        }

        fn hello_required() -> EngineResponse {
            EngineResponse::Error(yivacy_ipc::engine::ErrorResponse {
                code: error_code::HELLO_REQUIRED,
            })
        }

        #[test]
        fn mismatched_response_type_is_rejected() {
            let input = EngineRequest::Input(yivacy_ipc::engine::InputRequest {
                action: yivacy_ipc::engine::EngineAction::Backspace,
            });
            assert!(matches!(
                validate_response(&input, EngineResponse::Ack),
                Err(EngineClientError::Contract(_))
            ));
            assert!(matches!(
                validate_response(
                    &EngineRequest::Apply(yivacy_ipc::engine::RuntimeConfig {
                        profile_id: "pinyin".to_owned(),
                        dictionary_ids: Vec::new(),
                        learning_enabled: true,
                        max_correction_edits: 1,
                        log_level: "info".to_owned(),
                        key_mappings: Vec::new(),
                    }),
                    EngineResponse::Ack
                ),
                Err(EngineClientError::Contract(_))
            ));
        }

        #[test]
        fn sideband_interrupt_runs_while_a_refresh_owns_the_main_connection() {
            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let mut main = accept(&server_name, true);
                greet(&mut main);
                assert!(matches!(
                    read_request(&mut main),
                    EngineRequest::RefreshCandidates { refresh_id: 9 }
                ));

                let mut sideband = accept(&server_name, false);
                assert_eq!(
                    read_request(&mut sideband),
                    EngineRequest::InputInterrupt(InputInterruptRequest {
                        client_id: "sideband-test".to_owned(),
                        refresh_id: 9,
                        stroke: KeyStrokeView {
                            virtual_key: u16::from(b'A'),
                            unicode: Some('a'),
                            ..KeyStrokeView::default()
                        },
                        input_mode: InputMode::Chinese,
                    })
                );
                write_response(
                    &mut sideband,
                    &EngineResponse::InputInterrupt(InputInterruptResponse {
                        appends_input: true,
                        cancellation_requested: true,
                    }),
                );
                write_response(
                    &mut main,
                    &EngineResponse::Update(UpdateResponse {
                        view: SessionView {
                            composing: true,
                            preedit_utf16: "shu".encode_utf16().collect(),
                            cursor_utf16: 3,
                            commit_utf16: None,
                            end_composition: false,
                            candidates_selectable: false,
                            candidates: Vec::new(),
                        },
                    }),
                );
            });

            let client = EngineClient::start_on_pipe(
                "sideband-test",
                Duration::from_secs(2),
                name,
            )
            .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            let handle = client.request_handle();
            let refresh = thread::spawn(move || {
                handle.request(&EngineRequest::RefreshCandidates { refresh_id: 9 })
            });

            let interrupted = client
                .interrupt_input(
                    9,
                    KeyStrokeView {
                        virtual_key: u16::from(b'A'),
                        unicode: Some('a'),
                        ..KeyStrokeView::default()
                    },
                    InputMode::Chinese,
                )
                .expect("sideband request should bypass the refresh lock");
            assert!(interrupted.appends_input);
            assert!(interrupted.cancellation_requested);
            assert!(matches!(refresh.join().unwrap(), Ok(EngineResponse::Update(_))));

            drop(client);
            server.join().unwrap();
        }

        fn wait_for_generation(client: &EngineClient, generation: u64) -> bool {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                let health = client.health();
                if health.connected && health.generation >= generation {
                    return true;
                }
                thread::sleep(Duration::from_millis(5));
            }
            false
        }

        #[test]
        fn hanging_request_times_out_and_drops_the_connection() {
            let name = pipe_name();
            let server_name = name.clone();
            let (received_tx, received_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let server = thread::spawn(move || {
                let mut stream = accept(&server_name, true);
                greet(&mut stream);
                assert!(matches!(read_request(&mut stream), EngineRequest::Status));
                received_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(Duration::from_secs(3));
            });

            let client = EngineClient::start_on_pipe("hang-test", Duration::from_millis(80), name)
                .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            let started = Instant::now();
            assert!(matches!(
                client.request(&EngineRequest::Status),
                Err(EngineClientError::Timeout)
            ));
            assert!(started.elapsed() < Duration::from_millis(500));
            received_rx.recv_timeout(Duration::from_secs(1)).unwrap();
            assert!(!client.health().connected);

            release_tx.send(()).unwrap();
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn late_reply_on_timed_out_pipe_cannot_answer_the_next_request() {
            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let mut first = accept(&server_name, true);
                greet(&mut first);
                assert!(matches!(read_request(&mut first), EngineRequest::Status));
                thread::sleep(Duration::from_millis(180));
                let _ = write_frame_timeout(
                    &mut first,
                    &encode_engine_response(&status(1)).unwrap(),
                    Duration::from_secs(1),
                );
                drop(first);

                let mut second = accept(&server_name, false);
                greet(&mut second);
                assert!(matches!(read_request(&mut second), EngineRequest::Status));
                write_response(&mut second, &status(2));
            });

            let client = EngineClient::start_on_pipe("late-test", Duration::from_millis(70), name)
                .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            assert!(matches!(
                client.request(&EngineRequest::Status),
                Err(EngineClientError::Timeout)
            ));
            assert!(wait_for_generation(&client, 2));
            let response = client
                .request(&EngineRequest::Status)
                .expect("second request");
            let EngineResponse::Status(response) = response else {
                panic!("expected status response");
            };
            assert_eq!(response.status.config_generation, 2);
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn malformed_probe_response_disconnects_the_connection() {
            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let mut stream = accept(&server_name, true);
                greet(&mut stream);
                assert!(matches!(read_request(&mut stream), EngineRequest::Status));
                write_frame_timeout(&mut stream, b"{", Duration::from_secs(1)).unwrap();
            });

            let client = EngineClient::start_on_pipe("probe-format-test", Duration::from_secs(1), name)
                .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            probe(&client.shared);
            assert!(!client.health().connected);
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn hello_required_probe_response_disconnects_the_connection() {
            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let mut stream = accept(&server_name, true);
                greet(&mut stream);
                assert!(matches!(read_request(&mut stream), EngineRequest::Status));
                write_response(&mut stream, &hello_required());
            });

            let client = EngineClient::start_on_pipe("probe-hello-test", Duration::from_secs(1), name)
                .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            probe(&client.shared);
            assert!(!client.health().connected);
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn hello_required_response_disconnects_and_monitor_greets_again() {
            let name = pipe_name();
            let server_name = name.clone();
            let server = thread::spawn(move || {
                let mut first = accept(&server_name, true);
                greet(&mut first);
                assert!(matches!(read_request(&mut first), EngineRequest::Status));
                write_response(&mut first, &hello_required());
                drop(first);

                let mut second = accept(&server_name, false);
                greet(&mut second);
                assert!(matches!(read_request(&mut second), EngineRequest::Status));
                write_response(&mut second, &status(2));
            });

            let client = EngineClient::start_on_pipe("hello-required-test", Duration::from_secs(1), name)
                .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            assert!(matches!(
                client.request(&EngineRequest::Status),
                Err(EngineClientError::Backend(error_code::HELLO_REQUIRED))
            ));
            assert!(!client.health().connected);
            assert!(wait_for_generation(&client, 2));
            let response = client
                .request(&EngineRequest::Status)
                .expect("request after greeting");
            assert!(matches!(response, EngineResponse::Status(_)));
            drop(client);
            server.join().unwrap();
        }

        #[test]
        fn drop_cancels_a_monitor_probe_waiting_for_the_server() {
            let name = pipe_name();
            let server_name = name.clone();
            let (probe_tx, probe_rx) = mpsc::channel();
            let (release_tx, release_rx) = mpsc::channel();
            let server = thread::spawn(move || {
                let mut stream = accept(&server_name, true);
                greet(&mut stream);
                assert!(matches!(read_request(&mut stream), EngineRequest::Status));
                probe_tx.send(()).unwrap();
                let _ = release_rx.recv_timeout(Duration::from_secs(3));
            });

            let client = EngineClient::start_on_pipe("drop-test", Duration::from_secs(1), name)
                .expect("start client");
            assert!(client.wait_connected(Duration::from_secs(2)));
            assert!(probe_rx.recv_timeout(Duration::from_secs(4)).is_ok());
            let started = Instant::now();
            drop(client);
            assert!(started.elapsed() < Duration::from_secs(1));
            release_tx.send(()).unwrap();
            server.join().unwrap();
        }

    };
    (notify) => {
        use super::ThreadNotifier;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use std::time::{Duration, Instant};
        use windows::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
        };

        /// Dispatches the messages this thread already has, then yields briefly.
        fn pump_once() {
            let mut message = MSG::default();
            let mut dispatched = false;
            // SAFETY: the message is written by this call before it is dispatched.
            while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
                // SAFETY: the message came from this thread's queue.
                unsafe {
                    let _ = TranslateMessage(&message);
                    DispatchMessageW(&message);
                }
                dispatched = true;
            }
            if !dispatched {
                std::thread::sleep(Duration::from_millis(1));
            }
        }

        #[test]
        fn a_posted_wake_runs_the_callback_on_the_owning_thread() {
            let runs = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&runs);
            let notifier = ThreadNotifier::create(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            })
            .expect("a wake window is created on this thread");

            assert!(notifier.waker().wake());
            let deadline = Instant::now() + Duration::from_secs(5);
            while runs.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
                pump_once();
            }
            assert_eq!(runs.load(Ordering::SeqCst), 1);
        }

        #[test]
        fn a_debounce_timer_dispatches_once_after_it_is_cancelled() {
            let runs = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&runs);
            let notifier = ThreadNotifier::create(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            })
            .expect("a wake window is created on this thread");
            let waker = notifier.waker();

            assert!(waker.arm_debounce_timer(10));
            let deadline = Instant::now() + Duration::from_secs(5);
            while runs.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
                pump_once();
            }
            assert_eq!(runs.load(Ordering::SeqCst), 1);

            waker.cancel_debounce_timer();
            let quiet_period = Instant::now() + Duration::from_millis(40);
            while Instant::now() < quiet_period {
                pump_once();
            }
            assert_eq!(runs.load(Ordering::SeqCst), 1);
        }

        #[test]
        fn a_dropped_notifier_stops_its_callback() {
            let runs = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&runs);
            let notifier = ThreadNotifier::create(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            })
            .expect("a wake window is created on this thread");
            let waker = notifier.waker();
            drop(notifier);

            assert!(!waker.wake(), "a destroyed window cannot be woken");
            pump_once();
            assert_eq!(runs.load(Ordering::SeqCst), 0);
        }

    };
    (transport) => {
        use super::{CandidateTransport, OutboundMessage, OutboundQueue, QueuePush};
        use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
        use std::sync::mpsc::{self, Receiver};
        use std::sync::Arc;
        use std::thread::{self, JoinHandle};
        use std::time::{Duration, Instant};
        use yivacy_ipc::{
            decode_ui_message, encode_ui_message, CandidateAction, CandidateIntent, CandidateMessage,
            CandidateNav, CandidateSnapshot, CandidateViewport, ScreenRect, UiMessage,
        };
        use yivacy_winpipe::{read_frame, write_frame, PipeError, PipeStream};

        static NEXT_PIPE: AtomicU64 = AtomicU64::new(1);

        struct UiListener {
            stop: Arc<AtomicBool>,
            accepted: Receiver<PipeStream>,
            worker: Option<JoinHandle<()>>,
        }

        impl UiListener {
            fn start(name: String) -> Self {
                let stop = Arc::new(AtomicBool::new(false));
                let worker_stop = Arc::clone(&stop);
                let (accepted_tx, accepted) = mpsc::channel();
                let worker = thread::spawn(move || {
                    let mut first_instance = true;
                    while !worker_stop.load(Ordering::Acquire) {
                        match PipeStream::server_timeout(&name, first_instance, Duration::from_millis(100))
                        {
                            Ok(stream) => {
                                first_instance = false;
                                if accepted_tx.send(stream).is_err() {
                                    break;
                                }
                            }
                            Err(PipeError::Io(error)) if error.kind() == std::io::ErrorKind::TimedOut => {}
                            Err(_) if worker_stop.load(Ordering::Acquire) => break,
                            Err(_) => thread::sleep(Duration::from_millis(20)),
                        }
                    }
                });
                Self {
                    stop,
                    accepted,
                    worker: Some(worker),
                }
            }

            fn accept(&self) -> UiPeer {
                let stream = self
                    .accepted
                    .recv_timeout(Duration::from_secs(4))
                    .expect("TSF client connects to the UI listener");
                UiPeer::new(stream)
            }
        }

        impl Drop for UiListener {
            fn drop(&mut self) {
                self.stop.store(true, Ordering::Release);
                if let Some(worker) = self.worker.take() {
                    let _ = worker.join();
                }
            }
        }

        struct UiPeer {
            stream: PipeStream,
            client_id: String,
        }

        impl UiPeer {
            fn new(mut stream: PipeStream) -> Self {
                let hello = read_message(&mut stream);
                let client_id = match hello {
                    UiMessage::Hello { client_id } => {
                        assert!(client_id.starts_with("tsf-"));
                        client_id
                    }
                    other => panic!("expected TSF Hello, got {other:?}"),
                };
                Self { stream, client_id }
            }

            fn send(&mut self, message: CandidateMessage) -> Result<(), PipeError> {
                let bytes = encode_ui_message(&UiMessage::Candidate(message)).unwrap();
                write_frame(&mut self.stream, &bytes)
            }

            fn receive(&mut self) -> CandidateMessage {
                match read_message(&mut self.stream) {
                    UiMessage::Candidate(message) => message,
                    other => panic!("expected candidate message, got {other:?}"),
                }
            }
        }

        fn read_message(stream: &mut PipeStream) -> UiMessage {
            let frame = read_frame(stream)
                .expect("pipe frame reads")
                .expect("peer is connected");
            decode_ui_message(&frame).expect("valid UI protocol frame")
        }

        fn pipe_name() -> String {
            format!(
                r"\\.\pipe\YivacyTest.Candidate.{}.{}",
                std::process::id(),
                NEXT_PIPE.fetch_add(1, Ordering::Relaxed)
            )
        }

        fn snapshot() -> CandidateSnapshot {
            CandidateSnapshot {
                visible: true,
                selectable: true,
                anchor: ScreenRect {
                    left: 10,
                    top: 20,
                    right: 30,
                    bottom: 40,
                },
                candidates: vec![yivacy_ipc::CandidateItem {
                    id: 4,
                    ordinal: 1,
                    kind: yivacy_ipc::CandidateKind::Character,
                    text: "书".to_owned(),
                    annotation: None,
                }],
            }
        }

        fn wait_until(timeout: Duration, mut predicate: impl FnMut() -> bool) {
            let deadline = Instant::now() + timeout;
            while Instant::now() < deadline {
                if predicate() {
                    return;
                }
                thread::sleep(Duration::from_millis(5));
            }
            assert!(predicate(), "condition was not reached before timeout");
        }

        #[test]
        fn connects_to_ui_and_exchanges_snapshots_intents_actions_and_viewports() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, bound) = CandidateTransport::start_at(&name).expect("client starts");
            assert_eq!(bound, name);
            let mut ui = listener.accept();
            let client_id = ui.client_id.clone();

            assert!(transport.send_snapshot(snapshot()));
            match ui.receive() {
                CandidateMessage::Snapshot { snapshot } => assert!(snapshot.visible),
                other => panic!("unexpected frame {other:?}"),
            }

            let intent = CandidateIntent::new(1, CandidateNav::Move { delta: 1 });
            assert!(transport.send_intent(intent.clone()));
            assert_eq!(
                ui.receive(),
                CandidateMessage::Intent {
                    intent: intent.clone()
                }
            );

            let woken = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&woken);
            transport.set_action_waker(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            });
            let action = CandidateAction::Select {
                candidate_id: 4,
            };
            ui.send(CandidateMessage::Action {
                action: action.clone(),
            })
            .unwrap();
            wait_until(Duration::from_secs(2), || woken.load(Ordering::SeqCst) == 1);
            assert_eq!(transport.drain_actions(), vec![action]);
            assert!(transport.drain_actions().is_empty());

            let viewport = CandidateViewport {
                navigation_id: 0,
                page_index: 0,
                page_count: 1,
                visible_ids: vec![4],
                selected_id: Some(4),
            };
            ui.send(CandidateMessage::Viewport {
                viewport: viewport.clone(),
            })
            .unwrap();
            let mut received = Vec::new();
            wait_until(Duration::from_secs(2), || {
                received = transport.drain_viewports();
                !received.is_empty()
            });
            assert_eq!(received, vec![viewport]);
            wait_until(Duration::from_secs(2), || woken.load(Ordering::SeqCst) == 2);

            drop(transport);
            drop(ui);
            drop(listener);
            assert!(!client_id.is_empty());
        }

        #[test]
        fn reconnect_replays_the_latest_snapshot_after_the_ui_disconnects() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).expect("client starts");

            let mut first = listener.accept();
            assert!(transport.send_snapshot(snapshot()));
            assert!(matches!(
                first.receive(),
                CandidateMessage::Snapshot { snapshot } if snapshot.visible
            ));
            let first_client_id = first.client_id.clone();
            let disconnected_at = Instant::now();
            drop(first);

            assert!(transport.send_snapshot(snapshot()));
            let mut second = listener.accept();
            assert!(disconnected_at.elapsed() >= Duration::from_millis(100));
            assert_eq!(first_client_id, second.client_id);
            assert!(matches!(
                second.receive(),
                CandidateMessage::Snapshot { snapshot } if snapshot.visible
            ));
        }

        #[test]
        fn dropping_a_client_closes_its_connection_and_the_same_pipe_can_be_reused() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).expect("first client starts");
            let mut first = listener.accept();
            drop(transport);

            let started = Instant::now();
            let closed = read_frame(&mut first.stream);
            assert!(matches!(closed, Ok(None)) || closed.is_err());
            assert!(started.elapsed() < Duration::from_secs(1));

            let (_second_transport, _) = CandidateTransport::start_at(&name).expect("second client starts");
            let second = listener.accept();
            assert_ne!(first.client_id, second.client_id);
        }

        #[test]
        fn a_slow_ui_does_not_block_snapshot_publication_on_the_tsf_thread() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).expect("client starts");
            let _ui = listener.accept(); // Keep the pipe open without reading any frames.

            let large_candidates = (0..48)
                .map(|index| yivacy_ipc::CandidateItem {
                    id: index + 1,
                    ordinal: (index + 1) as u16,
                    kind: yivacy_ipc::CandidateKind::Character,
                    text: "x".repeat(900),
                    annotation: None,
                })
                .collect::<Vec<_>>();
            let started = Instant::now();
            for _ in 0..64 {
                let mut value = snapshot();
                value.candidates = large_candidates.clone();
                let _ = transport.send_snapshot(value);
            }
            assert!(started.elapsed() < Duration::from_secs(1));
        }

        #[test]
        fn overflowing_the_action_queue_preserves_accepted_actions() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).expect("client starts");
            let mut ui = listener.accept();
            let woken = Arc::new(AtomicUsize::new(0));
            let counter = Arc::clone(&woken);
            transport.set_action_waker(move || {
                counter.fetch_add(1, Ordering::SeqCst);
            });

            for candidate_id in 0..33 {
                let action = CandidateAction::Select {
                    candidate_id,
                };
                let _ = ui.send(CandidateMessage::Action { action });
            }
            wait_until(Duration::from_secs(2), || {
                woken.load(Ordering::SeqCst) >= 32
            });
            let accepted = transport.drain_actions();
            assert_eq!(accepted.len(), 32);
            assert!(matches!(
                accepted[0],
                CandidateAction::Select {
                    candidate_id: 0,
                    ..
                }
            ));
            assert!(matches!(
                accepted[31],
                CandidateAction::Select {
                    candidate_id: 31,
                    ..
                }
            ));
        }

        #[test]
        fn viewport_updates_keep_latest_arrival_across_navigation_reset() {
            let name = pipe_name();
            let listener = UiListener::start(name.clone());
            let (transport, _) = CandidateTransport::start_at(&name).expect("client starts");
            let mut ui = listener.accept();

            for navigation_id in 0..=2 {
                ui.send(CandidateMessage::Viewport {
                    viewport: CandidateViewport {
                        navigation_id,
                        page_index: 0,
                        page_count: 1,
                        visible_ids: vec![1],
                        selected_id: Some(1),
                    },
                })
                .unwrap();
            }
            // A new candidate view restarts navigation at zero. Its viewport
            // must replace a delayed viewport from the previous view.
            ui.send(CandidateMessage::Viewport {
                viewport: CandidateViewport {
                    navigation_id: 0,
                    page_index: 0,
                    page_count: 1,
                    visible_ids: vec![1],
                    selected_id: Some(1),
                },
            })
            .unwrap();
            thread::sleep(Duration::from_millis(100));
            let received = transport.drain_viewports();
            assert_eq!(received.len(), 1);
            assert_eq!(received[0].navigation_id, 0);
            assert_eq!(received[0].selected_id, Some(1));
        }

        #[test]
        fn snapshot_coalescing_preserves_intent_order_and_visibility_boundaries() {
            let queue = OutboundQueue::new();
            let first = snapshot();
            assert_eq!(
                queue.push_snapshot(Arc::new(first.clone())),
                QueuePush::Accepted
            );

            let intent = CandidateIntent::new(1, CandidateNav::Move { delta: 1 });
            assert_eq!(queue.push_intent(intent.clone()), QueuePush::Accepted);

            // Geometry changes after an intent must remain after it.
            let mut geometry_update = first.clone();
            geometry_update.anchor.left = 99;
            assert_eq!(
                queue.push_snapshot(Arc::new(geometry_update.clone())),
                QueuePush::Accepted
            );

            let stop = AtomicBool::new(false);
            let disconnected = AtomicBool::new(false);
            assert!(matches!(
                queue.pop(&stop, &disconnected),
                Some(OutboundMessage::Snapshot(value)) if *value == first
            ));
            assert!(matches!(
                queue.pop(&stop, &disconnected),
                Some(OutboundMessage::Intent(value)) if value == intent
            ));
            assert!(matches!(
                queue.pop(&stop, &disconnected),
                Some(OutboundMessage::Snapshot(value)) if *value == geometry_update
            ));

            // Visibility transitions remain ordering boundaries rather than being
            // folded into the newest visible snapshot.
            let mut hidden = snapshot();
            hidden.visible = false;
            let resumed = snapshot();
            assert_eq!(
                queue.push_snapshot(Arc::new(snapshot())),
                QueuePush::Accepted
            );
            assert_eq!(
                queue.push_snapshot(Arc::new(hidden.clone())),
                QueuePush::Accepted
            );
            assert_eq!(
                queue.push_snapshot(Arc::new(resumed.clone())),
                QueuePush::Accepted
            );
            assert!(matches!(
                queue.pop(&stop, &disconnected),
                Some(OutboundMessage::Snapshot(value)) if value.visible
            ));
            assert!(matches!(
                queue.pop(&stop, &disconnected),
                Some(OutboundMessage::Snapshot(value)) if *value == hidden
            ));
            assert!(matches!(
                queue.pop(&stop, &disconnected),
                Some(OutboundMessage::Snapshot(value)) if *value == resumed
            ));
        }

        #[test]
        fn outbound_overflow_keeps_queued_intents_for_reconnect_to_discard() {
            let queue = OutboundQueue::new();
            for navigation_id in 1..=32 {
                assert_eq!(
                    queue.push_intent(CandidateIntent::new(
                        navigation_id,
                        CandidateNav::Move { delta: 1 },
                    )),
                    QueuePush::Accepted
                );
            }
            assert_eq!(
                queue.push_snapshot(Arc::new(snapshot())),
                QueuePush::Overflow
            );
            assert_eq!(queue.state.lock().unwrap().messages.len(), 32);
            assert!(queue
                .state
                .lock()
                .unwrap()
                .messages
                .iter()
                .all(|message| matches!(message, OutboundMessage::Intent(_))));
            assert!(queue
                .pop(&AtomicBool::new(false), &AtomicBool::new(false))
                .is_none());
        }

    };
    (windows_tsf) => {
        use super::edit_session::should_skip_edit_without_composition;
        use super::registration::guid_registry_text;
        use super::{refresh_result_is_current, ActiveRefresh, CandidateDebounce, SessionView};
        use super::{DllCanUnloadNow, CLSID_YIVACY_IME, GUID_YIVACY_PINYIN_PROFILE};
        use std::time::{Duration, Instant};
        use windows::Win32::Foundation::{S_FALSE, S_OK};

        #[test]
        fn clsid_and_profile_are_stable_and_empty_server_unloads() {
            assert_eq!(CLSID_YIVACY_IME.data1, 0x81071ad1);
            assert_eq!(GUID_YIVACY_PINYIN_PROFILE.data1, 0xd2a68c89);
            assert_eq!(
                guid_registry_text(&CLSID_YIVACY_IME),
                "{81071AD1-BCF4-4EE4-A598-93CC8954DC01}"
            );
            assert_eq!(DllCanUnloadNow(), S_OK);
            assert_ne!(DllCanUnloadNow(), S_FALSE);
        }

        #[test]
        fn literal_focus_commit_does_not_recreate_a_host_terminated_composition() {
            assert!(should_skip_edit_without_composition(true, false));
            assert!(!should_skip_edit_without_composition(true, true));
            assert!(!should_skip_edit_without_composition(false, false));
        }

        #[test]
        fn late_refresh_results_are_rejected_after_new_input_or_composition_end() {
            let started = Instant::now();
            let mut debounce = CandidateDebounce::default();
            debounce.schedule(started);
            let refresh = ActiveRefresh {
                id: 7,
                deadline: started + Duration::from_millis(150),
                preedit_utf16: "shu".encode_utf16().collect(),
            };
            let view = SessionView {
                composing: true,
                preedit_utf16: "shu".encode_utf16().collect(),
                cursor_utf16: 3,
                commit_utf16: None,
                end_composition: false,
                candidates_selectable: false,
                candidates: Vec::new(),
            };
            assert!(refresh_result_is_current(
                1,
                &refresh,
                true,
                1,
                Some(&refresh),
                &debounce,
                Some(&view),
            ));

            let appended_view = SessionView {
                preedit_utf16: "shua".encode_utf16().collect(),
                cursor_utf16: 4,
                ..view.clone()
            };
            assert!(!refresh_result_is_current(
                1,
                &refresh,
                true,
                1,
                Some(&refresh),
                &debounce,
                Some(&appended_view),
            ));
            let ended_view = SessionView {
                composing: false,
                ..view.clone()
            };
            assert!(!refresh_result_is_current(
                1,
                &refresh,
                true,
                1,
                Some(&refresh),
                &debounce,
                Some(&ended_view),
            ));
        }

    };
}
