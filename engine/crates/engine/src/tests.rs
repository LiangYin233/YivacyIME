macro_rules! yivacy_tests {
    (temp_db) => {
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
            fn path(&self) -> &std::path::Path {
                &self.0
            }
        }
        impl Drop for TempDb {
            fn drop(&mut self) {
                for ext in ["db", "db-wal", "db-shm"] {
                    let _ = std::fs::remove_file(self.0.with_extension(ext));
                }
            }
        }
    };
    (test_reranker) => {
        fn open_test_reranker() -> yivacy_lm::NeuralReranker {
            let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
            let dylib = std::env::var_os("ORT_DYLIB_PATH")
                .map(std::path::PathBuf::from)
                .filter(|path| path.is_file())
                .or_else(|| {
                    let staged = root.join("build/onnxruntime/onnxruntime.dll");
                    staged.is_file().then_some(staged)
                });
            let dir = root.join("assets/reranker");
            yivacy_lm::NeuralReranker::open_from_bytes(
                &std::fs::read(dir.join("yivacyime_lm_v6.int8.onnx")).unwrap(),
                &std::fs::read(dir.join("tokenizer.json")).unwrap(),
                &std::fs::read(root.join("tests/fixtures/reranker-linear.json")).unwrap(),
                dylib.as_deref(),
            )
            .unwrap()
        }
    };
    (session) => {
        use super::*;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        use std::sync::{Arc, Mutex};
        use yivacy_dict::{DictionaryEntry, MemoryDictionary};
        use yivacy_extensions::{ExtensionResources, LocalDateTime, OpenCcProfile, TeardownPolicy};
        use yivacy_lm::TextScoringContext;
        use yivacy_rules::{
            key_codes, CandidateNav, CandidateOverrideKind, EngineParameters, ExtensionConfig,
            InputMode, KeyMapping, KeyMappingTrigger as Trigger, KeyModifiers, KeyOutput as Output,
            KeyPattern,
        };
        use yivacy_types::{
            Action, Candidate, CandidateAction, CandidateAttribute, CandidateSource, ErrorCode,
            KeyCandidateViewport, KeyDisposition, KeyEffect, KeyEventPhase, KeyInputEvent,
            KeyRoutingContext, KeyRoutingDecision, KeyStroke, LearningEvent, LearningSink,
            PhraseLearningMode, Snapshot, SnapshotStatus, MAX_COMMIT_UTF16, MAX_PREEDIT_UTF16,
        };
        use yivacy_user::{
            LearningStore, UserDictionaryLayer, UserDictionaryPage, UserDictionarySort,
        };
        yivacy_tests!(temp_db);
        yivacy_tests!(test_reranker);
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
        fn make_engine_with_parameters<S: LearningSink + 'static>(
            sink: Arc<S>,
            config: ExtensionConfig,
            parameters: EngineParameters,
        ) -> Engine {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你", ["ni"], 1_000),
                DictionaryEntry::from_syllables("好", ["hao"], 1_000),
                DictionaryEntry::from_syllables("泥嚎", ["ni", "hao"], 100),
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 200),
                DictionaryEntry::from_syllables("汉语", ["han", "yu"], 2_000),
                DictionaryEntry::from_syllables("开心", ["kai", "xin"], 1_000),
            ]);
            let resources = Arc::new(ExtensionResources::builtin_with_clock(|| LocalDateTime {
                year: 2026,
                month: 4,
                day: 15,
                weekday: 3,
                hour: 9,
                minute: 30,
                second: 0,
                utc_offset_minutes: 480,
                unix_seconds: 1_776_216_600,
            }));
            Engine::from_parameters(dict, parameters)
                .unwrap()
                .with_extension_resources(resources, config)
                .with_learning_sink(sink)
        }
        fn make_engine<S: LearningSink + 'static>(sink: Arc<S>, config: ExtensionConfig) -> Engine {
            make_engine_with_parameters(sink, config, EngineParameters::default())
        }
        fn candidate<'a>(snapshot: &'a Snapshot, text: &str) -> &'a Candidate {
            snapshot
                .candidates
                .iter()
                .find(|candidate| candidate.text == text)
                .unwrap_or_else(|| panic!("missing candidate {text}"))
        }
        #[test]
        fn preview_is_read_only_and_commit_current_learns_once() {
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(sink.clone(), ExtensionConfig::default());
            let mut session = engine.new_session();
            let _ = session.edit(Action::InsertText("nihao".into())).unwrap();
            let before = session.snapshot().clone();
            assert_eq!(session.interrupt_preview(true).unwrap(), "nihao");
            assert_eq!(&before, session.snapshot());
            assert!(!session.candidates_current());
            let _ = session.refresh_candidates().unwrap();
            let before = session.snapshot().clone();
            assert_eq!(session.interrupt_preview(false).unwrap(), "nihao");
            assert_eq!(session.interrupt_preview(true).unwrap(), before.candidates[0].text);
            assert_eq!(&before, session.snapshot());
            assert!(sink.take().is_empty());
            let committed = session.commit_current().unwrap().snapshot;
            assert_eq!(committed.generation, before.generation + 1);
            assert_eq!(sink.take().len(), 1);
            let _ = session.edit(Action::InsertText("nihao".into())).unwrap();
            let generation = session.snapshot().generation;
            let stale = session.commit_current().unwrap().snapshot;
            assert_eq!(stale.generation, generation + 1);
            assert_eq!(stale.committed.as_ref().unwrap().text, committed.committed.as_ref().unwrap().text);
            assert_eq!(sink.take().len(), 1);
        }

        fn candidate_id(snapshot: &Snapshot, text: &str) -> u32 {
            candidate(snapshot, text).id
        }
        fn page(
            store: &LearningStore,
            layer: UserDictionaryLayer,
            search: &str,
        ) -> UserDictionaryPage {
            store
                .dictionary_page(
                    layer,
                    0,
                    16,
                    UserDictionarySort::Alphabetical,
                    search.to_owned(),
                )
                .unwrap()
        }
        fn frequency_of(page: &UserDictionaryPage, text: &str) -> Option<u64> {
            page.entries
                .iter()
                .find(|entry| entry.text == text)
                .and_then(|entry| entry.frequency)
        }
        fn frequency_page(store: &LearningStore) -> UserDictionaryPage {
            page(store, UserDictionaryLayer::Frequency, "")
        }
        fn permanent_page(store: &LearningStore) -> UserDictionaryPage {
            page(store, UserDictionaryLayer::Permanent, "")
        }
        fn mapping(
            virtual_key: u16,
            unicode: Option<char>,
            input_mode: Option<InputMode>,
            when_composing: Option<bool>,
            trigger: Trigger,
            output: Output,
        ) -> KeyMapping {
            KeyMapping {
                key: KeyPattern {
                    virtual_key,
                    scan_code: None,
                    extended: None,
                    unicode,
                    modifiers: KeyModifiers(0),
                    input_mode,
                    when_composing,
                },
                trigger,
                output,
            }
        }
        fn tap_mapping(virtual_key: u16, output: Output) -> KeyMapping {
            mapping(virtual_key, None, None, None, Trigger::Tap, output)
        }
        fn down_mapping(
            virtual_key: u16,
            unicode: Option<char>,
            input_mode: Option<InputMode>,
            when_composing: Option<bool>,
            output: Output,
        ) -> KeyMapping {
            mapping(
                virtual_key,
                unicode,
                input_mode,
                when_composing,
                Trigger::Down,
                output,
            )
        }
        fn committed_text(decision: &KeyRoutingDecision) -> Option<&str> {
            decision
                .snapshot
                .as_ref()?
                .committed
                .as_ref()
                .map(|commit| commit.text.as_str())
        }
        fn viewport(
            generation: u64,
            page_start: u32,
            page_len: u16,
            selected_index: Option<u32>,
        ) -> KeyCandidateViewport {
            KeyCandidateViewport {
                generation,
                page_start,
                page_len,
                selected_index,
            }
        }
        fn key_down(stroke: KeyStroke) -> KeyInputEvent {
            KeyInputEvent {
                phase: KeyEventPhase::Down,
                stroke,
            }
        }
        fn key_up(stroke: KeyStroke) -> KeyInputEvent {
            KeyInputEvent {
                phase: KeyEventPhase::Up,
                stroke,
            }
        }
        fn route(
            session: &mut Session,
            event: KeyInputEvent,
            ctx: &KeyRoutingContext,
        ) -> KeyRoutingDecision {
            session.route_key_event(event, ctx).unwrap()
        }
        fn text_stroke(virtual_key: u16, unicode: char) -> KeyStroke {
            KeyStroke {
                virtual_key,
                unicode: Some(unicode),
                ..KeyStroke::text(unicode)
            }
        }
        fn insert(session: &mut Session, text: &str) -> Arc<Snapshot> {
            session.handle(Action::InsertText(text.to_owned())).unwrap().snapshot
        }
        fn commit(session: &mut Session) -> Arc<Snapshot> {
            session.handle(Action::Commit).unwrap().snapshot
        }
        fn commit_text(session: &mut Session, text: &str) -> Arc<Snapshot> {
            session.handle(Action::CommitText(text.to_owned())).unwrap().snapshot
        }
        fn cancel(session: &mut Session) -> Arc<Snapshot> {
            session.handle(Action::Cancel).unwrap().snapshot
        }
        fn reset(session: &mut Session) -> Arc<Snapshot> {
            session.handle(Action::Reset).unwrap().snapshot
        }
        fn backspace(session: &mut Session) -> Arc<Snapshot> {
            session.handle(Action::Backspace).unwrap().snapshot
        }
        fn move_cursor(session: &mut Session, delta: i32) -> Arc<Snapshot> {
            session.handle(Action::MoveCursor { delta }).unwrap().snapshot
        }
        fn refresh(session: &mut Session) -> Arc<Snapshot> {
            session.refresh_candidates().unwrap().snapshot
        }
        fn select(session: &mut Session, candidate_id: u32) -> Arc<Snapshot> {
            session.commit_candidate(candidate_id).unwrap().snapshot
        }
        fn apply_action(
            session: &mut Session,
            candidate_id: u32,
            action: CandidateAction,
        ) -> yivacy_types::CandidateActionOutcome {
            session
                .apply_candidate_action(candidate_id, action)
                .unwrap()
        }
        fn adjust(session: &mut Session, candidate_id: u32, delta: i64) {
            apply_action(
                session,
                candidate_id,
                CandidateAction::AdjustCount { delta },
            );
        }
        fn delete_user_entry(
            session: &mut Session,
            candidate_id: u32,
        ) -> yivacy_types::CandidateActionOutcome {
            apply_action(session, candidate_id, CandidateAction::DeleteUserEntry)
        }
        fn chinese_context() -> KeyRoutingContext {
            KeyRoutingContext {
                input_mode: InputMode::Chinese,
                ..KeyRoutingContext::default()
            }
        }
        fn commit_after_mapping(virtual_key: u16, text: &str) -> KeyMapping {
            mapping(
                virtual_key,
                None,
                Some(InputMode::Chinese),
                None,
                Trigger::Down,
                Output::CommitTextAfterComposition {
                    text: text.to_owned(),
                },
            )
        }
        #[test]
        fn session_lifecycle_limits_opencc_projection_and_thread_guard() {
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(
                Arc::clone(&sink),
                ExtensionConfig {
                    emoji_enabled: false,
                    symbol_enabled: false,
                    opencc_profile: OpenCcProfile::S2t,
                },
            );
            let mut session = engine.new_session();
            assert_eq!(session.snapshot().status, SnapshotStatus::Idle);
            let res = insert(&mut session, "hanyu");
            assert_eq!(res.status, SnapshotStatus::CandidateVisible);
            let committed = select(&mut session, candidate_id(&res, "漢語"));
            assert_eq!(committed.committed.as_ref().unwrap().text, "漢語");
            let events = sink.take();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].text, "汉语");
            assert_eq!(session.teardown_policy(), TeardownPolicy::CommitPreedit);
            insert(&mut session, "ab");
            let moved = move_cursor(&mut session, -1);
            assert_eq!(moved.cursor_utf16, 1);
            let _ = session.handle(Action::Delete).unwrap();
            assert_eq!(session.snapshot().preedit, "a");
            let oversized = "a".repeat(MAX_PREEDIT_UTF16 + 1);
            assert_eq!(
                session
                    .handle(Action::InsertText(oversized))
                    .unwrap_err()
                    .code(),
                ErrorCode::InputTooLong
            );
            assert_eq!(session.snapshot().preedit, "a");
            let cancelled = cancel(&mut session);
            assert_eq!(cancelled.status, SnapshotStatus::Idle);
            let cross_thread = std::thread::spawn(move || session.handle(Action::Cancel));
            assert_eq!(
                cross_thread.join().unwrap().unwrap_err().code(),
                ErrorCode::InvalidHandle
            );
        }
        #[test]
        fn opencc_profiles_project_candidate_text_annotation_and_commit() {
            for (profile, text, annotation) in [
                (OpenCcProfile::Unchanged, "软件", "内存条"),
                (OpenCcProfile::S2t, "軟件", "內存條"),
                (OpenCcProfile::S2tw, "軟件", "內存條"),
                (OpenCcProfile::S2twp, "軟體", "記憶體條"),
                (OpenCcProfile::S2hk, "軟件", "內存條"),
            ] {
                let dictionary = MemoryDictionary::new([DictionaryEntry::from_syllables(
                    "软件",
                    ["ruan", "jian"],
                    1_000,
                )
                .with_annotation("内存条")]);
                let engine = Engine::from_parameters(dictionary, EngineParameters::default())
                    .unwrap()
                    .with_extension_resources(
                        Arc::new(ExtensionResources::builtin()),
                        ExtensionConfig {
                            opencc_profile: profile,
                            ..ExtensionConfig::default()
                        },
                    );
                let mut session = engine.new_session();
                let snapshot = insert(&mut session, "ruanjian");
                let candidate = &snapshot.candidates[0];
                assert_eq!(candidate.text, text, "{profile:?}");
                assert_eq!(
                    candidate.annotation.as_deref(),
                    Some(annotation),
                    "{profile:?}"
                );
                let snapshot = commit(&mut session);
                assert_eq!(
                    snapshot.committed.as_ref().unwrap().text,
                    text,
                    "{profile:?}"
                );
            }
        }
        #[test]
        fn partial_selection_undo_changed_default_signal_and_learning_store_work() {
            let db = TempDb::new("session-learn");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let mut session =
                make_engine(Arc::clone(&store), ExtensionConfig::default()).new_session();
            store.merge_json(r#"{"entries":[{"layer":"permanent","code":"nihao","text":"你好","reading":["ni","hao"],"frequency":1,"effective_frequency":1}],"context_bigrams":[]}"#.as_bytes()).unwrap();
            let res = insert(&mut session, "nihao");
            let ni_id = candidate_id(&res, "你");
            let long_suffix = "x".repeat(MAX_COMMIT_UTF16);
            assert_eq!(
                session
                    .commit_candidate_with_suffix(ni_id, &long_suffix)
                    .unwrap_err()
                    .code(),
                ErrorCode::ResourceLimit
            );
            assert!(session.candidates_current());
            assert_eq!(session.snapshot().preedit, "nihao");
            let partial = session.commit_candidate_with_suffix(ni_id, "").unwrap().snapshot;
            assert_eq!(partial.preedit, "你hao");
            assert!(!session.candidates_current());
            move_cursor(&mut session, -3);
            assert_eq!(backspace(&mut session).preedit, "nihao");
            let res = refresh(&mut session);
            let partial = session
                .select_candidate_deferred(candidate_id(&res, "你"))
                .unwrap().snapshot;
            assert_eq!(partial.preedit, "你hao");
            move_cursor(&mut session, -3);
            assert_eq!(backspace(&mut session).preedit, "nihao");
            let refreshed = refresh(&mut session);
            assert_ne!(refreshed.candidates[0].text, "泥嚎");
            select(&mut session, candidate_id(&refreshed, "泥嚎"));
            store.flush().unwrap();
            let again = insert(&mut session, "nihao");
            assert_eq!(again.candidates[0].text, "泥嚎");
            cancel(&mut session);
            assert_eq!(
                (
                    frequency_page(&store).total_count,
                    permanent_page(&store).total_count,
                ),
                (1, 1)
            );
            let composed = insert(&mut session, "nihaohanyu");
            let composed_candidate = candidate(&composed, "你好汉语");
            assert!(!composed_candidate.has_attribute(CandidateAttribute::User));
            select(&mut session, composed_candidate.id);
            store.flush().unwrap();
            let frequency = frequency_page(&store);
            assert_eq!(frequency.total_count, 2, "entries: {:?}", frequency.entries);
            assert_eq!(frequency_of(&frequency, "你好"), None);
            assert_eq!(frequency_of(&frequency, "汉语"), Some(1));
            assert!(frequency
                .entries
                .iter()
                .all(|entry| !entry.probation && entry.text != "你好汉语"));
            let permanent = page(&store, UserDictionaryLayer::Permanent, "你好汉语");
            assert_eq!(permanent.total_count, 1);
            assert_eq!(permanent.entries[0].frequency, Some(1));
            assert!(permanent.entries[0].probation);
            let permanent_all = permanent_page(&store);
            assert_eq!(permanent_all.total_count, 2);
            assert_eq!(frequency_of(&permanent_all, "你好"), Some(2));
            let typed = insert(&mut session, "nihaokaixinhanyu");
            let step = select(&mut session, candidate_id(&typed, "你好"));
            let step = select(&mut session, candidate_id(&step, "开心"));
            let done = select(&mut session, candidate_id(&step, "汉语"));
            assert_eq!(done.committed.as_ref().unwrap().text, "你好开心汉语");
            store.flush().unwrap();
            let frequency = frequency_page(&store);
            assert_eq!(frequency.total_count, 3);
            assert_eq!(
                (
                    frequency_of(&frequency, "你好"),
                    frequency_of(&frequency, "开心"),
                    frequency_of(&frequency, "汉语"),
                ),
                (None, Some(1), Some(2))
            );
            let permanent = page(&store, UserDictionaryLayer::Permanent, "你好开心汉语");
            assert_eq!(permanent.entries[0].frequency, Some(1));
            assert!(permanent.entries[0].probation);
            for expected in [2, 3, 4] {
                let typed = insert(&mut session, "nihaokaixinhanyu");
                select(&mut session, candidate_id(&typed, "你好开心汉语"));
                store.flush().unwrap();
                let permanent = page(&store, UserDictionaryLayer::Permanent, "你好开心汉语");
                assert_eq!(permanent.total_count, 1);
                assert_eq!(permanent.entries[0].frequency, Some(expected));
                assert_eq!(permanent.entries[0].probation, expected < 3);
            }
            let frequency = frequency_page(&store);
            assert_eq!(frequency.total_count, 3);
            assert_eq!(frequency_of(&frequency, "你好开心汉语"), None);
            let before = frequency_of(&permanent_page(&store), "你好").unwrap();
            let word = insert(&mut session, "nihao");
            let user_word = candidate(&word, "你好");
            assert!(user_word.has_attribute(CandidateAttribute::User));
            select(&mut session, user_word.id);
            store.flush().unwrap();
            assert_eq!(frequency_of(&permanent_page(&store), "你好"), Some(before + 1));
            assert_eq!(frequency_page(&store), frequency);
            assert_eq!(frequency_of(&frequency, "你好"), None);
        }
        #[test]
        fn direct_non_default_selection_auto_learns_short_phrases_only() {
            let sink = Arc::new(RecordingSink::default());
            let mut session =
                make_engine(Arc::clone(&sink), ExtensionConfig::default()).new_session();
            let take = || {
                let mut events = sink.take();
                assert_eq!(events.len(), 1);
                events.pop().unwrap()
            };
            let non_default_id = |snapshot: &Snapshot, text: &str| {
                let index = snapshot
                    .candidates
                    .iter()
                    .position(|candidate| candidate.text == text)
                    .unwrap();
                assert!(index > 0, "{text} must not be the default candidate");
                snapshot.candidates[index].id
            };
            let expect = |text: &str, mode: PhraseLearningMode, changed: bool| {
                let event = take();
                assert_eq!(event.text, text);
                assert_eq!(event.phrase_mode, mode);
                assert_eq!(event.changed_default, changed);
            };
            let snap = insert(&mut session, "nihaohanyu");
            assert_eq!(snap.candidates[0].text, "你好汉语");
            select(&mut session, snap.candidates[0].id);
            expect("你好汉语", PhraseLearningMode::ContextOnly, false);
            let snap = insert(&mut session, "nihaohanyu");
            select(&mut session, non_default_id(&snap, "泥嚎汉语"));
            expect("泥嚎汉语", PhraseLearningMode::PromoteWhenMature, true);
            let snap = insert(&mut session, "nihaokaixinhanyu");
            select(&mut session, non_default_id(&snap, "泥嚎开心汉语"));
            expect("泥嚎开心汉语", PhraseLearningMode::ContextOnly, true);
            let step = insert(&mut session, "nihaokaixinhanyu");
            let step = select(&mut session, candidate_id(&step, "你好"));
            let step = select(&mut session, candidate_id(&step, "开心"));
            select(&mut session, candidate_id(&step, "汉语"));
            let event = take();
            assert_eq!(event.text, "你好开心汉语");
            assert_eq!(event.phrase_mode, PhraseLearningMode::PromoteWhenMature);
            let db = TempDb::new("direct-non-default-learn");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let mut session =
                make_engine(Arc::clone(&store), ExtensionConfig::default()).new_session();
            let no_phrase = |store: &LearningStore, text: &str| {
                assert!(!frequency_page(store)
                    .entries
                    .iter()
                    .any(|entry| entry.text == text));
                assert_eq!(permanent_page(store).total_count, 0);
            };
            let snap = insert(&mut session, "nihaohanyu");
            select(&mut session, snap.candidates[0].id);
            store.flush().unwrap();
            no_phrase(&store, "你好汉语");
            let snap = insert(&mut session, "nihaokaixinhanyu");
            select(&mut session, non_default_id(&snap, "泥嚎开心汉语"));
            store.flush().unwrap();
            no_phrase(&store, "泥嚎开心汉语");
            let db_short = TempDb::new("direct-non-default-short");
            let store_short = Arc::new(LearningStore::open(db_short.path()).unwrap());
            let mut session_short =
                make_engine(Arc::clone(&store_short), ExtensionConfig::default()).new_session();
            let snap = insert(&mut session_short, "nihaohanyu");
            select(&mut session_short, non_default_id(&snap, "泥嚎汉语"));
            store_short.flush().unwrap();
            assert!(!frequency_page(&store_short)
                .entries
                .iter()
                .any(|entry| entry.text == "泥嚎汉语"));
            let probation = permanent_page(&store_short);
            assert_eq!(probation.total_count, 1);
            assert_eq!(probation.entries[0].text, "泥嚎汉语");
            assert_eq!(probation.entries[0].frequency, Some(1));
            assert!(probation.entries[0].probation);
            let pending = store_short.context_score_snapshot().unwrap();
            assert!(pending.has_learned_phrase("nihaohanyu", "泥嚎汉语"));
            assert!(!pending.is_permanent_phrase("nihaohanyu", "泥嚎汉语"));
            assert_eq!(pending.phrase_bonus_q16("nihaohanyu", "泥嚎汉语"), 0);
            insert(&mut session_short, "nihaohanyu");
            let snap2 = refresh(&mut session_short);
            let composed = candidate(&snap2, "泥嚎汉语");
            assert!(!composed.has_attribute(CandidateAttribute::User));
            select(&mut session_short, composed.id);
            store_short.flush().unwrap();
            let perm = permanent_page(&store_short);
            assert_eq!(perm.total_count, 1);
            assert_eq!(perm.entries[0].text, "泥嚎汉语");
            assert_eq!(
                perm.entries[0].frequency,
                Some(yivacy_user::learning_defaults::SHORT_PHRASE_PROMOTION_THRESHOLD as u64)
            );
            assert!(!perm.entries[0].probation);
            let active = store_short.context_score_snapshot().unwrap();
            assert!(active.is_permanent_phrase("nihaohanyu", "泥嚎汉语"));
            assert!(active.phrase_bonus_q16("nihaohanyu", "泥嚎汉语") > 0);
            insert(&mut session_short, "nihaohanyu");
            let recalled = refresh(&mut session_short);
            assert!(recalled.candidates.iter().any(|candidate| {
                candidate.text == "泥嚎汉语" && candidate.has_attribute(CandidateAttribute::User)
            }));
        }
        #[test]
        fn backspace_restores_every_locked_segment_to_the_raw_code() {
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(sink, ExtensionConfig::default());
            let mut session = engine.new_session();
            let res = insert(&mut session, "nihaoni");
            let partial = session
                .select_candidate_deferred(candidate_id(&res, "你"))
                .unwrap().snapshot;
            assert_eq!(partial.preedit, "你haoni");
            let refreshed = refresh(&mut session);
            let partial = session
                .select_candidate_deferred(candidate_id(&refreshed, "好"))
                .unwrap().snapshot;
            assert_eq!(partial.preedit, "你好ni");
            let restored = session.edit(Action::Backspace).unwrap();
            assert_eq!(restored.snapshot.preedit, "nihaoni");
            assert_eq!(restored.snapshot.cursor_utf16, 7);
            assert!(!session.candidates_current());
            let refreshed = refresh(&mut session);
            assert_eq!(refreshed.preedit, "nihaoni");
            assert!(refreshed.candidates.iter().any(|c| c.text == "你"));
            let deleted = session.edit(Action::Backspace).unwrap();
            assert_eq!(deleted.snapshot.preedit, "nihaon");
        }
        #[test]
        fn learning_upper_bound_dictionary_dedup_structural_filter_and_cross_commit_bigram_work() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你", ["ni"], 100),
                DictionaryEntry::from_syllables("好", ["hao"], 100),
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 50),
                DictionaryEntry::from_syllables("开心", ["kai", "xin"], 100),
                DictionaryEntry::from_syllables("汉语", ["han", "yu"], 100),
                DictionaryEntry::from_syllables("词", ["ci"], 100),
                DictionaryEntry::from_syllables("甲", ["jia"], 100),
                DictionaryEntry::from_syllables("乙", ["yi"], 100),
                DictionaryEntry::from_syllables("丙", ["bing"], 100),
                DictionaryEntry::from_syllables("丁", ["ding"], 100),
                DictionaryEntry::from_syllables("戊", ["wu"], 100),
            ]);
            let commit_steps = |session: &mut Session, code: &str, steps: &[&str]| {
                let mut res = insert(session, code);
                for &text in steps {
                    res = select(session, candidate_id(&res, text));
                }
                res
            };
            let db = TempDb::new("learning-filters");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let mut session = Engine::with_dictionary(dict.clone())
                .with_learning_sink(Arc::clone(&store))
                .new_session();
            let context = || store.context_score_snapshot().unwrap();
            let committed = commit_steps(
                &mut session,
                "nihaokaixinhanyuci",
                &["你好", "开心", "汉语", "词"],
            );
            assert_eq!(committed.committed.as_ref().unwrap().text, "你好开心汉语词");
            store.flush().unwrap();
            assert!(!context().has_learned_phrase("nihaokaixinhanyuci", "你好开心汉语词"));
            assert!(context().score_q16("汉语", "词") > 0);
            for _ in 0..3 {
                commit_steps(&mut session, "nihao", &["你", "好"]);
            }
            store.flush().unwrap();
            assert!(!context().is_permanent_phrase("nihao", "你好"));
            assert!(context().has_learned_phrase("nihao", "你好"));
            commit_steps(
                &mut session,
                "jiayibingdingwu",
                &["甲", "乙", "丙", "丁", "戊"],
            );
            store.flush().unwrap();
            assert!(!context().has_learned_phrase("jiayibingdingwu", "甲乙丙丁戊"));
            commit_steps(&mut session, "jiayi", &["甲", "乙"]);
            store.flush().unwrap();
            assert!(!context().is_permanent_phrase("jiayi", "甲乙"));
            commit_steps(&mut session, "jiayi", &["甲乙"]);
            store.flush().unwrap();
            assert!(context().is_permanent_phrase("jiayi", "甲乙"));
            reset(&mut session);
            commit_steps(&mut session, "nihao", &["你好"]);
            commit_steps(&mut session, "kaixin", &["开心"]);
            store.flush().unwrap();
            assert!(context().score_q16("你好", "开心") > 0);
            let boost_dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 10),
                DictionaryEntry::from_syllables("开新", ["kai", "xin"], 13),
                DictionaryEntry::from_syllables("开心", ["kai", "xin"], 10),
            ]);
            let boost_db = TempDb::new("cross-commit-boost");
            let boost_store = Arc::new(LearningStore::open(boost_db.path()).unwrap());
            let mut boost_session = Engine::with_dictionary(boost_dict)
                .with_learning_sink(Arc::clone(&boost_store))
                .new_session();
            for _ in 0..2 {
                reset(&mut boost_session);
                commit_steps(&mut boost_session, "kaixin", &["开新"]);
            }
            reset(&mut boost_session);
            commit_steps(&mut boost_session, "nihao", &["你好"]);
            commit_steps(&mut boost_session, "kaixin", &["开心"]);
            boost_store.flush().unwrap();
            reset(&mut boost_session);
            let baseline = insert(&mut boost_session, "kaixin");
            assert_eq!(baseline.candidates[0].text, "开新");
            cancel(&mut boost_session);
            commit_steps(&mut boost_session, "nihao", &["你好"]);
            let boosted = insert(&mut boost_session, "kaixin");
            assert_eq!(boosted.candidates[0].text, "开心");
            assert!(!boosted.candidates[0]
                .attributes
                .contains(&CandidateAttribute::Gram));
            reset(&mut boost_session);
            let after_reset = insert(&mut boost_session, "kaixin");
            assert_eq!(after_reset.candidates[0].text, "开新");
            let mut zero_params = EngineParameters::default();
            zero_params.learning.max_auto_learn_chars = 0;
            let zero_db = TempDb::new("learning-zero-cap");
            let zero_store = Arc::new(LearningStore::open(zero_db.path()).unwrap());
            let mut zero_session = Engine::from_parameters(dict, zero_params)
                .unwrap()
                .with_learning_sink(Arc::clone(&zero_store))
                .new_session();
            commit_steps(&mut zero_session, "jiayi", &["甲", "乙"]);
            zero_store.flush().unwrap();
            let zero_context = zero_store.context_score_snapshot().unwrap();
            assert!(!zero_context.has_learned_phrase("jiayi", "甲乙"));
            assert!(zero_context.score_q16("甲", "乙") > 0);
        }
        #[test]
        fn foreground_results_and_pending_queries_share_one_update_policy() {
            let engine = make_engine(Arc::new(RecordingSink::default()), ExtensionConfig::default());
            let mut session = engine.new_session();
            assert!(session.prepare_pending_query().unwrap().is_none());
            let edit = session.edit(Action::InsertText("nihaoni".into())).unwrap();
            assert!(!edit.candidates_changed);
            let query = session.prepare_pending_query().unwrap().unwrap();
            let edit = session.edit(Action::MoveCursor { delta: -1 }).unwrap();
            assert!(!edit.candidates_changed);
            assert!(session.prepare_pending_query().unwrap().is_none());
            let result = query.run().unwrap().unwrap();
            let applied = session.apply_candidate_query(result).unwrap().unwrap();
            assert!(applied.candidates_changed);
            assert!(session.candidates_current());
            assert!(!session.refresh_if_stale().unwrap());

            let partial = session.select_candidate_deferred(candidate_id(&applied.snapshot, "你")).unwrap();
            assert!(partial.candidates_changed);
            assert_eq!(partial.snapshot.preedit, "你haoni");
            assert!(!session.candidates_current());
            let pending = session.prepare_pending_query().unwrap().unwrap();
            assert!(session.refresh_if_stale().unwrap());
            assert!(pending.run().unwrap().is_none());
            assert!(session.prepare_pending_query().unwrap().is_none());

            let cancelled = session.handle(Action::Cancel).unwrap();
            assert!(cancelled.candidates_changed);
            assert!(cancelled.snapshot.preedit.is_empty());
            assert!(!session.handle(Action::Reset).unwrap().candidates_changed);
        }

        #[test]
        fn dropping_session_cancels_outstanding_query() {
            let engine = make_engine(Arc::new(RecordingSink::default()), ExtensionConfig::default());
            let mut session = engine.new_session();
            let _ = session.edit(Action::InsertText("ni".into())).unwrap();
            let token = Arc::new(AtomicBool::new(false));
            let query = session.prepare_candidate_query(Arc::clone(&token)).unwrap();
            assert!(!token.load(Ordering::Acquire));
            drop(session);
            assert!(token.load(Ordering::Acquire));
            assert!(query.run().unwrap().is_none());
        }

        #[test]
        fn prediction_checks_sources_before_requesting_a_learning_snapshot() {
            #[derive(Default)]
            struct MissingSnapshot(AtomicU64);
            impl LearningSink for MissingSnapshot {
                fn record(&self, _: LearningEvent) -> bool {
                    false
                }
                fn context_score_snapshot(&self) -> Option<Arc<dyn yivacy_types::ContextScoreSnapshot>> {
                    self.0.fetch_add(1, Ordering::Relaxed);
                    None
                }
            }
            let sink = Arc::new(MissingSnapshot::default());
            let engine = make_engine(sink.clone(), ExtensionConfig::default());
            let mut session = engine.new_session();
            let before = sink.0.load(Ordering::Relaxed);
            assert!(session.predict_next("今天", 0).unwrap().is_empty());
            assert_eq!(sink.0.load(Ordering::Relaxed), before);
            assert!(session.predict_next("今天", 4).unwrap().is_empty());
            assert_eq!(sink.0.load(Ordering::Relaxed), before + 1);
            session.set_capabilities(SessionCapabilities { learning: false, ..Default::default() }).unwrap();
            for limit in [0, 4] {
                assert_eq!(session.predict_next("今天", limit).unwrap_err().code(), ErrorCode::UnsupportedPack);
            }
            assert_eq!(sink.0.load(Ordering::Relaxed), before + 1);
        }

        #[test]
        fn deferred_query_cancellation_and_stale_revision_reject_stale_results() {
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(sink, ExtensionConfig::default());
            let mut session = engine.new_session();
            let edit1 = session.edit(Action::InsertText("ni".into())).unwrap();
            assert!(!edit1.candidates_changed);
            assert!(!session.candidates_current());
            let cancel1 = Arc::new(AtomicBool::new(false));
            let stale_result = session
                .prepare_candidate_query(Arc::clone(&cancel1))
                .unwrap()
                .run()
                .unwrap()
                .unwrap();
            let cancel2 = Arc::new(AtomicBool::new(false));
            let _query2 = session
                .prepare_candidate_query(Arc::clone(&cancel2))
                .unwrap();
            assert!(cancel1.load(Ordering::Acquire));
            let edit2 = session.edit(Action::InsertText("hao".into())).unwrap();
            assert!(!edit2.candidates_changed);
            assert!(session
                .apply_candidate_query(stale_result)
                .unwrap()
                .is_none());
            let precancelled = AtomicBool::new(true);
            assert!(session
                .refresh_candidates_cancellable(&precancelled)
                .unwrap()
                .is_none());
        }
        #[test]
        fn key_routing_tap_chord_alternating_quotes_and_pending_navigation() {
            let engine = make_engine(
                Arc::new(RecordingSink::default()),
                ExtensionConfig::default(),
            );
            let mappings = vec![
                tap_mapping(key_codes::VK_SHIFT, Output::ToggleInputMode),
                down_mapping(
                    key_codes::VK_OEM_7,
                    None,
                    Some(InputMode::Chinese),
                    None,
                    Output::AlternateTextAfterComposition {
                        first: "“".into(),
                        second: "”".into(),
                    },
                ),
                down_mapping(
                    key_codes::VK_SPACE,
                    Some(' '),
                    None,
                    Some(true),
                    Output::Commit,
                ),
                down_mapping(
                    key_codes::VK_RIGHT,
                    None,
                    None,
                    Some(true),
                    Output::Navigate {
                        nav: CandidateNav::Move { delta: 1 },
                    },
                ),
            ];
            let mut session = engine.new_session_with_key_mappings(mappings);
            let ctx = chinese_context();
            let shift_down = KeyStroke {
                virtual_key: key_codes::VK_SHIFT,
                scan_code: key_codes::SC_LSHIFT,
                ..KeyStroke::default()
            };
            let down = route(&mut session, key_down(shift_down), &ctx);
            assert_eq!(
                (down.disposition, down.awaits_release),
                (KeyDisposition::PassThrough, true)
            );
            assert!(down.effect.is_none());
            let up = route(&mut session, key_up(shift_down), &ctx);
            assert_eq!(
                (up.effect, up.disposition, up.awaits_release),
                (
                    Some(KeyEffect::ToggleInputMode),
                    KeyDisposition::PassThrough,
                    false,
                )
            );
            route(&mut session, key_down(shift_down), &ctx);
            let chord_a = KeyStroke {
                virtual_key: key_codes::VK_A,
                unicode: Some('A'),
                modifiers: KeyModifiers(KeyModifiers::SHIFT),
                ..KeyStroke::text('A')
            };
            assert!(!route(&mut session, key_down(chord_a), &ctx).awaits_release);
            assert!(route(&mut session, key_up(shift_down), &ctx)
                .effect
                .is_none());
            route(&mut session, key_down(shift_down), &ctx);
            let chorded_up = route(
                &mut session,
                key_up(shift_down),
                &KeyRoutingContext {
                    tap_chorded: true,
                    ..ctx.clone()
                },
            );
            assert!(chorded_up.effect.is_none());
            assert_eq!(chorded_up.disposition, KeyDisposition::PassThrough);
            let rshift = KeyStroke {
                scan_code: key_codes::SC_RSHIFT,
                ..shift_down
            };
            assert!(route(&mut session, key_down(rshift), &ctx).awaits_release);
            assert_eq!(
                route(&mut session, key_up(rshift), &ctx).effect,
                Some(KeyEffect::ToggleInputMode)
            );
            let ctrl_shift = KeyStroke {
                modifiers: KeyModifiers(KeyModifiers::SHIFT | KeyModifiers::CONTROL),
                ..shift_down
            };
            route(&mut session, key_down(ctrl_shift), &ctx);
            assert!(route(&mut session, key_up(ctrl_shift), &ctx)
                .effect
                .is_none());
            let a_up = route(&mut session, key_up(chord_a), &ctx);
            assert_eq!(a_up.disposition, KeyDisposition::PassThrough);
            assert!(a_up.effect.is_none());
            let quote = text_stroke(key_codes::VK_OEM_7, '\'');
            assert_eq!(
                committed_text(&route(&mut session, key_down(quote), &ctx)),
                Some("“")
            );
            assert_eq!(
                committed_text(&route(&mut session, key_down(quote), &ctx)),
                Some("”")
            );
            cancel(&mut session);
            let _ = session.edit(Action::InsertText("nihao".into())).unwrap();
            let right = KeyStroke {
                virtual_key: key_codes::VK_RIGHT,
                ..KeyStroke::default()
            };
            let generation = session.snapshot().generation;
            let nav = route(
                &mut session,
                key_down(right),
                &KeyRoutingContext {
                    input_mode: InputMode::Chinese,
                    viewport: Some(viewport(generation, 0, 0, None)),
                    ..KeyRoutingContext::default()
                },
            );
            assert_eq!(nav.disposition, KeyDisposition::Consume);
            assert_eq!(
                nav.effect,
                Some(KeyEffect::Navigate {
                    nav: CandidateNav::Move { delta: 1 }
                })
            );
            cancel(&mut session);
            let _ = session.edit(Action::InsertText("nihao".into())).unwrap();
            let committed = route(
                &mut session,
                key_down(text_stroke(key_codes::VK_SPACE, ' ')),
                &ctx,
            );
            assert_eq!(committed.disposition, KeyDisposition::Consume);
            assert_eq!(committed_text(&committed), Some("你好"));
        }
        #[test]
        fn stale_extension_commit_opens_menu_choice_and_preserves_empty_input() {
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(sink.clone(), ExtensionConfig::default());
            let mut session = engine.new_session();
            insert(&mut session, "uu");
            session.break_context().unwrap();
            let entered = session.commit_current().unwrap().snapshot;
            assert_eq!(entered.preedit, "uusj");
            assert!(entered.committed.is_none());
            let _ = session.handle(Action::Cancel).unwrap();
            let _ = session.edit(Action::InsertText("uusz-".into())).unwrap();
            let empty = session.commit_current().unwrap().snapshot;
            assert!(empty.candidates.is_empty() && empty.committed.is_none());
            assert_eq!(empty.preedit, "uusz-");
            assert!(session.candidates_current());
            assert!(session.interrupt_preview(true).unwrap().is_empty());
            assert!(sink.take().is_empty());
        }

        #[test]
        fn extension_menu_and_mid_buffer_provider_transitions_work() {
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(Arc::clone(&sink), ExtensionConfig::default());
            let mut session = engine.new_session();
            let menu = insert(&mut session, "uu");
            assert_eq!(menu.preedit, "uu");
            assert_eq!(session.teardown_policy(), TeardownPolicy::CancelComposition);
            assert_eq!(
                menu.candidates
                    .iter()
                    .map(|c| c.text.as_str())
                    .collect::<Vec<_>>(),
                ["时间", "数字"]
            );
            assert!(menu.candidates.iter().all(|candidate| candidate.id != 0));
            let filtered = insert(&mut session, "s");
            assert_eq!(filtered.preedit, "uus");
            assert_eq!(
                filtered
                    .candidates
                    .iter()
                    .map(|c| c.text.as_str())
                    .collect::<Vec<_>>(),
                ["时间", "数字"]
            );
            let entered = select(&mut session, candidate_id(&filtered, "时间"));
            assert_eq!(entered.preedit, "uusj");
            assert!(entered.committed.is_none());
            assert!(entered.candidates.iter().any(|c| c.text.contains("2026")));
            let partial = backspace(&mut session);
            assert_eq!(partial.preedit, "uus");
            backspace(&mut session);
            let normal = backspace(&mut session);
            assert_eq!(normal.preedit, "u");
            assert_eq!(session.teardown_policy(), TeardownPolicy::CommitPreedit);
            insert(&mut session, "uu");
            let entered = commit(&mut session);
            assert_eq!(entered.preedit, "uusj");
            assert!(entered.committed.is_none());
            assert_eq!(session.teardown_policy(), TeardownPolicy::CancelComposition);
            assert!(entered.candidates.iter().any(|c| c.text.contains("2026")));
            let committed_time = commit(&mut session);
            assert!(committed_time.committed.is_some());
            assert!(sink.take().is_empty());
            let menu = insert(&mut session, "uu");
            let with_punctuation = session
                .commit_candidate_with_suffix(candidate_id(&menu, "数字"), "，")
                .unwrap().snapshot;
            assert_eq!(
                with_punctuation
                    .committed
                    .as_ref()
                    .map(|commit| commit.text.as_str()),
                Some("，")
            );
            assert!(with_punctuation.preedit.is_empty());
        }
        #[test]
        fn selected_tokens_cover_the_octagram_window() {
            let dict = MemoryDictionary::new([
                ("他", "ta"), ("我", "wo"), ("今", "jin"), ("天", "tian"),
                ("想", "xiang"), ("买", "mai"), ("书", "shu"),
            ].map(|(word, code)| DictionaryEntry::from_syllables(word, [code], 1000)));
            let mut session = Engine::with_dictionary(dict).new_session();
            let mut snapshot = insert(&mut session, "tawojintianxiangmaishu");
            for word in ["他", "我", "今", "天", "想", "买"] {
                let id = snapshot.candidates.iter().find(|c| c.text == word).unwrap().id;
                snapshot = select(&mut session, id);
            }
            let input = session.candidate_input("shu".into(), &session.selection_history);
            assert_eq!(input.context.iter().map(|t| t.text.as_str()).collect::<String>(), "我今天想买");
        }

        #[test]
        fn committed_gram_context_tracks_text_filters_non_text_and_respects_toggle() {
            let sink = Arc::new(RecordingSink::default());
            let mut enabled_params = EngineParameters::default();
            enabled_params.octagram.context_enabled = true;
            let engine = make_engine_with_parameters(
                Arc::clone(&sink),
                ExtensionConfig {
                    emoji_enabled: true,
                    symbol_enabled: true,
                    opencc_profile: OpenCcProfile::S2t,
                },
                enabled_params,
            );
            let mut session = engine.new_session();
            assert_eq!(session.gram_context(), "");
            insert(&mut session, "hanyu");
            let id = candidate_id(session.snapshot(), "漢語");
            select(&mut session, id);
            assert_eq!(session.gram_context(), "汉语");
            insert(&mut session, "kaixin");
            let id = candidate_id(session.snapshot(), "開心");
            select(&mut session, id);
            assert_eq!(session.gram_context(), "汉语开心");
            insert(&mut session, "ni");
            cancel(&mut session);
            assert_eq!(session.gram_context(), "汉语开心");
            let routing_ctx = chinese_context();
            let shift_down = KeyStroke {
                virtual_key: key_codes::VK_SHIFT,
                modifiers: KeyModifiers(KeyModifiers::SHIFT),
                ..KeyStroke::default()
            };
            let shift_res = route(&mut session, key_down(shift_down), &routing_ctx);
            assert_eq!(shift_res.disposition, KeyDisposition::PassThrough);
            assert_eq!(session.gram_context(), "汉语开心");
            let backspace = KeyStroke {
                virtual_key: key_codes::VK_BACK,
                ..KeyStroke::default()
            };
            route(&mut session, key_up(backspace), &routing_ctx);
            assert_eq!(session.gram_context(), "汉语开心");
            let back_res = route(&mut session, key_down(backspace), &routing_ctx);
            assert_eq!(back_res.disposition, KeyDisposition::PassThrough);
            assert_eq!(session.gram_context(), "");
            insert(&mut session, "nihao");
            commit(&mut session);
            assert_eq!(session.gram_context(), "你好");
            commit_text(&mut session, "，");
            assert_eq!(session.gram_context(), "");
            insert(&mut session, "nihao");
            let nihao_id = candidate_id(session.snapshot(), "你好");
            let _ = session
                .commit_candidate_with_suffix(nihao_id, "。")
                .unwrap();
            assert_eq!(session.gram_context(), "");
            insert(&mut session, "nihao");
            commit(&mut session);
            insert(&mut session, "kaixin");
            let emoji_id = session
                .snapshot()
                .candidates
                .iter()
                .find(|candidate| candidate.source == CandidateSource::Generated)
                .unwrap()
                .id;
            select(&mut session, emoji_id);
            assert_eq!(session.gram_context(), "");
            insert(&mut session, "nihao");
            commit(&mut session);
            assert_eq!(session.gram_context(), "你好");
            reset(&mut session);
            assert_eq!(session.gram_context(), "");
            session
                .set_left_context(LeftContext::Provided("今天天气真好啊，我们去"))
                .unwrap();
            assert_eq!(session.gram_context(), "我们去");
            session
                .set_left_context(LeftContext::Provided("一二三四五六七"))
                .unwrap();
            assert_eq!(session.gram_context(), "三四五六七");
            session.set_left_context(LeftContext::Provided("")).unwrap();
            assert_eq!(session.gram_context(), "");
            let mut disabled_params = EngineParameters::default();
            assert!(disabled_params.octagram.context_enabled);
            disabled_params.octagram.context_enabled = false;
            let mut disabled_session = Engine::from_parameters(
                MemoryDictionary::new([DictionaryEntry::from_syllables(
                    "你好",
                    ["ni", "hao"],
                    1_000,
                )]),
                disabled_params,
            )
            .unwrap()
            .new_session();
            insert(&mut disabled_session, "nihao");
            commit(&mut disabled_session);
            assert_eq!(disabled_session.gram_context(), "");
        }
        #[test]
        fn model_context_is_host_scoped_and_tracks_committed_text() {
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(Arc::clone(&sink), ExtensionConfig::default());
            let mut session = engine.new_session();
            insert(&mut session, "hanyu");
            commit(&mut session);
            assert_eq!(session.committed_reranker_context, "汉语");
            insert(&mut session, "nihao");
            commit(&mut session);
            assert_eq!(session.committed_reranker_context, "汉语你好");
            assert_eq!(session.reranker_context(&[]), "汉语你好");
            for _ in 0..12 {
                insert(&mut session, "nihao");
                commit(&mut session);
            }
            assert_eq!(
                session.reranker_context(&[]).chars().count(),
                yivacy_lm::RERANKER_CONTEXT_CHARS
            );
            reset(&mut session);
            assert_eq!(session.gram_context(), "");
            assert_eq!(session.committed_reranker_context, "");
            insert(&mut session, "hanyu");
            let id = session.snapshot().candidates[0].id;
            let _ = session.commit_candidate_with_suffix(id, "。").unwrap();
            assert_eq!(session.committed_reranker_context, "");
            insert(&mut session, "hanyu");
            let id = session.snapshot().candidates[0].id;
            let _ = session.commit_candidate_with_suffix(id, "，").unwrap();
            assert_eq!(session.committed_reranker_context, "汉语，");
            let back = route(
                &mut session,
                key_down(KeyStroke {
                    virtual_key: key_codes::VK_BACK,
                    ..KeyStroke::default()
                }),
                &chinese_context(),
            );
            assert_eq!(back.disposition, KeyDisposition::PassThrough);
            assert_eq!(session.committed_reranker_context, "");
            insert(&mut session, "hanyu");
            commit(&mut session);
            assert_eq!(session.committed_reranker_context, "汉语");
            commit_text(&mut session, "abc");
            assert_eq!(session.committed_reranker_context, "");
            let mut disabled = EngineParameters::default();
            disabled.reranker.context_enabled = false;
            let mut disabled_session = make_engine_with_parameters(
                Arc::new(RecordingSink::default()),
                ExtensionConfig::default(),
                disabled,
            )
            .new_session();
            insert(&mut disabled_session, "hanyu");
            commit(&mut disabled_session);
            assert_eq!(disabled_session.committed_reranker_context, "");
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(Arc::clone(&sink), ExtensionConfig::default());
            let mut session = engine.new_session();
            session.last_committed_learning_word = Some("汉语".into());
            session
                .set_left_context(LeftContext::Host("上一句。前台"))
                .unwrap();
            let query_input = session.candidate_input("hanyu".into(), &[]);
            assert!(matches!(
                query_input.reranker_context,
                TextScoringContext::Host(_)
            ));
            assert_eq!(query_input.reranker_context.as_deref().text(), "前台");
            assert_eq!(query_input.user_context_word.as_deref(), Some("汉语"));
            assert_eq!(session.gram_context(), "前台");
            insert(&mut session, "hanyu");
            cancel(&mut session);
            assert_eq!(session.reranker_context(&[]), "");
            assert_eq!(session.gram_context(), "");
            session.set_left_context(LeftContext::Host("前台")).unwrap();
            insert(&mut session, "hanyu");
            commit(&mut session);
            let events = sink.take();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].previous_word.as_deref(), Some("汉语"));
            assert_eq!(session.reranker_context(&[]), "");
            assert_eq!(session.gram_context(), "");
            assert!(session.host_context_authoritative);
            assert!(matches!(
                session
                    .candidate_input("nihao".into(), &[])
                    .reranker_context,
                TextScoringContext::Session(_)
            ));
            session.set_left_context(LeftContext::Host("前台")).unwrap();
            session.set_left_context(LeftContext::Host("")).unwrap();
            assert_eq!(session.reranker_context(&[]), "");
            session
                .set_left_context(LeftContext::Provided("汉语"))
                .unwrap();
            assert!(!session.host_context_authoritative);
            assert!(matches!(
                session
                    .candidate_input("nihao".into(), &[])
                    .reranker_context,
                TextScoringContext::Session(_)
            ));
            assert_eq!(session.reranker_context(&[]), "汉语");
            assert!(session.last_committed_learning_word.is_none());
        }
        #[test]
        fn neural_reranking_uses_committed_text_for_characters_and_short_words() {
            let reranker = open_test_reranker();
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables(
                    "这条河里有很多",
                    ["zhe", "tiao", "he", "li", "you", "hen", "duo"],
                    100_000,
                ),
                DictionaryEntry::from_syllables(
                    "这份新方案下月正式",
                    [
                        "zhe", "fen", "xin", "fang", "an", "xia", "yue", "zheng", "shi",
                    ],
                    100_000,
                ),
                DictionaryEntry::from_syllables("雨", ["yu"], 100_000),
                DictionaryEntry::from_syllables("鱼", ["yu"], 90_000),
                DictionaryEntry::from_syllables("试试", ["shi", "shi"], 100_000),
                DictionaryEntry::from_syllables("实施", ["shi", "shi"], 90_000),
            ]);
            let mut parameters = EngineParameters::default();
            parameters.reranker.context_enabled = true;
            let engine = Engine::from_parameters(dict, parameters)
                .unwrap()
                .with_reranker_model(Arc::new(reranker));
            for (prior_code, code, default, contextual) in [
                ("zhetiaoheliyouhenduo", "yu", "雨", "鱼"),
                ("zhefenxinfanganxiayuezhengshi", "shishi", "试试", "实施"),
            ] {
                let mut plain = engine.new_session();
                insert(&mut plain, code);
                let before = &plain.snapshot().candidates[0];
                assert_eq!(before.text, default);
                assert!(!before.has_attribute(CandidateAttribute::Onnx));
                let mut session = engine.new_session();
                insert(&mut session, prior_code);
                let commit = commit(&mut session);
                let left = &commit.committed.as_ref().unwrap().text;
                insert(&mut session, code);
                let after = &session.snapshot().candidates[0];
                assert_eq!(after.text, contextual);
                assert!(after.has_attribute(CandidateAttribute::Onnx));
                let mut host = engine.new_session();
                host.set_left_context(LeftContext::Host(left)).unwrap();
                let host_snapshot = insert(&mut host, code);
                let mut portable = engine.new_session();
                portable
                    .set_left_context(LeftContext::Provided(left))
                    .unwrap();
                let portable_snapshot = insert(&mut portable, code);
                assert_eq!(host_snapshot.candidates, portable_snapshot.candidates);
                assert_eq!(host_snapshot.candidates[0].text, contextual);
                assert!(host_snapshot.candidates[0].has_attribute(CandidateAttribute::Onnx));
            }
        }
        #[test]
        fn session_char_logits_cache_is_isolated_cleared_and_matches_uncached() {
            let reranker = open_test_reranker();
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("雨", ["yu"], 100_000),
                DictionaryEntry::from_syllables("鱼", ["yu"], 90_000),
                DictionaryEntry::from_syllables("语", ["yu"], 80_000),
            ]);
            let mut parameters = EngineParameters::default();
            parameters.reranker.context_enabled = true;
            let engine = Engine::from_parameters(dict, parameters)
                .unwrap()
                .with_reranker_model(Arc::new(reranker));

            let context = "这条河里有很多";
            let mut session_a = engine.new_session();
            let mut session_b = engine.new_session();
            assert!(!Arc::ptr_eq(
                &session_a.char_logits_cache,
                &session_b.char_logits_cache
            ));

            // Session A caches logits for its Provided context; Session B stays empty.
            session_a
                .set_left_context(LeftContext::Provided(context))
                .unwrap();
            let snap_a1 = insert(&mut session_a, "yu");
            assert_eq!(session_a.char_logits_cache.len(), 1);
            assert!(session_b.char_logits_cache.is_empty());

            let projection = |candidates: &[Candidate]| {
                candidates
                    .iter()
                    .map(|c| {
                        (
                            c.text.clone(),
                            c.score_q16,
                            c.attributes.clone(),
                            c.source,
                            c.consumed_code_len,
                            c.code.clone(),
                            c.annotation.clone(),
                        )
                    })
                    .collect::<Vec<_>>()
            };

            // Repeated refresh and backspace-retype preserve identical candidates and commit text.
            let snap_a_refresh = session_a.refresh_candidates().unwrap().snapshot;
            assert_eq!(
                projection(&snap_a_refresh.candidates),
                projection(&snap_a1.candidates)
            );
            let _ = session_a.handle(Action::Backspace).unwrap();
            let snap_a_retype = insert(&mut session_a, "u");
            assert_eq!(
                projection(&snap_a_retype.candidates),
                projection(&snap_a1.candidates)
            );
            assert_eq!(session_a.char_logits_cache.len(), 1);

            // Host context never populates the session cache and yields identical candidates.
            session_b
                .set_left_context(LeftContext::Host(context))
                .unwrap();
            let snap_host = insert(&mut session_b, "yu");
            assert!(session_b.char_logits_cache.is_empty());
            assert_eq!(
                projection(&snap_a1.candidates),
                projection(&snap_host.candidates)
            );

            let commit_a = commit(&mut session_a);
            let commit_host = commit(&mut session_b);
            assert_eq!(
                commit_a.committed.as_ref().map(|c| &c.text),
                commit_host.committed.as_ref().map(|c| &c.text)
            );

            // Context invalidation (Reset) clears and replaces the session cache.
            let weak_before_reset = Arc::downgrade(&session_a.char_logits_cache);
            let _ = session_a.handle(Action::Reset).unwrap();
            assert!(weak_before_reset.upgrade().is_none());
            assert!(session_a.char_logits_cache.is_empty());

            // Session destruction releases the cache immediately.
            session_a
                .set_left_context(LeftContext::Provided(context))
                .unwrap();
            let _ = insert(&mut session_a, "yu");
            assert_eq!(session_a.char_logits_cache.len(), 1);
            let weak_before_drop = Arc::downgrade(&session_a.char_logits_cache);
            drop(session_a);
            assert!(weak_before_drop.upgrade().is_none());
        }
        #[test]
        fn mixed_input_session_supports_case_insensitive_typing_idle_shift_passthrough_and_learning(
        ) {
            let db = TempDb::new("mixed-session");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("我", ["wo"], 1_000),
                DictionaryEntry::from_syllables("要", ["yao"], 1_000),
                DictionaryEntry::from_syllables("喝", ["he"], 1_000),
                DictionaryEntry::from_syllables("AD钙奶", ["ad", "gai", "nai"], 0),
                DictionaryEntry::from_syllables("5G手机", ["wu", "g", "shou", "ji"], 0),
                DictionaryEntry::from_syllables("A股", ["a", "gu"], 0),
                DictionaryEntry::from_syllables("啊鼓", ["a", "gu"], 1_000),
                DictionaryEntry::from_literal_code("make", "make", 0),
                DictionaryEntry::from_literal_code("麻科", "make", 1_000),
            ]);
            let engine = Engine::with_dictionary(dict).with_learning_sink(Arc::clone(&store));
            let mut session = engine.new_session();
            let ctx = chinese_context();
            let shift_a = KeyStroke {
                virtual_key: key_codes::VK_A,
                unicode: Some('A'),
                modifiers: KeyModifiers(KeyModifiers::SHIFT),
                ..KeyStroke::text('A')
            };
            let idle_route = route(&mut session, key_down(shift_a), &ctx);
            assert_eq!(idle_route.disposition, KeyDisposition::PassThrough);
            let ad = insert(&mut session, "ADGaiNai");
            assert_eq!(ad.candidates[0].text, "AD钙奶");
            cancel(&mut session);
            let agu = insert(&mut session, "agu");
            assert_eq!(agu.candidates[0].text, "啊鼓");
            assert!(agu.candidates.iter().take(5).any(|c| c.text == "A股"));
            cancel(&mut session);
            let make_res = insert(&mut session, "make");
            assert_eq!(make_res.candidates[0].text, "麻科");
            let make_index = make_res
                .candidates
                .iter()
                .position(|c| c.text == "make")
                .unwrap();
            assert!(make_index < 5);
            select(&mut session, make_res.candidates[make_index].id);
            store.flush().unwrap();
            for _ in 0..3 {
                let res = insert(&mut session, "make");
                select(&mut session, candidate_id(&res, "make"));
            }
            store.flush().unwrap();
            let learned_make = insert(&mut session, "make");
            assert_eq!(learned_make.candidates[0].text, "make");
            cancel(&mut session);
            let sentence = insert(&mut session, "woyaoheadgainai");
            assert!(sentence.candidates.iter().any(|c| c.text == "我要喝AD钙奶"));
        }
        fn numbered_mapping(virtual_key: u16, ordinal: u8) -> KeyMapping {
            mapping(
                virtual_key,
                None,
                Some(InputMode::Chinese),
                Some(true),
                Trigger::Down,
                Output::SelectCandidateAt { ordinal },
            )
        }
        fn route_numbered(
            session: &mut Session,
            ordinal: u8,
            viewport: Option<KeyCandidateViewport>,
        ) -> KeyRoutingDecision {
            route(
                session,
                key_down(KeyStroke {
                    virtual_key: key_codes::VK_1 + u16::from(ordinal) - 1,
                    unicode: Some(char::from(b'0' + ordinal)),
                    ..KeyStroke::text('1')
                }),
                &KeyRoutingContext {
                    input_mode: InputMode::Chinese,
                    viewport,
                    ..KeyRoutingContext::default()
                },
            )
        }
        fn test_candidates(session: &Session) -> Vec<String> {
            session
                .snapshot()
                .candidates
                .iter()
                .map(|candidate| candidate.text.clone())
                .collect()
        }
        #[test]
        fn numbered_keys_and_out_of_range_seats_handle_stale_generations() {
            let engine = make_engine(
                Arc::new(RecordingSink::default()),
                ExtensionConfig::default(),
            );
            let numbers = || {
                vec![
                    numbered_mapping(key_codes::VK_1, 1),
                    numbered_mapping(key_codes::VK_2, 2),
                    numbered_mapping(key_codes::VK_3, 3),
                    numbered_mapping(key_codes::VK_9, 9),
                ]
            };
            let mut session = engine.new_session_with_key_mappings(numbers());
            let typed = insert(&mut session, "nihao");
            let candidates = test_candidates(&session);
            assert!(candidates.len() >= 2);
            let decision = route_numbered(
                &mut session,
                1,
                Some(viewport(typed.generation, 1, 2, None)),
            );
            assert_eq!(decision.disposition, KeyDisposition::Consume);
            assert_eq!(committed_text(&decision), Some(candidates[1].as_str()));
            let mut session = engine.new_session_with_key_mappings(numbers());
            insert(&mut session, "ni");
            let stale = session.snapshot().generation;
            insert(&mut session, "hao");
            let candidates = test_candidates(&session);
            assert!(candidates.len() >= 2);
            let decision = route_numbered(&mut session, 2, Some(viewport(stale, 5, 2, None)));
            assert_eq!(decision.disposition, KeyDisposition::Consume);
            assert_eq!(committed_text(&decision), Some(candidates[1].as_str()));
            let mut session = engine.new_session_with_key_mappings(numbers());
            insert(&mut session, "ni");
            let generation = session.snapshot().generation;
            let decision = route_numbered(&mut session, 3, Some(viewport(generation, 0, 2, None)));
            assert_eq!(decision.disposition, KeyDisposition::PassThrough);
            let snapshot = decision.snapshot.expect("cancel publishes a snapshot");
            assert!(snapshot.committed.is_none());
            assert!(snapshot.preedit.is_empty());
            assert!(session.snapshot().preedit.is_empty());
            let mut session = engine.new_session_with_key_mappings(numbers());
            insert(&mut session, "ni");
            let stale = session.snapshot().generation;
            insert(&mut session, "hao");
            assert!(session.snapshot().candidates.len() < 9);
            let decision = route_numbered(&mut session, 9, Some(viewport(stale, 0, 8, None)));
            assert_eq!(decision.disposition, KeyDisposition::PassThrough);
            let snapshot = decision.snapshot.expect("cancel publishes a snapshot");
            assert!(snapshot.committed.is_none());
            assert!(snapshot.preedit.is_empty());
        }
        #[test]
        fn space_commits_highlighted_candidate_and_ignores_stale_viewport_selection() {
            let engine = make_engine(
                Arc::new(RecordingSink::default()),
                ExtensionConfig::default(),
            );
            let route_space = |session: &mut Session, viewport: Option<KeyCandidateViewport>| {
                route(
                    session,
                    key_down(text_stroke(key_codes::VK_SPACE, ' ')),
                    &KeyRoutingContext {
                        input_mode: InputMode::Chinese,
                        viewport,
                        ..KeyRoutingContext::default()
                    },
                )
            };
            let space_mapping = mapping(
                key_codes::VK_SPACE,
                Some(' '),
                None,
                Some(true),
                Trigger::Down,
                Output::Commit,
            );
            let mut session = engine.new_session_with_key_mappings(vec![space_mapping.clone()]);
            insert(&mut session, "nihao");
            let candidates = test_candidates(&session);
            assert!(candidates.len() >= 2);
            let generation = session.snapshot().generation;
            let decision = route_space(&mut session, Some(viewport(generation, 0, 2, Some(1))));
            assert_eq!(decision.disposition, KeyDisposition::Consume);
            assert_eq!(committed_text(&decision), Some(candidates[1].as_str()));
            let mut session = engine.new_session_with_key_mappings(vec![space_mapping]);
            insert(&mut session, "ni");
            let stale = session.snapshot().generation;
            insert(&mut session, "hao");
            let candidates = test_candidates(&session);
            assert!(candidates.len() >= 2);
            let decision = route_space(&mut session, Some(viewport(stale, 0, 2, Some(1))));
            assert_eq!(decision.disposition, KeyDisposition::Consume);
            assert_eq!(committed_text(&decision), Some(candidates[0].as_str()));
            insert(&mut session, "jia");
            let generated_index = session
                .snapshot()
                .candidates
                .iter()
                .position(|candidate| candidate.source == CandidateSource::Generated)
                .expect("jia should include a generated symbol candidate");
            let decision = route_space(
                &mut session,
                Some(viewport(
                    stale,
                    0,
                    generated_index as u16 + 1,
                    Some(generated_index as u32),
                )),
            );
            assert_eq!(committed_text(&decision), Some("jia"));
            assert_eq!(
                decision
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.committed.as_ref())
                    .map(|commit| commit.source),
                Some(CandidateSource::Fallback)
            );
        }
        #[test]
        fn presentation_linking_learning_placement_opencc_and_num_mode_numpad_work() {
            let db = TempDb::new("presentation-learning");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("家", ["jia"], 2_000),
                DictionaryEntry::from_syllables("加", ["jia"], 1_000),
                DictionaryEntry::from_syllables("开心", ["kai", "xin"], 2_000),
                DictionaryEntry::from_syllables("看戏", ["kan", "xi"], 500),
                DictionaryEntry::from_syllables("开信", ["kai", "xin"], 100),
            ]);
            let engine = Engine::with_dictionary(dict)
                .with_extension_resources(
                    Arc::new(ExtensionResources::builtin()),
                    ExtensionConfig {
                        emoji_enabled: true,
                        symbol_enabled: true,
                        opencc_profile: OpenCcProfile::S2t,
                    },
                )
                .with_learning_sink(Arc::clone(&store));
            let mut session = engine.new_session();
            let jia = insert(&mut session, "jia");
            let first_generated = jia
                .candidates
                .iter()
                .position(|c| c.source == CandidateSource::Generated)
                .expect("jia has generated symbol");
            let last_regular = jia
                .candidates
                .iter()
                .rposition(|c| c.source == CandidateSource::Dictionary)
                .expect("jia has dictionary candidates");
            assert!(first_generated > last_regular);
            cancel(&mut session);
            let kx = insert(&mut session, "kx");
            assert!(
                kx.candidates
                    .iter()
                    .filter(|c| c.source == CandidateSource::Generated)
                    .count()
                    >= 2
            );
            assert_eq!(candidate(&kx, "😊").annotation.as_deref(), Some("開心"));
            let second_emoji_id = kx
                .candidates
                .iter()
                .filter(|c| c.source == CandidateSource::Generated)
                .nth(1)
                .expect("kx has at least two emojis")
                .id;
            select(&mut session, second_emoji_id);
            assert_eq!(session.gram_context(), "");
            store.flush().unwrap();
            assert_eq!(frequency_page(&store).total_count, 0);
            assert_eq!(permanent_page(&store).total_count, 0);
            let ctx = chinese_context();
            let mut num_session =
                engine.new_session_with_key_mappings(vec![numbered_mapping(key_codes::VK_1, 1)]);
            insert(&mut num_session, "uusz");
            for virtual_key in [
                key_codes::VK_SUBTRACT,
                key_codes::VK_NUMPAD1,
                key_codes::VK_NUMPAD0,
                key_codes::VK_NUMPAD0,
                key_codes::VK_DECIMAL,
                key_codes::VK_NUMPAD5,
            ] {
                let res = route(
                    &mut num_session,
                    key_down(KeyStroke {
                        virtual_key,
                        ..KeyStroke::default()
                    }),
                    &ctx,
                );
                assert_eq!(res.disposition, KeyDisposition::Consume);
            }
            let query = num_session
                .prepare_candidate_query(Arc::new(AtomicBool::new(false)))
                .unwrap();
            let result = query.run().unwrap().unwrap();
            let _ = num_session.apply_candidate_query(result).unwrap().unwrap();
            let num_snap = num_session.snapshot();
            assert_eq!(num_snap.preedit, "uusz-100.5");
            assert_eq!(num_snap.candidates[0].text, "負壹佰點伍");
            let select_one = route(
                &mut num_session,
                key_down(text_stroke(key_codes::VK_1, '1')),
                &ctx,
            );
            assert_eq!(committed_text(&select_one), Some("負壹佰點伍"));
            let mut punct_mappings = vec![
                commit_after_mapping(key_codes::VK_OEM_PERIOD, "。"),
                commit_after_mapping(key_codes::VK_OEM_1, "："),
                commit_after_mapping(key_codes::VK_OEM_COMMA, "，"),
            ];
            punct_mappings[1].key.modifiers = KeyModifiers(KeyModifiers::SHIFT);
            let mut punct_session = engine.new_session_with_key_mappings(punct_mappings);
            let digit_ctx = KeyRoutingContext {
                preceded_by_digit: true,
                ..ctx.clone()
            };
            for (virtual_key, modifiers, expected_half, expected_full) in [
                (key_codes::VK_OEM_PERIOD, 0u16, ".", "。"),
                (key_codes::VK_OEM_1, KeyModifiers::SHIFT, ":", "："),
                (key_codes::VK_OEM_COMMA, 0u16, ",", "，"),
            ] {
                let stroke = KeyStroke {
                    virtual_key,
                    modifiers: KeyModifiers(modifiers),
                    ..KeyStroke::default()
                };
                let half = route(&mut punct_session, key_down(stroke), &digit_ctx);
                assert_eq!(committed_text(&half), Some(expected_half));
                let full = route(&mut punct_session, key_down(stroke), &ctx);
                assert_eq!(committed_text(&full), Some(expected_full));
            }
            insert(&mut punct_session, "jia");
            let composing_period = route(
                &mut punct_session,
                key_down(text_stroke(key_codes::VK_OEM_PERIOD, '.')),
                &digit_ctx,
            );
            assert_eq!(committed_text(&composing_period), Some("家。"));
            let mixed = insert(&mut session, "KaiXin");
            assert_eq!(mixed.preedit, "KaiXin");
            assert_eq!(mixed.candidates[0].text, "開心");
            cancel(&mut session);
            let iphone = insert(&mut session, "iPhone");
            assert_eq!(iphone.preedit, "iPhone");
            let iphone_commit = commit(&mut session);
            assert_eq!(
                iphone_commit.committed.as_ref().map(|c| c.text.as_str()),
                Some("iPhone")
            );
        }
        #[test]
        fn preflight_rules_match_engine_key_down_consumption() {
            let engine = make_engine(
                Arc::new(RecordingSink::default()),
                ExtensionConfig::default(),
            );
            let outputs = [
                Output::InsertCode { text: "n".into() },
                Output::CommitText { text: "甲".into() },
                Output::CommitTextAfterComposition { text: "，".into() },
                Output::AlternateTextAfterComposition {
                    first: "“".into(),
                    second: "”".into(),
                },
                Output::MoveCursor { delta: -1 },
                Output::Backspace,
                Output::Delete,
                Output::Cancel,
                Output::Commit,
                Output::SelectCandidate,
                Output::SelectCandidateAt { ordinal: 1 },
                Output::Navigate {
                    nav: CandidateNav::Move { delta: 1 },
                },
                Output::ToggleInputMode,
                Output::Consume,
                Output::PassThrough,
            ];
            let stroke = text_stroke(key_codes::VK_A, 'a');
            for output in outputs {
                let down_mapping = mapping(
                    key_codes::VK_A,
                    Some('a'),
                    Some(InputMode::Chinese),
                    None,
                    Trigger::Down,
                    output.clone(),
                );
                let rule = down_mapping.preflight_rule();
                for composing in [false, true] {
                    let mut session =
                        engine.new_session_with_key_mappings(vec![down_mapping.clone()]);
                    let mut ctx = chinese_context();
                    if composing {
                        let res = insert(&mut session, "ni");
                        ctx.viewport = Some(viewport(
                            res.generation,
                            0,
                            res.candidates.len() as u16,
                            Some(0),
                        ));
                    }
                    let decision = route(&mut session, key_down(stroke), &ctx);
                    let engine_claims_key_down = decision.disposition == KeyDisposition::Consume
                        || (composing && matches!(output, Output::PassThrough));
                    assert_eq!(
                        rule.consumes(composing),
                        engine_claims_key_down,
                        "mismatch for {output:?} composing={composing}"
                    );
                }
                let tap_mapping = KeyMapping {
                    trigger: Trigger::Tap,
                    output,
                    ..down_mapping
                };
                if matches!(tap_mapping.output, Output::ToggleInputMode) {
                    assert_eq!(
                        tap_mapping.preflight_rule().consume,
                        yivacy_rules::KeyPreflightConsume::TapToggle
                    );
                    assert!(!tap_mapping.preflight_rule().consumes(false));
                    assert!(!tap_mapping.preflight_rule().consumes(true));
                } else {
                    assert!(tap_mapping.preflight_rule().consumes(false));
                    assert!(tap_mapping.preflight_rule().consumes(true));
                }
            }
        }
        #[test]
        fn candidate_actions_store_overrides_and_toggle_pinning() {
            let db = TempDb::new("candidate-action-override");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let mut session =
                make_engine(Arc::clone(&store), ExtensionConfig::default()).new_session();
            let typed = insert(&mut session, "nihao");
            let nihao_id = candidate_id(&typed, "你好");
            apply_action(&mut session, nihao_id, CandidateAction::Pin);
            let pinned = refresh(&mut session);
            let pinned_candidate = candidate(&pinned, "你好");
            assert!(pinned_candidate.has_attribute(CandidateAttribute::Pinned));
            assert_eq!(pinned.candidates[0].text, "你好");
            let outcome = apply_action(&mut session, pinned_candidate.id, CandidateAction::Pin);
            assert_eq!(outcome.code, "nihao");
            assert_eq!(outcome.text, "你好");
            assert_eq!(outcome.deleted_entries, 0);
            assert_eq!(store.override_page(0, 8).unwrap().total_count, 0);
            let unpinned = refresh(&mut session);
            assert!(unpinned
                .candidates
                .iter()
                .all(|candidate| !candidate.has_attribute(CandidateAttribute::Pinned)));
            let nihao_id = candidate_id(&unpinned, "你好");
            for (action, kind, weight) in [
                (CandidateAction::Block, CandidateOverrideKind::Blocked, 0),
                (CandidateAction::Pin, CandidateOverrideKind::Pinned, 0),
            ] {
                let outcome = apply_action(&mut session, nihao_id, action);
                assert_eq!(outcome.code, "nihao");
                assert_eq!(outcome.text, "你好");
                assert_eq!(outcome.deleted_entries, 0);
                let page = store.override_page(0, 8).unwrap();
                assert_eq!(page.total_count, 1);
                assert_eq!(page.entries[0].code, "nihao");
                assert_eq!(page.entries[0].text, "你好");
                assert_eq!(page.entries[0].kind, kind);
                assert_eq!(page.entries[0].weight, weight);
            }
            let homophone = apply_action(
                &mut session,
                candidate_id(&unpinned, "泥嚎"),
                CandidateAction::Pin,
            );
            assert_eq!(homophone.code, "nihao");
            assert_eq!(homophone.text, "泥嚎");
            let page = store.override_page(0, 8).unwrap();
            assert_eq!(page.total_count, 2);
            assert!(page
                .entries
                .iter()
                .any(|entry| entry.text == "泥嚎" && entry.kind == CandidateOverrideKind::Pinned));
        }
        #[test]
        fn adjust_count_is_scoped_to_the_canonical_reading() {
            let db = TempDb::new("reading-count");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("行", ["hang"], 100),
                DictionaryEntry::from_syllables("行", ["xing"], 100),
            ]);
            let engine = Engine::from_parameters(dict, EngineParameters::default())
                .unwrap()
                .with_learning_sink(Arc::clone(&store));
            let score = |code: &str| {
                engine
                    .new_session()
                    .handle(Action::InsertText(code.into()))
                    .unwrap()
                    .snapshot.candidates
                    .iter()
                    .find(|c| c.text == "行")
                    .unwrap()
                    .score_q16
            };
            let before = score("xing");
            let mut session = engine.new_session();
            let typed = insert(&mut session, "hang");
            let hang = candidate(&typed, "行");
            let hang_id = hang.id;
            let hang_score = hang.score_q16;
            adjust(&mut session, hang_id, 5);
            let snapshot = store.context_score_snapshot().unwrap();
            assert!(snapshot.phrase_bonus_q16("hang", "行") > 0);
            assert_eq!(snapshot.phrase_bonus_q16("xing", "行"), 0);
            assert!(score("hang") > hang_score);
            assert_eq!(score("xing"), before);
        }
        #[test]
        fn candidate_actions_target_layers_and_delete_preserves_frequency_rows() {
            let db = TempDb::new("candidate-action-count");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let mut session =
                make_engine(Arc::clone(&store), ExtensionConfig::default()).new_session();
            let typed = insert(&mut session, "nihao");
            let nihao_id = candidate_id(&typed, "你好");
            adjust(&mut session, nihao_id, 2);
            assert_eq!(frequency_page(&store).entries[0].frequency, Some(2));
            assert_eq!(permanent_page(&store).total_count, 0);
            store
                .merge_json(
                    r#"{
                "entries": [
                    {
                        "layer": "permanent", "code": "nihao", "text": "你好",
                        "reading": ["ni", "hao"], "frequency": 1, "effective_frequency": 1
                    }
                ],
                "context_bigrams": []
            }"#
                    .as_bytes(),
                )
                .unwrap();
            let probation = refresh(&mut session);
            let probation_candidate = candidate(&probation, "你好");
            assert!(!probation_candidate.has_attribute(CandidateAttribute::User));
            let deleted = delete_user_entry(&mut session, probation_candidate.id);
            assert_eq!(deleted.deleted_entries, 0);
            adjust(&mut session, probation_candidate.id, 1);
            assert_eq!(frequency_page(&store).entries[0].frequency, Some(3));
            store
                .adjust_dictionary_frequency(
                    UserDictionaryLayer::Permanent,
                    "nihao".into(),
                    "你好".into(),
                    1,
                )
                .unwrap();
            refresh(&mut session);
            let refreshed = insert(&mut session, "");
            let user = candidate(&refreshed, "你好");
            assert!(user.has_attribute(CandidateAttribute::User));
            adjust(&mut session, user.id, 3);
            assert_eq!(permanent_page(&store).entries[0].frequency, Some(5));
            let frequency_before = frequency_page(&store);
            let deleted = delete_user_entry(&mut session, user.id);
            assert_eq!(deleted.code, "nihao");
            assert_eq!(deleted.text, "你好");
            assert_eq!(deleted.deleted_entries, 1);
            let frequency_after = frequency_page(&store);
            assert_eq!(frequency_after, frequency_before);
            assert_eq!(permanent_page(&store).total_count, 0);
            let repeated = delete_user_entry(&mut session, user.id);
            assert_eq!(repeated.deleted_entries, 0);
            assert_eq!(frequency_page(&store), frequency_after);
        }
        #[test]
        fn candidate_actions_reject_stale_unknown_undecoded_and_correction_candidates() {
            let sink = Arc::new(RecordingSink::default());
            let mut session =
                make_engine(Arc::clone(&sink), ExtensionConfig::default()).new_session();
            let typed = insert(&mut session, "kaixin");
            let emoji_id = candidate_id(&typed, "😊");
            assert_eq!(
                session
                    .apply_candidate_action(emoji_id, CandidateAction::Block)
                    .unwrap_err()
                    .code(),
                ErrorCode::InvalidInput
            );
            assert_eq!(
                session
                    .apply_candidate_action(u32::MAX, CandidateAction::Block)
                    .unwrap_err()
                    .code(),
                ErrorCode::CandidateOutOfRange
            );
            let _ = session.edit(Action::InsertText("x".into())).unwrap();
            assert!(!session.candidates_current());
            assert_eq!(
                session
                    .apply_candidate_action(emoji_id, CandidateAction::Block)
                    .unwrap_err()
                    .code(),
                ErrorCode::CandidateOutOfRange
            );
            let db = TempDb::new("correction-action");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("北", ["bei"], 1_000),
                DictionaryEntry::from_syllables("京", ["jing"], 1_000),
                DictionaryEntry::from_syllables("北京", ["bei", "jing"], 2_000),
            ]);
            let mut session = Engine::from_parameters(dict, EngineParameters::default())
                .unwrap()
                .with_extension_resources(
                    Arc::new(ExtensionResources::builtin()),
                    ExtensionConfig {
                        emoji_enabled: false,
                        symbol_enabled: false,
                        opencc_profile: OpenCcProfile::Unchanged,
                    },
                )
                .with_learning_sink(Arc::clone(&store))
                .new_session();
            let typed = insert(&mut session, "bejiing");
            let correction = typed
                .candidates
                .iter()
                .find(|candidate| candidate.is_correction())
                .expect("a transposed code recalls a correction candidate");
            let correction_id = correction.id;
            let correction_text = correction.text.clone();
            for action in [
                CandidateAction::Block,
                CandidateAction::Pin,
                CandidateAction::DeleteUserEntry,
                CandidateAction::AdjustCount { delta: 1 },
            ] {
                assert_eq!(
                    session
                        .apply_candidate_action(correction_id, action)
                        .unwrap_err()
                        .code(),
                    ErrorCode::InvalidInput,
                    "{action:?} must reject a correction candidate"
                );
            }
            assert!(session
                .snapshot()
                .candidates
                .iter()
                .any(
                    |candidate| candidate.id == correction_id && candidate.text == correction_text
                ));
            assert_eq!(store.override_page(0, 8).unwrap().total_count, 0);
            for layer in [
                UserDictionaryLayer::Frequency,
                UserDictionaryLayer::Permanent,
            ] {
                assert_eq!(page(&store, layer, "").total_count, 0);
            }
        }
        #[test]
        fn session_capabilities_isolate_learning_and_invalidate_pending_results() {
            let db = TempDb::new("session-capabilities");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let engine = make_engine(Arc::clone(&store), ExtensionConfig::default());
            let mut normal = engine.new_session();
            let mut field = engine.new_session();
            let initial = insert(&mut normal, "nihao");
            assert_ne!(initial.candidates[0].text, "泥嚎");
            select(&mut normal, candidate_id(&initial, "泥嚎"));
            store.flush().unwrap();
            let before = store.stats().accepted;
            assert_eq!(insert(&mut field, "nihao").candidates[0].text, "泥嚎");
            let stale = field.prepare_candidate_query(Arc::new(AtomicBool::new(false)))
                .unwrap().run().unwrap().unwrap();
            let disabled = SessionCapabilities { context: false, learning: false, prediction: false };
            assert!(field.set_capabilities(disabled).unwrap());
            assert!(field.apply_candidate_query(stale).unwrap().is_none());
            assert_eq!(field.snapshot().preedit, "nihao");
            assert!(field.snapshot().candidates.is_empty());
            for ctx in [LeftContext::Provided("外部前文"), LeftContext::Host("外部前文")] {
                field.set_left_context(ctx).unwrap();
            }
            let rows = refresh(&mut field);
            assert_ne!(rows.candidates[0].text, "泥嚎");
            assert!(!field.set_capabilities(disabled).unwrap());
            let id = candidate_id(&rows, "你好");
            assert!(field.apply_candidate_action(id, CandidateAction::Pin).is_err());
            assert_eq!(select(&mut field, id).committed.as_ref().unwrap().text, "你好");
            assert!(field.last_committed_learning_word.is_none());
            assert!(field.gram_context().is_empty() && field.reranker_context(&[]).is_empty());
            assert!(field.predict_next("你好", 5).unwrap().is_empty());
            assert!(matches!(field.candidate_input("ni".into(), &[]).reranker_context, TextScoringContext::Host(text) if text.is_empty()));
            assert_eq!(store.stats().accepted, before);

            assert_eq!(normal.reranker_context(&[]), "泥嚎");
            assert_eq!(insert(&mut normal, "nihao").candidates[0].text, "泥嚎");
            assert!(field.set_capabilities(SessionCapabilities::default()).unwrap());
            assert!(field.last_committed_learning_word.is_none());
            assert!(field.gram_context().is_empty() && field.reranker_context(&[]).is_empty());
            let back = insert(&mut field, "nihao");
            assert_eq!(back.candidates[0].text, "泥嚎");
            select(&mut field, candidate_id(&back, "你好"));
            store.flush().unwrap();
            assert!(store.stats().accepted > before);
        }

        #[test]
        fn context_learning_and_prediction_can_be_changed_independently() {
            let sink = Arc::new(RecordingSink::default());
            let mut field = make_engine(Arc::clone(&sink), ExtensionConfig::default()).new_session();
            let caps = SessionCapabilities::default();
            insert(&mut field, "hanyu");
            commit(&mut field);
            assert_eq!(field.reranker_context(&[]), "汉语");
            assert_eq!(sink.take().len(), 1);

            field.set_capabilities(SessionCapabilities { context: false, ..caps }).unwrap();
            assert!(field.reranker_context(&[]).is_empty());
            insert(&mut field, "nihao");
            commit(&mut field);
            let event = sink.take().pop().unwrap();
            assert!(event.previous_word.is_none());
            assert!(field.last_committed_learning_word.is_none());
            assert!(field.reranker_context(&[]).is_empty());

            field.set_capabilities(SessionCapabilities { learning: false, ..caps }).unwrap();
            insert(&mut field, "hanyu");
            commit(&mut field);
            assert!(sink.take().is_empty());
            assert_eq!(field.reranker_context(&[]), "汉语");
            assert!(field.last_committed_learning_word.is_none());
            let rows = insert(&mut field, "nihao");
            let g = rows.generation;
            field.set_capabilities(SessionCapabilities { learning: false, prediction: false, ..caps }).unwrap();
            assert_eq!(field.snapshot().generation, g);
            assert!(field.candidates_current());
            assert!(field.predict_next("汉语", 5).unwrap().is_empty());
        }

        #[test]
        fn disabled_learning_stops_new_writes_but_keeps_learned_ranking() {
            let db = TempDb::new("learning-switch");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let enabled = make_engine(Arc::clone(&store), ExtensionConfig::default());
            let mut session = enabled.new_session();
            let typed = insert(&mut session, "nihao");
            assert_ne!(typed.candidates[0].text, "泥嚎");
            select(&mut session, candidate_id(&typed, "泥嚎"));
            store.flush().unwrap();
            let learned = frequency_page(&store);
            assert_eq!(learned.total_count, 1);
            let learned_frequency = learned.entries[0].frequency;
            let accepted_before = store.stats().accepted;
            let mut parameters = EngineParameters::default();
            parameters.learning.enabled = false;
            let disabled = make_engine_with_parameters(
                Arc::clone(&store),
                ExtensionConfig::default(),
                parameters,
            );
            let mut session = disabled.new_session();
            let typed = insert(&mut session, "nihao");
            assert_eq!(typed.candidates[0].text, "泥嚎");
            select(&mut session, candidate_id(&typed, "你好"));
            store.flush().unwrap();
            assert_eq!(store.stats().accepted, accepted_before);
            let after = frequency_page(&store);
            assert_eq!(after.total_count, 1);
            assert_eq!(after.entries[0].frequency, learned_frequency);
        }
        fn punctuation_mapping() -> KeyMapping {
            mapping(
                key_codes::VK_OEM_COMMA,
                Some(','),
                Some(InputMode::Chinese),
                Some(true),
                Trigger::Down,
                Output::CommitTextAfterComposition {
                    text: "，".to_owned(),
                },
            )
        }
        fn route_comma(session: &mut Session, index: Option<usize>) -> Arc<Snapshot> {
            let generation = session.snapshot().generation;
            let viewport =
                index.map(|i| viewport(generation, (i / 7 * 7) as u32, 7, Some((i % 7) as u32)));
            route(
                session,
                key_down(text_stroke(key_codes::VK_OEM_COMMA, ',')),
                &KeyRoutingContext {
                    viewport,
                    ..Default::default()
                },
            )
            .snapshot
            .unwrap()
        }
        #[test]
        fn punctuation_after_a_highlighted_prefix_matches_selecting_then_punctuation() {
            let sink = Arc::new(RecordingSink::default());
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("我", ["wo"], 10_000),
                DictionaryEntry::from_syllables("今", ["jin"], 1_000),
                DictionaryEntry::from_syllables("天", ["tian"], 1_000),
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 10_000),
            ]);
            let engine = Engine::from_parameters(dict, EngineParameters::default())
                .unwrap()
                .with_learning_sink(Arc::clone(&sink));
            for (code, corrected) in [("wo'jintain", true), ("wo'jintian", false)] {
                let make = || {
                    let mut session =
                        engine.new_session_with_key_mappings(vec![punctuation_mapping()]);
                    let snapshot = session.handle(Action::InsertText(code.to_owned())).unwrap().snapshot;
                    let index = snapshot
                        .candidates
                        .iter()
                        .position(|candidate| candidate.text == "我")
                        .unwrap();
                    (session, index)
                };
                let (mut split, index) = make();
                let id = split.snapshot().candidates[index].id;
                let _ = split.select_candidate_deferred(id).unwrap();
                assert!(sink.take().is_empty());
                assert_eq!(refresh(&mut split).candidates[0].is_correction(), corrected);
                let separate = route_comma(&mut split, None);
                let separate_learning = sink.take();
                let (mut combined, index) = make();
                let combined = route_comma(&mut combined, Some(index));
                assert_eq!(combined.committed.as_ref().unwrap().text, "我今天，");
                assert_eq!(separate.committed, combined.committed);
                assert_eq!(separate_learning, sink.take());
                assert_eq!(separate_learning.is_empty(), corrected);
            }
        }
        #[test]
        fn punctuation_keeps_processing_when_the_remainder_starts_with_a_pinned_prefix() {
            let db = TempDb::new("punctuation-pinned-prefix");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("我", ["wo"], 1_000),
                DictionaryEntry::from_syllables("今", ["jin"], 1_000),
                DictionaryEntry::from_syllables("天", ["tian"], 1_000),
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 1_000),
            ]);
            store
                .set_override(
                    "jin".into(),
                    "今".into(),
                    CandidateOverrideKind::Pinned,
                )
                .unwrap();
            let engine = Engine::from_parameters(dict, EngineParameters::default())
                .unwrap()
                .with_learning_sink(store);
            let mut session = engine.new_session_with_key_mappings(vec![punctuation_mapping()]);
            insert(&mut session, "jintian");
            assert_eq!(session.snapshot().candidates[0].text, "今");
            assert_eq!(session.snapshot().candidates[0].consumed_code_len, 3);
            let typed = session
                .handle(Action::Cancel)
                .and_then(|_| session.handle(Action::InsertText("wo'jintian".into())))
                .unwrap().snapshot;
            let leading = typed
                .candidates
                .iter()
                .position(|c| c.text == "我")
                .unwrap();
            let committed = route_comma(&mut session, Some(leading));
            assert!(committed.preedit.is_empty());
            assert_eq!(committed.committed.as_ref().unwrap().text, "我今天，");
        }
        #[test]
        fn composed_prefix_partial_selection_recovers_tail_character_and_learns() {
            let sink = Arc::new(RecordingSink::default());
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 10_000),
                DictionaryEntry::from_syllables("天气", ["tian", "qi"], 10_000),
                DictionaryEntry::from_syllables("真", ["zhen"], 5_000),
                DictionaryEntry::from_syllables("好", ["hao"], 10_000),
                DictionaryEntry::from_syllables("号", ["hao"], 5_000),
            ]);
            let engine = Engine::from_parameters(dict, EngineParameters::default())
                .unwrap()
                .with_learning_sink(Arc::clone(&sink));
            let mut session = engine.new_session();
            let typed = insert(&mut session, "jin'tian'tian'qi'zhen'hao");
            assert_eq!(typed.candidates[0].text, "今天天气真好");
            let prefix_id = candidate_id(&typed, "今天天气真");
            let partial = select(&mut session, prefix_id);
            assert!(partial.committed.is_none());
            assert_eq!(partial.status, SnapshotStatus::CandidateVisible);
            assert_eq!(partial.preedit, "今天天气真hao");
            let committed = select(&mut session, candidate_id(&partial, "号"));
            assert_eq!(
                committed.committed.as_ref().map(|item| item.text.as_str()),
                Some("今天天气真号")
            );
            let events = sink.take();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].text, "今天天气真号");
            assert_eq!(events[0].code, "jin'tian'tian'qi'zhen'hao");
            assert_eq!(
                events[0]
                    .token_path
                    .iter()
                    .map(|token| (token.text.as_str(), token.code.as_str()))
                    .collect::<Vec<_>>(),
                vec![
                    ("今天", "jintian"),
                    ("天气", "tianqi"),
                    ("真", "zhen"),
                    ("号", "hao"),
                ]
            );
            let db = TempDb::new("composed-prefix-block");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let mut session = engine.clone().with_learning_sink(store).new_session();
            let code = "jin'tian'tian'qi'zhen'hao";
            let typed = insert(&mut session, code);
            apply_action(
                &mut session,
                candidate_id(&typed, "今天天气真"),
                CandidateAction::Block,
            );
            let refreshed = refresh(&mut session);
            assert_eq!(refreshed.candidates[0].text, "今天天气真好");
            assert!(refreshed.candidates.iter().all(|c| c.text != "今天天气真"));
            drop(session);
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let mut reopened = engine.with_learning_sink(store).new_session();
            let after = insert(&mut reopened, code);
            assert_eq!(after.candidates[0].text, "今天天气真好");
            assert!(after.candidates.iter().all(|c| c.text != "今天天气真"));
        }
        #[test]
        fn raw_code_locked_prefix_and_absolute_cursor_move_work() {
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(sink, ExtensionConfig::default());
            let mut session = engine.new_session();
            assert_eq!(session.raw_code(), "");
            assert_eq!(session.locked_text_utf8_bytes(), 0);

            let res = insert(&mut session, "nihaohanyu");
            assert_eq!(session.raw_code(), "nihaohanyu");
            assert_eq!(session.locked_text_utf8_bytes(), 0);

            let partial = session
                .select_candidate_deferred(candidate_id(&res, "你好"))
                .unwrap().snapshot;
            assert_eq!(partial.preedit, "你好hanyu");
            assert_eq!(session.raw_code(), "nihaohanyu");
            assert_eq!(session.locked_text_utf8_bytes(), "你好".len());

            // Offset inside locked prefix clamps to the start of the active raw suffix.
            let home = session.set_cursor_utf8_bytes(0).unwrap();
            assert_eq!(home.snapshot.cursor_utf16, 2);
            let mid_locked = session.set_cursor_utf8_bytes(3).unwrap();
            assert_eq!(mid_locked.snapshot.cursor_utf16, 2);

            // Offset inside the raw suffix moves directly there.
            let mid_raw = session.set_cursor_utf8_bytes("你好".len() + 3).unwrap();
            assert_eq!(mid_raw.snapshot.cursor_utf16, 5);

            // Large offset clamps to the end of preedit.
            let end = session.set_cursor_utf8_bytes(usize::MAX).unwrap();
            assert_eq!(end.snapshot.cursor_utf16, 7);

            // Backspace restores the locked segment back into the raw code.
            let restored = session.edit(Action::Backspace).unwrap();
            assert_eq!(restored.snapshot.preedit, "nihaohanyu");
            assert_eq!(session.raw_code(), "nihaohanyu");
            assert_eq!(session.locked_text_utf8_bytes(), 0);
            let _ = session.handle(Action::Cancel).unwrap();
            let _ = session.edit(Action::InsertText("你😀a".into())).unwrap();
            let after_emoji = session.set_cursor_chars(2).unwrap();
            assert_eq!(after_emoji.snapshot.cursor_utf16, 3);
            assert_eq!(session.set_cursor_chars(1).unwrap().snapshot.cursor_utf16, 1);
            assert_eq!(after_emoji.snapshot.cursor_utf16, 3);
            assert_eq!(session.set_cursor_chars(usize::MAX).unwrap().snapshot.cursor_utf16, 4);
        }
        #[test]
        fn break_context_releases_host_cache_and_preserves_composition() {
            let engine = make_engine(Arc::new(RecordingSink::default()), ExtensionConfig::default());
            let mut session = engine.new_session();
            session.set_left_context(LeftContext::Host("前台")).unwrap();
            insert(&mut session, "nihao");
            let cache = Arc::downgrade(session.refresh_cache.as_ref().unwrap());

            session.break_context().unwrap();
            assert!(session.refresh_cache.is_none());
            assert!(cache.upgrade().is_none());
            assert!(!session.host_context_authoritative);
            assert!(session.gram_context().is_empty());
            assert!(session.reranker_context(&[]).is_empty());
            assert_eq!(session.snapshot().preedit, "nihao");
            assert!(!session.candidates_current());
            assert_eq!(refresh(&mut session).candidates[0].text, "你好");
            assert!(session.candidates_current());
        }

        #[test]
        fn provided_left_context_self_echo_preserves_learning_and_break_context_clears_it() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 10),
                DictionaryEntry::from_syllables("开新", ["kai", "xin"], 13),
                DictionaryEntry::from_syllables("开心", ["kai", "xin"], 10),
            ]);
            let db = TempDb::new("provided-echo-break");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let mut session = Engine::with_dictionary(dict)
                .with_learning_sink(Arc::clone(&store))
                .new_session();
            for _ in 0..2 {
                reset(&mut session);
                let s = insert(&mut session, "kaixin");
                select(&mut session, candidate_id(&s, "开新"));
            }
            reset(&mut session);
            let s1 = insert(&mut session, "nihao");
            select(&mut session, candidate_id(&s1, "你好"));
            // Self-echo with matching surrounding text keeps cross-commit bigram learning intact.
            session
                .set_left_context(LeftContext::Provided("你好"))
                .unwrap();
            let s2 = insert(&mut session, "kaixin");
            select(&mut session, candidate_id(&s2, "开心"));
            store.flush().unwrap();
            assert!(store.context_score_snapshot().unwrap().score_q16("你好", "开心") > 0);

            // Re-establish context and confirm self-echo keeps cross-commit boost active.
            reset(&mut session);
            let s3 = insert(&mut session, "nihao");
            select(&mut session, candidate_id(&s3, "你好"));
            session
                .set_left_context(LeftContext::Provided("你好"))
                .unwrap();
            let boosted = insert(&mut session, "kaixin");
            assert_eq!(boosted.candidates[0].text, "开心");

            // Explicit break_context clears committed context without wiping active preedit.
            let cache = Arc::clone(session.refresh_cache.as_ref().unwrap());
            session.break_context().unwrap();
            assert!(Arc::ptr_eq(&cache, session.refresh_cache.as_ref().unwrap()));
            assert_eq!(session.snapshot().preedit, "kaixin");
            assert!(!session.candidates_current());
            let after_break = refresh(&mut session);
            assert_eq!(after_break.candidates[0].text, "开新");
            cancel(&mut session);

            // Non-echo surrounding text change clears last_committed_learning_word.
            let s4 = insert(&mut session, "nihao");
            select(&mut session, candidate_id(&s4, "你好"));
            session
                .set_left_context(LeftContext::Provided("其他文本"))
                .unwrap();
            let after_other = insert(&mut session, "kaixin");
            assert_eq!(after_other.candidates[0].text, "开新");
        }
    };
    (engine) => {
        use super::*;
        use yivacy_dict::{DictionaryEntry, MemoryDictionary};
        use yivacy_types::{Action, ErrorCode};
        #[test]
        fn engine_open_loads_resources_and_reports_failing_stage() {
            let corrupt_opts = EngineOpenOptions::with_dictionary_bytes(Arc::new(b"bad".to_vec()));
            let corrupt_err = Engine::open(corrupt_opts)
                .err()
                .expect("corrupt dictionary bytes must fail");
            assert_eq!(corrupt_err.stage, EngineOpenStage::Dictionary);
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 1_000),
                DictionaryEntry::from_syllables("鼻塞", ["bi", "sai"], 500)
                    .with_annotation("鼻塞(sè)"),
            ]);
            let dict_bytes: SharedResourceBytes = Arc::new(dict.to_image_bytes().to_vec());
            let mut gram_opts = EngineOpenOptions::with_dictionary_bytes(Arc::clone(&dict_bytes));
            gram_opts.octagram_bytes = Some(Arc::new(b"corrupt".to_vec()));
            let gram_err = Engine::open(gram_opts)
                .err()
                .expect("invalid octagram should fail");
            assert_eq!(gram_err.stage, EngineOpenStage::Octagram);
            let mut reranker_opts =
                EngineOpenOptions::with_dictionary_bytes(Arc::clone(&dict_bytes));
            reranker_opts.reranker_inputs = Some(NeuralRerankerInputs {
                onnx_bytes: Arc::new(Vec::new()),
                tokenizer_bytes: Arc::new(Vec::new()),
                weights_bytes: Arc::new(Vec::new()),
                dylib_path: None,
                intra_threads: None,
            });
            let reranker_err = Engine::open(reranker_opts)
                .err()
                .expect("invalid reranker should fail when enabled");
            assert_eq!(reranker_err.stage, EngineOpenStage::Reranker);
            let mut bad_params = (*default_engine_parameters()).as_ref().clone();
            bad_params.pinyin.max_correction_edits =
                yivacy_rules::PinyinParameters::CORRECTION_EDIT_LIMIT + 1;
            let mut param_opts = EngineOpenOptions::with_dictionary_bytes(Arc::clone(&dict_bytes));
            param_opts.parameters = Arc::new(bad_params);
            let param_err = Engine::open(param_opts)
                .err()
                .expect("invalid parameters should fail");
            assert_eq!(param_err.stage, EngineOpenStage::Parameters);
            assert_eq!(param_err.error.code(), ErrorCode::InvalidInput);
            let engine =
                Engine::open(EngineOpenOptions::with_dictionary_bytes(dict_bytes)).unwrap();
            assert_eq!(engine.dictionary_size(), 2);
            let mut session = engine.new_session();
            let result = session.handle(Action::InsertText("nihao".into())).unwrap().snapshot;
            assert_eq!(result.candidates[0].text, "你好");
            assert_eq!(result.candidates[0].annotation, None);
            let _ = session.handle(Action::Cancel).unwrap();
            let annotated = session.handle(Action::InsertText("bisai".into())).unwrap().snapshot;
            assert_eq!(annotated.candidates[0].text, "鼻塞");
            assert_eq!(
                annotated.candidates[0].annotation.as_deref(),
                Some("鼻塞(sè)")
            );
            let _ = session.handle(Action::Cancel).unwrap();
            let num_res = session.handle(Action::InsertText("uusz1".into())).unwrap().snapshot;
            assert!(num_res.candidates.iter().any(|c| c.text == "壹"));
        }
        #[test]
        fn valid_full_spelling_sentence_commits_exact_candidate_instead_of_raw_input() {
            let mut entries = vec![
                DictionaryEntry::from_syllables("唐装", ["tang", "zhuang"], 10),
                DictionaryEntry::from_syllables("吗", ["ma"], 10_000),
            ];
            for i in 0..50 {
                entries.push(DictionaryEntry::from_syllables(
                    format!("装{i:02}"),
                    ["yang", "zhuang"],
                    1_000_000 - i * 1_000,
                ));
            }
            let engine = Engine::with_dictionary(MemoryDictionary::new(entries));
            let mut session = engine.new_session();
            let typed = session
                .handle(Action::InsertText("tangzhuangma".into()))
                .unwrap().snapshot;
            assert_eq!(typed.candidates[0].text, "唐装吗");
            assert!(!typed.candidates[0]
                .attributes
                .contains(&yivacy_types::CandidateAttribute::Correction));
            let committed = session.handle(Action::Commit).unwrap().snapshot;
            let result = committed
                .committed
                .as_ref()
                .expect("valid full-spelling sentence should commit a candidate");
            assert_eq!(result.source, yivacy_types::CandidateSource::Dictionary);
            assert_eq!(result.text, "唐装吗");
        }
    };
    (candidates) => {
        use super::*;
        use std::sync::atomic::{AtomicU64, Ordering};
        use yivacy_dict::{DictionaryEntry, MemoryDictionary};
        use yivacy_extensions::{ExtensionResources, LocalDateTime};
        use yivacy_rules::{CandidateOverrideKind, EngineParameters, ExtensionConfig};
        use yivacy_types::candidate_override_code;
        use yivacy_user::LearningStore;
        yivacy_tests!(temp_db);
        fn make_compute_engine(sink: Option<Arc<LearningStore>>) -> Engine {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你", ["ni"], 1_000),
                DictionaryEntry::from_syllables("好", ["hao"], 1_000),
                DictionaryEntry::from_syllables("泥嚎", ["ni", "hao"], 100),
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 200),
                DictionaryEntry::from_syllables("汉语", ["han", "yu"], 2_000),
            ]);
            let resources = Arc::new(ExtensionResources::builtin_with_clock(|| LocalDateTime {
                year: 2026,
                month: 4,
                day: 15,
                weekday: 3,
                hour: 9,
                minute: 30,
                second: 0,
                utc_offset_minutes: 480,
                unix_seconds: 1_776_216_600,
            }));
            let engine = Engine::from_parameters(dict, EngineParameters::default())
                .unwrap()
                .with_extension_resources(
                    resources,
                    ExtensionConfig {
                        emoji_enabled: false,
                        symbol_enabled: false,
                        opencc_profile: OpenCcProfile::Unchanged,
                    },
                );
            match sink {
                Some(sink) => engine.with_learning_sink(sink),
                None => engine,
            }
        }
        fn compute_input(code: &str) -> CandidateInput {
            CandidateInput {
                user_learning: true,
                code: code.to_owned(),
                context: Vec::new(),
                octagram_context: String::new(),
                user_context_word: None,
                reranker_context: yivacy_lm::TextScoringContext::Session(String::new()),
                char_logits_cache: Arc::new(yivacy_lm::CharLogitsCache::new()),
                prior_utf16_len: 0,
                refresh_cache: None,
                next_candidate_id: 1,
                allow_extension: false,
            }
        }
        fn override_key(computation: &CandidateComputation, text: &str) -> String {
            let candidate = computation
                .candidates
                .iter()
                .find(|candidate| candidate.text == text)
                .unwrap_or_else(|| panic!("{text} must be recalled"));
            let metadata = computation
                .learning
                .metadata(candidate.id)
                .expect("dictionary candidates carry decoded metadata");
            candidate_override_code(&candidate.code, &metadata.token_path)
        }
        #[test]
        fn candidate_overrides_filter_block_pin_and_keep_unrelated_ranking() {
            let db = TempDb::new("compute-overrides");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let engine = make_compute_engine(Some(Arc::clone(&store)));
            let baseline = engine
                .compute(&compute_input("nihao"), None)
                .unwrap()
                .unwrap();
            let without_sink = make_compute_engine(None)
                .compute(&compute_input("nihao"), None)
                .unwrap()
                .unwrap();
            assert_eq!(baseline.candidates, without_sink.candidates);
            assert!(baseline.candidates.iter().any(|c| c.text == "你好"));
            let code = override_key(&baseline, "你好");
            assert_eq!(code, "nihao");
            store
                .set_override(
                    code,
                    "你好".to_owned(),
                    CandidateOverrideKind::Blocked,
                )
                .unwrap();
            let blocked = engine
                .compute(&compute_input("nihao"), None)
                .unwrap()
                .unwrap();
            assert!(!blocked.candidates.iter().any(|c| c.text == "你好"));
            let expected: Vec<&str> = baseline
                .candidates
                .iter()
                .map(|candidate| candidate.text.as_str())
                .filter(|text| *text != "你好")
                .collect();
            let remaining: Vec<&str> = blocked
                .candidates
                .iter()
                .map(|candidate| candidate.text.as_str())
                .collect();
            assert_eq!(remaining, expected);
            let pin_code = override_key(&baseline, "泥嚎");
            assert_eq!(pin_code, "nihao");
            store
                .set_override(
                    pin_code,
                    "泥嚎".to_owned(),
                    CandidateOverrideKind::Pinned,
                )
                .unwrap();
            let pinned = engine
                .compute(&compute_input("nihao"), None)
                .unwrap()
                .unwrap();
            assert_eq!(pinned.candidates[0].text, "泥嚎");
            let expected: Vec<&str> = baseline
                .candidates
                .iter()
                .map(|candidate| candidate.text.as_str())
                .filter(|text| *text != "泥嚎" && *text != "你好")
                .collect();
            let rest: Vec<&str> = pinned
                .candidates
                .iter()
                .skip(1)
                .map(|candidate| candidate.text.as_str())
                .collect();
            assert_eq!(rest, expected);
            let db_abbrev = TempDb::new("compute-block-raw-abbreviation");
            let abbrev_store = Arc::new(LearningStore::open(db_abbrev.path()).unwrap());
            let abbrev_engine = make_compute_engine(Some(Arc::clone(&abbrev_store)));
            let input = compute_input("nh");
            let before = abbrev_engine.compute(&input, None).unwrap().unwrap();
            let candidate = before
                .candidates
                .iter()
                .find(|candidate| candidate.text == "你好")
                .unwrap();
            assert_eq!(candidate.code, "nh");
            abbrev_store
                .set_override(
                    "nh".into(),
                    "你好".into(),
                    CandidateOverrideKind::Blocked,
                )
                .unwrap();
            let after = abbrev_engine.compute(&input, None).unwrap().unwrap();
            assert!(!after
                .candidates
                .iter()
                .any(|candidate| candidate.text == "你好"));
        }
        #[test]
        fn blocked_candidates_release_their_quota_slot_to_the_next_candidate() {
            let db = TempDb::new("compute-block-refill");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            store
                .set_override(
                    "zzz".into(),
                    "无关".into(),
                    CandidateOverrideKind::Blocked,
                )
                .unwrap();
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你", ["ni"], 1_000),
                DictionaryEntry::from_syllables("泥", ["ni"], 1_000),
                DictionaryEntry::from_syllables("拟", ["ni"], 1_000),
                DictionaryEntry::from_syllables("好", ["hao"], 1_000),
                DictionaryEntry::from_syllables("号", ["hao"], 1_000),
                DictionaryEntry::from_syllables("浩", ["hao"], 1_000),
                DictionaryEntry::from_syllables("豪", ["hao"], 1_000),
                DictionaryEntry::from_syllables("昊", ["hao"], 1_000),
            ]);
            let engine = Engine::from_parameters(dict, EngineParameters::default())
                .unwrap()
                .with_extension_resources(
                    Arc::new(ExtensionResources::builtin()),
                    ExtensionConfig {
                        emoji_enabled: false,
                        symbol_enabled: false,
                        opencc_profile: OpenCcProfile::Unchanged,
                    },
                )
                .with_learning_sink(Arc::clone(&store));
            let sentences = |computation: &CandidateComputation| -> Vec<String> {
                computation
                    .candidates
                    .iter()
                    .filter(|candidate| {
                        usize::from(candidate.consumed_code_len) == 5
                            && candidate.text.chars().count() == 2
                    })
                    .map(|candidate| candidate.text.clone())
                    .collect()
            };
            let baseline = engine
                .compute(&compute_input("nihao"), None)
                .unwrap()
                .unwrap();
            let before = sentences(&baseline);
            assert_eq!(
                before.len(),
                yivacy_model::MAX_SHORT_SENTENCE_CANDIDATES,
                "the sentence bucket must be full before the block: {before:?}"
            );
            let blocked = before[0].clone();
            store
                .set_override(
                    override_key(&baseline, &blocked),
                    blocked.clone(),
                    CandidateOverrideKind::Blocked,
                )
                .unwrap();
            let after = engine
                .compute(&compute_input("nihao"), None)
                .unwrap()
                .unwrap();
            let refilled = sentences(&after);
            assert!(!refilled.contains(&blocked));
            assert_eq!(
                refilled.len(),
                before.len(),
                "the bucket must stay full after the block: {refilled:?}"
            );
            let introduced: Vec<&String> = refilled
                .iter()
                .filter(|text| !before.contains(text))
                .collect();
            assert_eq!(
                introduced.len(),
                1,
                "exactly one candidate behind the quota must take the freed slot: {refilled:?}"
            );
        }

        #[test]
        fn pinned_reading_survives_span_deduplication_with_real_store() {
            let db = TempDb::new("compute-pinned-reading-spans");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("差", ["cha"], 5_000),
                DictionaryEntry::from_syllables("差", ["chai"], 6_000),
                DictionaryEntry::from_syllables("是", ["shi"], 10_000),
                DictionaryEntry::from_syllables("书", ["shu"], 5_000),
                DictionaryEntry::from_syllables("数", ["shu"], 4_000),
                DictionaryEntry::from_syllables("数", ["shuo"], 6_000),
                DictionaryEntry::from_syllables("都", ["du"], 5_000),
                DictionaryEntry::from_syllables("都", ["dou"], 8_000),
                DictionaryEntry::from_syllables("会", ["hui"], 10_000),
            ]);
            let engine = Engine::from_parameters(dict, EngineParameters::default())
                .unwrap()
                .with_learning_sink(Arc::clone(&store));
            let pin = |code: &str, text: &str| {
                store
                    .set_override(
                        code.to_owned(),
                        text.to_owned(),
                        CandidateOverrideKind::Pinned,
                    )
                    .unwrap();
            };
            let clear = |code: &str, text: &str| {
                store.clear_override(code.to_owned(), text.to_owned()).unwrap();
            };
            let run = |code: &str| engine.compute(&compute_input(code), None).unwrap().unwrap();
            let count_text = |res: &CandidateComputation, text: &str| {
                res.candidates.iter().filter(|c| c.text == text).count()
            };
            let pinned_attr_count = |c: &Candidate| {
                c.attributes
                    .iter()
                    .filter(|&&attr| attr == CandidateAttribute::Pinned)
                    .count()
            };

            pin("cha", "差");
            let chaishi = run("chaishi");
            assert_eq!(count_text(&chaishi, "差"), 1);
            assert_eq!(chaishi.candidates[0].text, "差");
            assert_eq!(chaishi.candidates[0].consumed_code_len, 3);
            assert_eq!(pinned_attr_count(&chaishi.candidates[0]), 1);

            let chait = run("chait");
            assert_eq!(count_text(&chait, "差"), 1);
            assert_eq!(chait.candidates[0].text, "差");
            assert_eq!(chait.candidates[0].consumed_code_len, 3);
            assert_eq!(pinned_attr_count(&chait.candidates[0]), 1);

            let chai = run("chai");
            assert_eq!(count_text(&chai, "差"), 1);
            let chai_cand = chai.candidates.iter().find(|c| c.text == "差").unwrap();
            assert_eq!(chai_cand.consumed_code_len, 4);

            pin("shu", "书");
            let shur_shu = run("shur");
            assert_eq!(count_text(&shur_shu, "书"), 1);
            assert_eq!(shur_shu.candidates[0].text, "书");
            assert_eq!(pinned_attr_count(&shur_shu.candidates[0]), 1);
            clear("shu", "书");

            pin("shu", "数");
            let shur_count = run("shur");
            assert_eq!(count_text(&shur_count, "数"), 1);
            assert_eq!(shur_count.candidates[0].text, "数");
            assert_eq!(pinned_attr_count(&shur_count.candidates[0]), 1);

            // `shuod` splits the valid syllable `shuo` on an ambiguous `o` seam, so `shuo -> 数`
            // must not inherit the pin from `shu -> 数`; an explicit separator recalls `shu -> 数`.
            let shuod = run("shuod");
            assert_eq!(count_text(&shuod, "数"), 1, "shuod: {:?}", shuod.candidates);
            let shuod_cand = shuod.candidates.iter().find(|c| c.text == "数").unwrap();
            assert_eq!(shuod_cand.consumed_code_len, 4);
            assert_eq!(pinned_attr_count(shuod_cand), 0);

            let shu_od = run("shu'od");
            assert_eq!(count_text(&shu_od, "数"), 1, "shu'od: {:?}", shu_od.candidates);
            assert_eq!(shu_od.candidates[0].text, "数");
            assert_eq!(shu_od.candidates[0].consumed_code_len, 4);
            assert_eq!(pinned_attr_count(&shu_od.candidates[0]), 1);

            pin("du", "都");
            let duhui = run("duhui");
            assert_eq!(duhui.candidates[0].text, "都");
            assert_eq!(duhui.candidates[0].consumed_code_len, 2);
            assert_eq!(pinned_attr_count(&duhui.candidates[0]), 1);

            let douhui = run("douhui");
            let dou_cand = douhui.candidates.iter().find(|c| c.text == "都").unwrap();
            assert_eq!(pinned_attr_count(dou_cand), 0);
        }
    };
}
