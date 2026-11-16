macro_rules! yivacy_tests {
    (extensions) => {
        use super::*;
        use crate::num_mode::NumModeProvider;
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        use yivacy_types::ErrorCode;

        #[test]
        fn emoji_table_builtin_overrides_and_validation_work() {
            let builtin = EmojiTable::builtin();
            assert!(builtin.codes().any(|(code, vals)| code == "kaixin" && vals.iter().any(|v| v.emoji == "😊")));

            let user_json = r#"[{"codes":["custom"],"emoji":"🎯","label":"target"}]"#;
            let merged = EmojiTable::from_json(r#"[{"codes":["base"],"emoji":"🌟","label":null}]"#, Some(user_json)).unwrap();
            assert_eq!(merged.lookup("custom")[0].emoji, "🎯");
            assert_eq!(merged.lookup("base")[0].emoji, "🌟");

            assert!(EmojiTable::from_json("not json", None).is_err());
        }

        #[test]
        fn mode_registry_time_and_num_providers_format_and_respect_cancellation() {
            let mut registry = ModeRegistry::new();
            let time = Arc::new(TimeModeProvider::new(|| LocalDateTime {
                year: 2026,
                month: 4,
                day: 15,
                weekday: 3,
                hour: 14,
                minute: 5,
                second: 9,
                utc_offset_minutes: 480,
                unix_seconds: 1_776_233_109,
            }));
            registry.register("time", Arc::clone(&time) as Arc<dyn ModeProvider>).unwrap();
            registry.register("num", Arc::new(NumModeProvider)).unwrap();

            assert_eq!(registry.register("", Arc::new(NumModeProvider)).unwrap_err().code(), ErrorCode::InvalidInput);
            assert_eq!(registry.register("bad\\cmd", Arc::new(NumModeProvider)).unwrap_err().code(), ErrorCode::InvalidInput);
            assert_eq!(registry.register("num", Arc::new(NumModeProvider)).unwrap_err().code(), ErrorCode::InvalidInput);

            let time_hits = time.query("", None).unwrap();
            assert!(time_hits.iter().any(|c| c.text.contains("2026")));
            assert!(time_hits.iter().any(|c| c.text.contains("14:05")));

            let num_hits = NumModeProvider.query("yibaiershisanyuan", None).unwrap();
            assert!(num_hits.iter().any(|c| c.text == "壹佰贰拾叁元整"));
            let dec_hits = NumModeProvider.query("ershi'dian'wu", None).unwrap();
            assert!(dec_hits.iter().any(|c| c.text == "贰拾点伍"));

            let cancelled = AtomicBool::new(true);
            assert!(NumModeProvider.query("123", Some(&cancelled)).unwrap().is_empty());
            assert!(time.query("", Some(&cancelled)).unwrap().is_empty());
        }
    };
    (session) => {
        use super::*;
        use crate::extensions::{
            EmojiTable, ExtensionResources, LocalDateTime, ModeRegistry,
            OpenCcProfile, TeardownPolicy, TimeModeProvider,
        };
        use crate::key_routing::{
            KeyCandidateViewport, KeyDisposition, KeyEffect, KeyEventPhase, KeyInputEvent,
            KeyRoutingContext,
        };
        use crate::num_mode::NumModeProvider;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        use std::sync::{Arc, Mutex};
        use yivacy_dict::{DictionaryEntry, MemoryDictionary};
        use yivacy_rules::{
            CandidateNav, EngineParameters, ExtensionConfig, InputMode, KeyMapping,
            KeyMappingTrigger, KeyModifiers, KeyOutput, KeyPattern, LearningParameters, key_codes,
        };
        use yivacy_types::{
            Action, CandidateSource, ErrorCode, KeyStroke, LearningEvent, LearningSink,
            SnapshotStatus, MAX_PREEDIT_UTF16,
        };
        use yivacy_user::LearningStore;

        struct TempDb(std::path::PathBuf);
        impl TempDb {
            fn new(label: &str) -> Self {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let path = std::env::temp_dir().join(format!(
                    "yivacy-engine-{label}-{}-{}.db",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                Self(path)
            }
            fn path(&self) -> &std::path::Path { &self.0 }
        }
        impl Drop for TempDb {
            fn drop(&mut self) {
                for ext in ["db", "db-wal", "db-shm"] {
                    let _ = std::fs::remove_file(self.0.with_extension(ext));
                }
            }
        }

        #[derive(Default)]
        struct RecordingSink {
            events: Mutex<Vec<LearningEvent>>,
        }
        impl RecordingSink {
            fn take(&self) -> Vec<LearningEvent> {
                std::mem::take(&mut *self.events.lock().unwrap())
            }
        }
        impl LearningSink for RecordingSink {
            fn record(&self, event: LearningEvent) -> bool {
                self.events.lock().unwrap().push(event);
                true
            }
        }

        fn make_engine<S: LearningSink + 'static>(sink: Arc<S>, config: ExtensionConfig) -> Engine {
            let dict = MemoryDictionary::new([
                DictionaryEntry {
                    text: "你".into(),
                    code: "ni".into(),
                    syllables: vec!["ni".into()],
                    reading_is_authoritative: true,
                    weight: 1_000,
                },
                DictionaryEntry {
                    text: "好".into(),
                    code: "hao".into(),
                    syllables: vec!["hao".into()],
                    reading_is_authoritative: true,
                    weight: 1_000,
                },
                DictionaryEntry {
                    text: "泥嚎".into(),
                    code: "nihao".into(),
                    syllables: vec!["ni".into(), "hao".into()],
                    reading_is_authoritative: true,
                    weight: 100,
                },
                DictionaryEntry {
                    text: "你好".into(),
                    code: "nihao".into(),
                    syllables: vec!["ni".into(), "hao".into()],
                    reading_is_authoritative: true,
                    weight: 200,
                },
                DictionaryEntry {
                    text: "汉语".into(),
                    code: "hanyu".into(),
                    syllables: vec!["han".into(), "yu".into()],
                    reading_is_authoritative: true,
                    weight: 2_000,
                },
                DictionaryEntry {
                    text: "开心".into(),
                    code: "kaixin".into(),
                    syllables: vec!["kai".into(), "xin".into()],
                    reading_is_authoritative: true,
                    weight: 1_000,
                },
            ]);
            let mut registry = ModeRegistry::new();
            registry
                .register(
                    "time",
                    Arc::new(TimeModeProvider::new(|| LocalDateTime {
                        year: 2026,
                        month: 4,
                        day: 15,
                        weekday: 3,
                        hour: 9,
                        minute: 30,
                        second: 0,
                        utc_offset_minutes: 480,
                        unix_seconds: 1_776_216_600,
                    })),
                )
                .unwrap();
            registry.register("num", Arc::new(NumModeProvider)).unwrap();
            let resources = Arc::new(ExtensionResources::new(EmojiTable::builtin(), registry));
            Engine::from_parameters(dict, EngineParameters::default())
                .unwrap()
                .with_extension_resources(resources, config)
                .with_learning_sink(sink)
        }

        #[test]
        fn session_lifecycle_limits_opencc_projection_and_thread_guard() {
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(
                Arc::clone(&sink),
                ExtensionConfig {
                    emoji_enabled: false,
                    opencc_profile: OpenCcProfile::S2t,
                },
            );
            let mut session = engine.new_session();
            assert_eq!(session.snapshot().status, SnapshotStatus::Idle);

            let res = session.handle(Action::InsertText("hanyu".into())).unwrap();
            assert_eq!(res.snapshot.status, SnapshotStatus::CandidateVisible);
            let s2t_id = res.snapshot.candidates.iter().find(|c| c.text == "漢語").unwrap().id;
            assert_eq!(session.teardown_policy(), TeardownPolicy::CommitPreedit);

            // Commit OpenCC-projected candidate still records canonical Simplified token text.
            let committed = session.commit_candidate(s2t_id).unwrap();
            assert_eq!(committed.committed.unwrap().text, "漢語");
            let events = sink.take();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].text, "汉语");

            // UTF-16 cursor movement, Delete, Cancel, and MAX_PREEDIT_UTF16 overflow guard.
            session.handle(Action::InsertText("ab".into())).unwrap();
            let moved = session.handle(Action::MoveCursor { delta: -1 }).unwrap();
            assert_eq!(moved.snapshot.cursor_utf16, 1);
            let _ = session.handle(Action::Delete).unwrap();
            assert_eq!(session.snapshot().preedit, "a");

            let oversized = "a".repeat(MAX_PREEDIT_UTF16 + 1);
            assert_eq!(
                session.handle(Action::InsertText(oversized)).unwrap_err().code(),
                ErrorCode::InputTooLong
            );
            assert_eq!(session.snapshot().preedit, "a");
            let cancelled = session.handle(Action::Cancel).unwrap();
            assert_eq!(cancelled.snapshot.status, SnapshotStatus::Idle);

            // Cross-thread usage returns InvalidHandle.
            let cross_thread = std::thread::spawn(move || session.handle(Action::Cancel));
            assert_eq!(cross_thread.join().unwrap().unwrap_err().code(), ErrorCode::InvalidHandle);
        }

        #[test]
        fn partial_selection_undo_changed_default_signal_and_learning_store_work() {
            let db = TempDb::new("session-learn");
            let store = Arc::new(
                LearningStore::open_with_parameters(db.path(), LearningParameters::DEFAULT).unwrap(),
            );
            let engine = make_engine(
                Arc::clone(&store),
                ExtensionConfig::default(),
            );
            let mut session = engine.new_session();

            // Partial selection locks "你", leaving "hao" composing; Backspace at cursor 0 undoes it.
            let res = session.handle(Action::InsertText("nihao".into())).unwrap();
            let ni_id = res.snapshot.candidates.iter().find(|c| c.text == "你").unwrap().id;
            let partial = session.select_candidate_deferred(ni_id).unwrap();
            assert_eq!(partial.snapshot.preedit, "你hao");
            session.handle(Action::MoveCursor { delta: -3 }).unwrap();
            let undone = session.handle(Action::Backspace).unwrap();
            assert_eq!(undone.snapshot.preedit, "nihao");

            // Selecting low-weight "泥嚎" (rank > 0) records changed_default and boosts it to rank 0.
            let refreshed = session.refresh_candidates().unwrap();
            assert_ne!(refreshed.snapshot.candidates[0].text, "泥嚎");
            let target = refreshed
                .snapshot
                .candidates
                .iter()
                .find(|c| c.text == "泥嚎")
                .unwrap()
                .id;
            let committed = session.commit_candidate(target).unwrap();
            assert_eq!(committed.committed.unwrap().text, "泥嚎");
            store.flush().unwrap();

            let again = session.handle(Action::InsertText("nihao".into())).unwrap();
            assert_eq!(again.snapshot.candidates[0].text, "泥嚎");
        }

        #[test]
        fn deferred_query_cancellation_and_stale_revision_reject_stale_results() {
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(sink, ExtensionConfig::default());
            let mut session = engine.new_session();

            let edit1 = session.edit_with_change(Action::InsertText("ni".into())).unwrap();
            assert!(!edit1.candidates_changed);
            assert!(!session.candidates_current());

            let cancel1 = Arc::new(AtomicBool::new(false));
            let query1 = session.prepare_candidate_query(Arc::clone(&cancel1)).unwrap();
            let stale_result = query1.run().unwrap().unwrap();

            // A newer edit invalidates/cancels previous revision before stale_result is applied.
            let cancel2 = Arc::new(AtomicBool::new(false));
            let _query2 = session.prepare_candidate_query(Arc::clone(&cancel2)).unwrap();
            assert!(cancel1.load(Ordering::Acquire));

            let edit2 = session.edit_with_change(Action::InsertText("hao".into())).unwrap();
            assert!(!edit2.candidates_changed);
            assert!(session.apply_candidate_query(stale_result).unwrap().is_none());

            // Pre-cancelled refresh_candidates_cancellable returns None cleanly.
            let precancelled = AtomicBool::new(true);
            assert!(session.refresh_candidates_cancellable(&precancelled).unwrap().is_none());
        }

        #[test]
        fn key_routing_tap_chord_alternating_quotes_and_pending_navigation() {
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(sink, ExtensionConfig::default());
            let mappings = vec![
                KeyMapping {
                    key: KeyPattern {
                        virtual_key: key_codes::VK_SHIFT,
                        scan_code: None,
                        extended: None,
                        unicode: None,
                        modifiers: KeyModifiers(0),
                        input_mode: None,
                        when_composing: None,
                    },
                    trigger: KeyMappingTrigger::Tap,
                    output: KeyOutput::ToggleInputMode,
                },
                KeyMapping {
                    key: KeyPattern {
                        virtual_key: key_codes::VK_OEM_7,
                        scan_code: None,
                        extended: None,
                        unicode: None,
                        modifiers: KeyModifiers(0),
                        input_mode: Some(InputMode::Chinese),
                        when_composing: None,
                    },
                    trigger: KeyMappingTrigger::Down,
                    output: KeyOutput::AlternateTextAfterComposition {
                        first: "“".into(),
                        second: "”".into(),
                    },
                },
                KeyMapping {
                    key: KeyPattern {
                        virtual_key: key_codes::VK_SPACE,
                        scan_code: None,
                        extended: None,
                        unicode: Some(' '),
                        modifiers: KeyModifiers(0),
                        input_mode: None,
                        when_composing: Some(true),
                    },
                    trigger: KeyMappingTrigger::Down,
                    output: KeyOutput::Commit,
                },
                KeyMapping {
                    key: KeyPattern {
                        virtual_key: key_codes::VK_RIGHT,
                        scan_code: None,
                        extended: None,
                        unicode: None,
                        modifiers: KeyModifiers(0),
                        input_mode: None,
                        when_composing: Some(true),
                    },
                    trigger: KeyMappingTrigger::Down,
                    output: KeyOutput::Navigate {
                        nav: CandidateNav::Move { delta: 1 },
                    },
                },
            ];
            let mut session = engine.new_session_with_key_mappings(mappings);
            let ctx = KeyRoutingContext {
                input_mode: InputMode::Chinese,
                viewport: None,
                navigation_pending: false,
            };

            let shift = KeyStroke {
                virtual_key: key_codes::VK_SHIFT,
                scan_code: key_codes::SC_LSHIFT,
                ..KeyStroke::text('\0')
            };
            let shift_down = KeyStroke { unicode: None, ..shift };

            // Tap Shift alone toggles input mode on KeyUp.
            let down = session
                .route_key_event(KeyInputEvent { phase: KeyEventPhase::Down, stroke: shift_down }, &ctx)
                .unwrap();
            assert!(matches!(down, KeyRouteOutcome::Decision(ref d) if d.disposition == KeyDisposition::PassThrough && d.effect.is_none()));
            let up = session
                .route_key_event(KeyInputEvent { phase: KeyEventPhase::Up, stroke: shift_down }, &ctx)
                .unwrap();
            assert!(matches!(up, KeyRouteOutcome::Decision(ref d) if d.effect == Some(KeyEffect::ToggleInputMode)));

            // Chorded Shift + A cancels tap gesture.
            let _ = session.route_key_event(KeyInputEvent { phase: KeyEventPhase::Down, stroke: shift_down }, &ctx).unwrap();
            let chord_a = KeyStroke {
                virtual_key: key_codes::VK_A,
                unicode: Some('A'),
                modifiers: KeyModifiers(KeyModifiers::SHIFT),
                ..KeyStroke::text('A')
            };
            let _ = session.route_key_event(KeyInputEvent { phase: KeyEventPhase::Down, stroke: chord_a }, &ctx).unwrap();
            let shift_up = session
                .route_key_event(KeyInputEvent { phase: KeyEventPhase::Up, stroke: shift_down }, &ctx)
                .unwrap();
            assert!(matches!(shift_up, KeyRouteOutcome::Decision(ref d) if d.effect.is_none()));

            // Alternating quotes emit “ then ” cleanly.
            let quote = KeyStroke { virtual_key: key_codes::VK_OEM_7, unicode: Some('\''), ..KeyStroke::text('\'') };
            let q1 = session.route_key_event(KeyInputEvent { phase: KeyEventPhase::Down, stroke: quote }, &ctx).unwrap();
            assert!(matches!(q1, KeyRouteOutcome::Decision(ref d) if d.snapshot.as_ref().and_then(|s| s.committed.as_ref()).is_some_and(|c| c.text == "“")));
            let q2 = session.route_key_event(KeyInputEvent { phase: KeyEventPhase::Down, stroke: quote }, &ctx).unwrap();
            assert!(matches!(q2, KeyRouteOutcome::Decision(ref d) if d.snapshot.as_ref().and_then(|s| s.committed.as_ref()).is_some_and(|c| c.text == "”")));

            // Navigation dispatches immediately; candidate-requiring Commit awaits candidates
            // when navigation_pending == false, and suppresses waiting when navigation_pending == true.
            session.handle(Action::Cancel).unwrap();
            session.edit(Action::InsertText("nihao".into())).unwrap();
            let right = KeyStroke { virtual_key: key_codes::VK_RIGHT, unicode: None, modifiers: KeyModifiers(0), ..KeyStroke::text('\0') };
            let nav_res = session.route_key_event(
                KeyInputEvent { phase: KeyEventPhase::Down, stroke: right },
                &KeyRoutingContext {
                    input_mode: InputMode::Chinese,
                    viewport: Some(KeyCandidateViewport { visible_ids: vec![], selected_id: None }),
                    navigation_pending: false,
                },
            ).unwrap();
            assert!(matches!(
                nav_res,
                KeyRouteOutcome::Decision(ref d)
                    if d.disposition == KeyDisposition::Consume
                        && d.effect == Some(KeyEffect::Navigate { nav: CandidateNav::Move { delta: 1 } })
            ));

            let space = KeyStroke { virtual_key: key_codes::VK_SPACE, unicode: Some(' '), modifiers: KeyModifiers(0), ..KeyStroke::text(' ') };
            let suppressed = session.route_key_event(
                KeyInputEvent { phase: KeyEventPhase::Down, stroke: space },
                &KeyRoutingContext {
                    input_mode: InputMode::Chinese,
                    viewport: None,
                    navigation_pending: true,
                },
            ).unwrap();
            assert!(matches!(suppressed, KeyRouteOutcome::Decision(_)));

            session.handle(Action::Cancel).unwrap();
            session.edit(Action::InsertText("nihao".into())).unwrap();
            match session.route_key_event(
                KeyInputEvent { phase: KeyEventPhase::Down, stroke: space },
                &KeyRoutingContext {
                    input_mode: InputMode::Chinese,
                    viewport: None,
                    navigation_pending: false,
                },
            ).unwrap() {
                KeyRouteOutcome::PendingQuery { query, continuation } => {
                    let result = query.run().unwrap();
                    let resumed = session.resume_key_route(result, continuation).unwrap();
                    assert!(matches!(
                        resumed,
                        KeyRouteOutcome::Decision(ref d)
                            if d.disposition == KeyDisposition::Consume
                                && d.snapshot.as_ref().and_then(|s| s.committed.as_ref()).is_some_and(|c| c.text == "你好")
                    ));
                }
                other => panic!("expected PendingQuery, got {other:?}"),
            }
        }

        #[test]
        fn extension_modes_teardown_policy_and_emoji_toggle_work_end_to_end() {
            let sink = Arc::new(RecordingSink::default());
            let enabled_engine = make_engine(Arc::clone(&sink), ExtensionConfig::default());
            let mut session = enabled_engine.new_session();

            // Emoji enabled adds emoji candidate alongside normal word.
            let kaixin = session.handle(Action::InsertText("kaixin".into())).unwrap();
            assert!(kaixin.snapshot.candidates.iter().any(|c| c.text == "😊"));
            session.handle(Action::Cancel).unwrap();

            // Extension mode activates CancelComposition teardown and skips learning on commit.
            let time_res = session.handle(Action::InsertText("time\\".into())).unwrap();
            assert_eq!(session.teardown_policy(), TeardownPolicy::CancelComposition);
            assert!(time_res.snapshot.candidates.iter().any(|c| c.source == CandidateSource::Generated));
            let commit_time = session.handle(Action::Commit).unwrap();
            assert!(commit_time.committed.is_some());
            assert!(sink.take().is_empty());

            // Emoji disabled hides emoji entries.
            let disabled_engine = make_engine(
                sink,
                ExtensionConfig {
                    emoji_enabled: false,
                    opencc_profile: OpenCcProfile::Unchanged,
                },
            );
            let mut disabled_session = disabled_engine.new_session();
            let plain = disabled_session.handle(Action::InsertText("kaixin".into())).unwrap();
            assert!(!plain.snapshot.candidates.iter().any(|c| c.text == "😊"));
        }
    };
}
