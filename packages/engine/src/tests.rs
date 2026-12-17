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
            fn path(&self) -> &std::path::Path { &self.0 }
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
        #[cfg(feature = "neural-reranker")]
        fn open_test_reranker() -> yivacy_lm::NeuralReranker {
            let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
            let dylib = std::env::var_os("ORT_DYLIB_PATH")
                .map(std::path::PathBuf::from)
                .filter(|path| path.is_file())
                .or_else(|| {
                    let staged = root.join("build/onnxruntime/onnxruntime.dll");
                    staged.is_file().then_some(staged)
                });
            let dir = root.join("assets/reranker");
            yivacy_lm::NeuralReranker::open_from_bytes(
                &std::fs::read(dir.join("yivacyime_lm_v4.int8.onnx")).unwrap(),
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
        use yivacy_rules::{
            key_codes, CandidateOverrideKind, EngineParameters, ExtensionConfig, InputMode,
            KeyMapping, KeyMappingTrigger, KeyModifiers, KeyOutput, KeyPattern, CandidateNav,
        };
        #[cfg(feature = "neural-reranker")]
        use yivacy_types::CandidateAttribute;
        use yivacy_types::{
            Action, CandidateAction, CandidateSource, ErrorCode, KeyCandidateViewport,
            KeyDisposition, KeyEffect, KeyEventPhase, KeyInputEvent, KeyRoutingContext,
            KeyRoutingDecision, KeyStroke, LearningEvent, LearningSink, SnapshotStatus,
            MAX_PREEDIT_UTF16,
        };
        use yivacy_user::LearningStore;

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

            let res = session.handle(Action::InsertText("hanyu".into())).unwrap();
            assert_eq!(res.status, SnapshotStatus::CandidateVisible);
            let s2t_id = res.candidates.iter().find(|c| c.text == "漢語").unwrap().id;
            assert_eq!(session.teardown_policy(), TeardownPolicy::CommitPreedit);

            // Commit OpenCC-projected candidate still records canonical Simplified token text.
            let committed = session.commit_candidate(s2t_id).unwrap();
            assert_eq!(committed.committed.as_ref().unwrap().text, "漢語");
            let events = sink.take();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].text, "汉语");

            // UTF-16 cursor movement, Delete, Cancel, and MAX_PREEDIT_UTF16 overflow guard.
            session.handle(Action::InsertText("ab".into())).unwrap();
            let moved = session.handle(Action::MoveCursor { delta: -1 }).unwrap();
            assert_eq!(moved.cursor_utf16, 1);
            let _ = session.handle(Action::Delete).unwrap();
            assert_eq!(session.snapshot().preedit, "a");

            let oversized = "a".repeat(MAX_PREEDIT_UTF16 + 1);
            assert_eq!(
                session.handle(Action::InsertText(oversized)).unwrap_err().code(),
                ErrorCode::InputTooLong
            );
            assert_eq!(session.snapshot().preedit, "a");
            let cancelled = session.handle(Action::Cancel).unwrap();
            assert_eq!(cancelled.status, SnapshotStatus::Idle);

            // Cross-thread usage returns InvalidHandle.
            let cross_thread = std::thread::spawn(move || session.handle(Action::Cancel));
            assert_eq!(cross_thread.join().unwrap().unwrap_err().code(), ErrorCode::InvalidHandle);
        }

        #[test]
        fn partial_selection_undo_changed_default_signal_and_learning_store_work() {
            let db = TempDb::new("session-learn");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let engine = make_engine(
                Arc::clone(&store),
                ExtensionConfig::default(),
            );
            let mut session = engine.new_session();

            // Partial selection + suffix hitting MAX_COMMIT_UTF16 leaves composition and snapshot untouched; empty suffix stays deferred.
            let res = session.handle(Action::InsertText("nihao".into())).unwrap();
            let ni_id = res.candidates.iter().find(|c| c.text == "你").unwrap().id;
            let long_suffix = "x".repeat(yivacy_types::MAX_COMMIT_UTF16);
            assert_eq!(
                session.commit_candidate_with_suffix(ni_id, &long_suffix).unwrap_err().code(),
                ErrorCode::ResourceLimit
            );
            assert!(session.candidates_current());
            assert_eq!(session.snapshot().preedit, "nihao");

            let partial_empty_suffix = session.commit_candidate_with_suffix(ni_id, "").unwrap();
            assert_eq!(partial_empty_suffix.preedit, "你hao");
            assert!(!session.candidates_current());
            session.handle(Action::MoveCursor { delta: -3 }).unwrap();
            let undone = session.handle(Action::Backspace).unwrap();
            assert_eq!(undone.preedit, "nihao");

            let res = session.refresh_candidates().unwrap();
            let ni_id = res.candidates.iter().find(|c| c.text == "你").unwrap().id;
            let partial = session.select_candidate_deferred(ni_id).unwrap();
            assert_eq!(partial.preedit, "你hao");
            session.handle(Action::MoveCursor { delta: -3 }).unwrap();
            let undone = session.handle(Action::Backspace).unwrap();
            assert_eq!(undone.preedit, "nihao");

            // Selecting low-weight "泥嚎" (rank > 0) records changed_default and boosts it to rank 0.
            let refreshed = session.refresh_candidates().unwrap();
            assert_ne!(refreshed.candidates[0].text, "泥嚎");
            let target = refreshed
                .candidates
                .iter()
                .find(|c| c.text == "泥嚎")
                .unwrap()
                .id;
            let committed = session.commit_candidate(target).unwrap();
            assert_eq!(committed.committed.as_ref().unwrap().text, "泥嚎");
            store.flush().unwrap();

            let again = session.handle(Action::InsertText("nihao".into())).unwrap();
            assert_eq!(again.candidates[0].text, "泥嚎");
            session.handle(Action::Cancel).unwrap();
            assert_eq!(
                store
                    .dictionary_page(yivacy_user::UserDictionaryLayer::Frequency, 0, 8, yivacy_user::UserDictionarySort::Alphabetical, String::new())
                    .unwrap()
                    .total_count,
                1
            );
            assert_eq!(
                store
                    .dictionary_page(yivacy_user::UserDictionaryLayer::Permanent, 0, 8, yivacy_user::UserDictionarySort::Alphabetical, String::new())
                    .unwrap()
                    .total_count,
                0
            );

            let check_permanent = |text: &str, frequency, probation| {
                let page = store.dictionary_page(
                    yivacy_user::UserDictionaryLayer::Permanent, 0, 8,
                    yivacy_user::UserDictionarySort::Alphabetical, text.into(),
                ).unwrap();
                assert_eq!(page.total_count, 1);
                assert_eq!(page.entries[0].text, text);
                assert_eq!(page.entries[0].frequency, Some(frequency));
                assert_eq!(page.entries[0].probation, probation);
            };

            // A non-default composition starts probation alongside its ordinary tokens.
            let composed = session.handle(Action::InsertText("nihaohanyu".into())).unwrap();
            let composed_id = composed
                .candidates
                .iter()
                .find(|c| c.text == "你好汉语")
                .expect("nihaohanyu composes 你好汉语")
                .id;
            session.commit_candidate(composed_id).unwrap();
            store.flush().unwrap();
            let composed_freq = store
                .dictionary_page(yivacy_user::UserDictionaryLayer::Frequency, 0, 8, yivacy_user::UserDictionarySort::Alphabetical, String::new())
                .unwrap();
            assert_eq!(
                composed_freq.total_count, 3,
                "frequency entries: {:?}",
                composed_freq.entries
            );
            assert!(composed_freq.entries.iter().any(|entry| entry.text == "你好" && entry.frequency == Some(1)));
            assert!(composed_freq.entries.iter().any(|entry| entry.text == "汉语" && entry.frequency == Some(1)));
            assert!(composed_freq.entries.iter().all(|entry| !entry.probation && entry.text != "你好汉语"));
            check_permanent("你好汉语", 1, true);
            assert!(
                store
                    .context_score_snapshot()
                    .unwrap()
                    .score_q16("你好", "汉语")
                    > 0
            );

            // Partial-selection commit ("你好" + "开心" + "汉语" = 6 chars, within default max 6)
            // reaches maturity on the third commit.
            let long_partial = session
                .handle(Action::InsertText("nihaokaixinhanyu".into()))
                .unwrap();
            let nihao_id = long_partial
                .candidates
                .iter()
                .find(|c| c.text == "你好")
                .unwrap()
                .id;
            let step1 = session.commit_candidate(nihao_id).unwrap();
            let kaixin_id = step1
                .candidates
                .iter()
                .find(|c| c.text == "开心")
                .unwrap()
                .id;
            let step2 = session.commit_candidate(kaixin_id).unwrap();
            let hanyu_id = step2
                .candidates
                .iter()
                .find(|c| c.text == "汉语")
                .unwrap()
                .id;
            let committed_perm = session.commit_candidate(hanyu_id).unwrap();
            assert_eq!(committed_perm.committed.as_ref().unwrap().text, "你好开心汉语");
            store.flush().unwrap();
            let freq_page = store
                .dictionary_page(yivacy_user::UserDictionaryLayer::Frequency, 0, 8, yivacy_user::UserDictionarySort::Alphabetical, String::new())
                .unwrap();
            assert_eq!(freq_page.total_count, 4);
            check_permanent("你好开心汉语", 1, true);
            assert!(freq_page.entries.iter().any(|entry| entry.text == "你好" && entry.frequency == Some(2)));
            assert!(freq_page.entries.iter().any(|entry| entry.text == "开心" && entry.frequency == Some(1)));
            assert!(freq_page.entries.iter().any(|entry| entry.text == "汉语" && entry.frequency == Some(2)));

            let second_commit = session
                .handle(Action::InsertText("nihaokaixinhanyu".into()))
                .unwrap();
            let second_id = second_commit
                .candidates
                .iter()
                .find(|c| c.text == "你好开心汉语")
                .expect("decoder composes the phrase during probation")
                .id;
            session.commit_candidate(second_id).unwrap();
            store.flush().unwrap();
            check_permanent("你好开心汉语", 2, true);

            let third_commit = session
                .handle(Action::InsertText("nihaokaixinhanyu".into()))
                .unwrap();
            let third_id = third_commit
                .candidates
                .iter()
                .find(|c| c.text == "你好开心汉语")
                .expect("decoder composes the phrase during probation")
                .id;
            session.commit_candidate(third_id).unwrap();
            store.flush().unwrap();
            check_permanent("你好开心汉语", 3, false);

            // Follow-up one-shot commit of the already-permanent phrase increments Permanent frequency.
            let again_perm = session
                .handle(Action::InsertText("nihaokaixinhanyu".into()))
                .unwrap();
            let perm_id = again_perm
                .candidates
                .iter()
                .find(|c| c.text == "你好开心汉语")
                .expect("permanent phrase recalled")
                .id;
            session.commit_candidate(perm_id).unwrap();
            store.flush().unwrap();
            check_permanent("你好开心汉语", 4, false);
            let frequency = store.dictionary_page(
                yivacy_user::UserDictionaryLayer::Frequency, 0, 8,
                yivacy_user::UserDictionarySort::Alphabetical, String::new(),
            ).unwrap();
            assert_eq!(frequency.total_count, 4);
            assert!(frequency.entries.iter().all(|entry| entry.text != "你好开心汉语"));
        }

        #[test]
        fn composed_sentence_counts_each_token_without_becoming_user_entry() {
            let db = TempDb::new("token-frequency");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let engine = make_engine(Arc::clone(&store), ExtensionConfig::default());
            let mut session = engine.new_session();

            // Seed a permanent user word that also appears inside a composed sentence.
            store.merge_json(r#"{
                "entries": [
                    {
                        "layer": "permanent", "code": "nihao", "text": "你好",
                        "reading": ["ni", "hao"], "frequency": 1, "effective_frequency": 1
                    }
                ],
                "context_bigrams": []
            }"#.as_bytes()).unwrap();

            let composed = session.handle(Action::InsertText("nihaohanyu".into())).unwrap();
            let composed_candidate = composed
                .candidates
                .iter()
                .find(|c| c.text == "你好汉语")
                .expect("nihaohanyu composes 你好汉语");
            // Only a whole user entry carries the User attribute; a composition of
            // user-word tokens must not be marked as one.
            assert!(!composed_candidate.has_attribute(yivacy_types::CandidateAttribute::User));
            session.commit_candidate(composed_candidate.id).unwrap();
            store.flush().unwrap();

            // The user-word token keeps counting in its permanent row.
            let permanent = store
                .dictionary_page(yivacy_user::UserDictionaryLayer::Permanent, 0, 8, yivacy_user::UserDictionarySort::Alphabetical, String::new())
                .unwrap();
            assert_eq!(permanent.total_count, 1);
            assert_eq!(permanent.entries[0].text, "你好");
            assert_eq!(permanent.entries[0].frequency, Some(2));

            // The ordinary dictionary token gains its own frequency row.
            let frequency = store
                .dictionary_page(yivacy_user::UserDictionaryLayer::Frequency, 0, 8, yivacy_user::UserDictionarySort::Alphabetical, String::new())
                .unwrap();
            assert_eq!(frequency.total_count, 1);
            assert_eq!(frequency.entries[0].text, "汉语");
            assert_eq!(frequency.entries[0].frequency, Some(1));

            // A whole user word still carries the attribute and counts once, not twice.
            let word = session.handle(Action::InsertText("nihao".into())).unwrap();
            let user_word = word
                .candidates
                .iter()
                .find(|c| c.text == "你好")
                .expect("nihao recalls the user word");
            assert!(user_word.has_attribute(yivacy_types::CandidateAttribute::User));
            session.commit_candidate(user_word.id).unwrap();
            store.flush().unwrap();
            let permanent = store
                .dictionary_page(yivacy_user::UserDictionaryLayer::Permanent, 0, 8, yivacy_user::UserDictionarySort::Alphabetical, String::new())
                .unwrap();
            assert_eq!(permanent.entries[0].frequency, Some(3));
            assert_eq!(
                store
                    .dictionary_page(yivacy_user::UserDictionaryLayer::Frequency, 0, 8, yivacy_user::UserDictionarySort::Alphabetical, String::new())
                    .unwrap()
                    .total_count,
                1
            );
        }

        #[test]
        fn direct_non_default_selection_auto_learns_short_phrases_only() {
            // 1. Verify emitted PhraseLearningMode via RecordingSink across all 4 cases.
            let sink = Arc::new(RecordingSink::default());
            let sink_engine = make_engine(Arc::clone(&sink), ExtensionConfig::default());
            let mut sink_session = sink_engine.new_session();

            // (b) Default candidate #1 (changed_default == false) for a 4-char composed phrase -> ContextOnly.
            let snap = sink_session
                .handle(Action::InsertText("nihaohanyu".into()))
                .unwrap();
            assert_eq!(snap.candidates[0].text, "你好汉语");
            sink_session.commit_candidate(snap.candidates[0].id).unwrap();
            let events = sink.take();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].text, "你好汉语");
            assert_eq!(events[0].phrase_mode, yivacy_types::PhraseLearningMode::ContextOnly);
            assert!(events[0].selection_signals.iter().all(|s| !s.changed_default));

            // (a) Direct non-default selection (changed_default == true) for a 4-char composed phrase -> PromoteWhenMature.
            let snap = sink_session
                .handle(Action::InsertText("nihaohanyu".into()))
                .unwrap();
            let non_default_short = snap
                .candidates
                .iter()
                .enumerate()
                .find(|(idx, c)| *idx > 0 && c.text == "泥嚎汉语")
                .map(|(_, c)| c.id)
                .expect("nihaohanyu offers non-default 泥嚎汉语");
            sink_session.commit_candidate(non_default_short).unwrap();
            let events = sink.take();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].text, "泥嚎汉语");
            assert_eq!(
                events[0].phrase_mode,
                yivacy_types::PhraseLearningMode::PromoteWhenMature
            );
            assert!(events[0].selection_signals.iter().any(|s| s.changed_default));

            // (c) Direct non-default selection for a 6-char composed sentence (no partial_selection) -> ContextOnly.
            let snap = sink_session
                .handle(Action::InsertText("nihaokaixinhanyu".into()))
                .unwrap();
            let non_default_long = snap
                .candidates
                .iter()
                .enumerate()
                .find(|(idx, c)| *idx > 0 && c.text == "泥嚎开心汉语")
                .map(|(_, c)| c.id)
                .expect("nihaokaixinhanyu offers non-default 泥嚎开心汉语");
            sink_session.commit_candidate(non_default_long).unwrap();
            let events = sink.take();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].text, "泥嚎开心汉语");
            assert_eq!(events[0].phrase_mode, yivacy_types::PhraseLearningMode::ContextOnly);
            assert!(events[0].selection_signals.iter().any(|s| s.changed_default));

            // (d) Partial selection for a 6-char phrase still emits PromoteWhenMature.
            let step0 = sink_session
                .handle(Action::InsertText("nihaokaixinhanyu".into()))
                .unwrap();
            let nihao_id = step0.candidates.iter().find(|c| c.text == "你好").unwrap().id;
            let step1 = sink_session.commit_candidate(nihao_id).unwrap();
            let kaixin_id = step1.candidates.iter().find(|c| c.text == "开心").unwrap().id;
            let step2 = sink_session.commit_candidate(kaixin_id).unwrap();
            let hanyu_id = step2.candidates.iter().find(|c| c.text == "汉语").unwrap().id;
            sink_session.commit_candidate(hanyu_id).unwrap();
            let events = sink.take();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].text, "你好开心汉语");
            assert_eq!(
                events[0].phrase_mode,
                yivacy_types::PhraseLearningMode::PromoteWhenMature
            );

            // 2. Verify LearningStore persistence & promotion threshold end-to-end.
            let db = TempDb::new("direct-non-default-learn");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let engine = make_engine(Arc::clone(&store), ExtensionConfig::default());
            let mut session = engine.new_session();

            // (b) Default #1 commit of 4-char composed phrase does not enter Frequency or Permanent.
            let snap = session.handle(Action::InsertText("nihaohanyu".into())).unwrap();
            assert_eq!(snap.candidates[0].text, "你好汉语");
            session.commit_candidate(snap.candidates[0].id).unwrap();
            store.flush().unwrap();
            let freq = store
                .dictionary_page(
                    yivacy_user::UserDictionaryLayer::Frequency,
                    0,
                    16,
                    yivacy_user::UserDictionarySort::Alphabetical,
                    String::new(),
                )
                .unwrap();
            assert!(!freq.entries.iter().any(|e| e.text == "你好汉语"));
            assert_eq!(
                store
                    .dictionary_page(
                        yivacy_user::UserDictionaryLayer::Permanent,
                        0,
                        16,
                        yivacy_user::UserDictionarySort::Alphabetical,
                        String::new(),
                    )
                    .unwrap()
                    .total_count,
                0
            );

            // (c) Non-default 6-char composed sentence does not enter Frequency or Permanent.
            let snap = session
                .handle(Action::InsertText("nihaokaixinhanyu".into()))
                .unwrap();
            let non_default_long = snap
                .candidates
                .iter()
                .enumerate()
                .find(|(idx, c)| *idx > 0 && c.text == "泥嚎开心汉语")
                .map(|(_, c)| c.id)
                .unwrap();
            session.commit_candidate(non_default_long).unwrap();
            store.flush().unwrap();
            let freq = store
                .dictionary_page(
                    yivacy_user::UserDictionaryLayer::Frequency,
                    0,
                    16,
                    yivacy_user::UserDictionarySort::Alphabetical,
                    String::new(),
                )
                .unwrap();
            assert!(!freq.entries.iter().any(|e| e.text == "泥嚎开心汉语"));
            assert_eq!(
                store
                    .dictionary_page(
                        yivacy_user::UserDictionaryLayer::Permanent,
                        0,
                        16,
                        yivacy_user::UserDictionarySort::Alphabetical,
                        String::new(),
                    )
                    .unwrap()
                    .total_count,
                0
            );

            // The permanent row starts on probation and becomes active on the second commit.
            let db_short = TempDb::new("direct-non-default-short");
            let store_short = Arc::new(LearningStore::open(db_short.path()).unwrap());
            let engine_short = make_engine(Arc::clone(&store_short), ExtensionConfig::default());
            let mut session_short = engine_short.new_session();

            let snap = session_short
                .handle(Action::InsertText("nihaohanyu".into()))
                .unwrap();
            let non_default_short = snap
                .candidates
                .iter()
                .enumerate()
                .find(|(idx, c)| *idx > 0 && c.text == "泥嚎汉语")
                .map(|(_, c)| c.id)
                .unwrap();
            session_short.commit_candidate(non_default_short).unwrap();
            store_short.flush().unwrap();
            let freq = store_short
                .dictionary_page(
                    yivacy_user::UserDictionaryLayer::Frequency,
                    0,
                    16,
                    yivacy_user::UserDictionarySort::Alphabetical,
                    String::new(),
                )
                .unwrap();
            assert!(freq.entries.iter().all(|entry| entry.text != "泥嚎汉语"));
            let probation = store_short.dictionary_page(
                yivacy_user::UserDictionaryLayer::Permanent, 0, 16,
                yivacy_user::UserDictionarySort::Alphabetical, String::new(),
            ).unwrap();
            assert_eq!(probation.total_count, 1);
            assert_eq!(probation.entries[0].text, "泥嚎汉语");
            assert_eq!(probation.entries[0].frequency, Some(1));
            assert!(probation.entries[0].probation);
            let in_learned_layer = || {
                let snapshot = store_short.context_score_snapshot().unwrap();
                let Some(layer) = snapshot.learned_word_layer() else {
                    return false;
                };
                let trie = layer.reading_trie();
                ["ni", "hao", "han", "yu"].into_iter()
                    .try_fold(trie.root(), |node, syllable| trie.child(node, syllable))
                    .and_then(|node| trie.group_index(node))
                    .and_then(|index| layer.group(index))
                    .is_some_and(|group| group.words.iter().any(|word| word.text == "泥嚎汉语"))
            };
            assert!(!in_learned_layer());
            let pending = store_short.context_score_snapshot().unwrap();
            assert!(pending.has_learned_phrase("nihaohanyu", "泥嚎汉语"));
            assert!(!pending.is_permanent_phrase("nihaohanyu", "泥嚎汉语"));
            assert_eq!(pending.phrase_bonus_q16("nihaohanyu", "泥嚎汉语"), 0);

            session_short
                .handle(Action::InsertText("nihaohanyu".into()))
                .unwrap();
            let snap2 = session_short.refresh_candidates().unwrap();
            let composed = snap2
                .candidates
                .iter()
                .find(|c| c.text == "泥嚎汉语")
                .expect("the decoder can still compose the two dictionary words");
            assert!(!composed.has_attribute(yivacy_types::CandidateAttribute::User));
            session_short.commit_candidate(composed.id).unwrap();
            store_short.flush().unwrap();
            let perm = store_short
                .dictionary_page(
                    yivacy_user::UserDictionaryLayer::Permanent,
                    0,
                    16,
                    yivacy_user::UserDictionarySort::Alphabetical,
                    String::new(),
                )
                .unwrap();
            assert_eq!(perm.total_count, 1);
            assert_eq!(perm.entries[0].text, "泥嚎汉语");
            assert_eq!(
                perm.entries[0].frequency,
                Some(yivacy_rules::learning_defaults::SHORT_PHRASE_PROMOTION_THRESHOLD as u64)
            );
            assert!(!perm.entries[0].probation);
            assert!(in_learned_layer());
            let active = store_short.context_score_snapshot().unwrap();
            assert!(active.is_permanent_phrase("nihaohanyu", "泥嚎汉语"));
            assert!(active.phrase_bonus_q16("nihaohanyu", "泥嚎汉语") > 0);
            session_short.handle(Action::InsertText("nihaohanyu".into())).unwrap();
            let recalled = session_short.refresh_candidates().unwrap();
            assert!(recalled.candidates.iter().any(|candidate| {
                candidate.text == "泥嚎汉语" && candidate.has_attribute(yivacy_types::CandidateAttribute::User)
            }));
        }

        #[test]
        fn backspace_restores_every_locked_segment_to_the_raw_code() {
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(sink, ExtensionConfig::default());
            let mut session = engine.new_session();

            // Lock two segments and keep "ni" as trailing raw code.
            let res = session.handle(Action::InsertText("nihaoni".into())).unwrap();
            let ni_id = res.candidates.iter().find(|c| c.text == "你").unwrap().id;
            let partial = session.select_candidate_deferred(ni_id).unwrap();
            assert_eq!(partial.preedit, "你haoni");
            let refreshed = session.refresh_candidates().unwrap();
            let hao_id = refreshed.candidates.iter().find(|c| c.text == "好").unwrap().id;
            let partial = session.select_candidate_deferred(hao_id).unwrap();
            assert_eq!(partial.preedit, "你好ni");

            // One backspace drops all locked segments and restarts from the raw code.
            let restored = session.edit(Action::Backspace).unwrap();
            assert_eq!(restored.snapshot.preedit, "nihaoni");
            assert_eq!(restored.snapshot.cursor_utf16, 7);
            assert!(!session.candidates_current());
            let refreshed = session.refresh_candidates().unwrap();
            assert_eq!(refreshed.preedit, "nihaoni");
            assert!(refreshed.candidates.iter().any(|c| c.text == "你"));

            // Without locked segments the next backspace deletes a raw character.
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
                let mut res = session.handle(Action::InsertText(code.into())).unwrap();
                for &text in steps {
                    let id = res
                        .candidates
                        .iter()
                        .find(|c| c.text == text)
                        .unwrap()
                        .id;
                    res = session.commit_candidate(id).unwrap();
                }
                res
            };

            // 1) Upper bound = 6: 7-char partial selection ("你好"+"开心"+"汉语"+"词") goes ContextOnly,
            // while 2-char OOV phrase ("甲"+"乙") promotes on 2nd occurrence.
            let db = TempDb::new("learning-filters");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let engine = Engine::with_dictionary(dict.clone()).with_learning_sink(Arc::clone(&store));
            let mut session = engine.new_session();

            let committed_over = commit_steps(
                &mut session,
                "nihaokaixinhanyuci",
                &["你好", "开心", "汉语", "词"],
            );
            assert_eq!(committed_over.committed.as_ref().unwrap().text, "你好开心汉语词");
            store.flush().unwrap();
            assert!(!store
                .context_score_snapshot()
                .unwrap()
                .has_learned_phrase("nihaokaixinhanyuci", "你好开心汉语词"));
            assert!(store.context_score_snapshot().unwrap().score_q16("汉语", "词") > 0);

            // Static dictionary phrase via partial selection ("你"+"好" -> "你好") stays in Frequency only.
            for _ in 0..3 {
                commit_steps(&mut session, "nihao", &["你", "好"]);
            }
            store.flush().unwrap();
            assert!(!store
                .context_score_snapshot()
                .unwrap()
                .is_permanent_phrase("nihao", "你好"));
            assert!(store
                .context_score_snapshot()
                .unwrap()
                .has_learned_phrase("nihao", "你好"));

            // 5 fragmented single-char tokens ("甲"+"乙"+"丙"+"丁"+"戊") are filtered out to ContextOnly.
            commit_steps(&mut session, "jiayibingdingwu", &["甲", "乙", "丙", "丁", "戊"]);
            store.flush().unwrap();
            assert!(!store
                .context_score_snapshot()
                .unwrap()
                .has_learned_phrase("jiayibingdingwu", "甲乙丙丁戊"));

            // Short 2-char OOV phrase ("甲"+"乙") promotes on 2nd occurrence.
            commit_steps(&mut session, "jiayi", &["甲", "乙"]);
            store.flush().unwrap();
            assert!(!store
                .context_score_snapshot()
                .unwrap()
                .is_permanent_phrase("jiayi", "甲乙"));
            commit_steps(&mut session, "jiayi", &["甲乙"]);
            store.flush().unwrap();
            assert!(store
                .context_score_snapshot()
                .unwrap()
                .is_permanent_phrase("jiayi", "甲乙"));

            // Cross-commit bigram: two unbroken commits record ("你好", "开心"), whereas Action::Reset breaks it.
            session.handle(Action::Reset).unwrap();
            commit_steps(&mut session, "nihao", &["你好"]);
            commit_steps(&mut session, "kaixin", &["开心"]);
            store.flush().unwrap();
            assert!(store.context_score_snapshot().unwrap().score_q16("你好", "开心") > 0);

            // Re-commit "你好" and query "kaixin": cross-commit bigram must boost "开心"
            // above a higher-static-weight homophone, and Action::Reset must clear it.
            let boost_dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 10),
                DictionaryEntry::from_syllables("开新", ["kai", "xin"], 13),
                DictionaryEntry::from_syllables("开心", ["kai", "xin"], 10),
            ]);
            let boost_db = TempDb::new("cross-commit-boost");
            let boost_store = Arc::new(LearningStore::open(boost_db.path()).unwrap());
            let boost_engine =
                Engine::with_dictionary(boost_dict).with_learning_sink(Arc::clone(&boost_store));
            let mut boost_session = boost_engine.new_session();
            for _ in 0..2 {
                boost_session.handle(Action::Reset).unwrap();
                commit_steps(&mut boost_session, "kaixin", &["开新"]);
            }
            boost_session.handle(Action::Reset).unwrap();
            commit_steps(&mut boost_session, "nihao", &["你好"]);
            commit_steps(&mut boost_session, "kaixin", &["开心"]);
            boost_store.flush().unwrap();

            boost_session.handle(Action::Reset).unwrap();
            let baseline = boost_session
                .handle(Action::InsertText("kaixin".into()))
                .unwrap();
            assert_eq!(baseline.candidates[0].text, "开新");
            boost_session.handle(Action::Cancel).unwrap();

            commit_steps(&mut boost_session, "nihao", &["你好"]);
            let boosted = boost_session
                .handle(Action::InsertText("kaixin".into()))
                .unwrap();
            assert_eq!(
                boosted.candidates[0].text, "开心",
                "boosted={:?}",
                boosted.candidates
            );
            assert!(
                !boosted.candidates[0]
                    .attributes
                    .contains(&yivacy_types::CandidateAttribute::Gram),
                "cross-commit user_context_word must not trigger Octagram Gram attribute"
            );

            boost_session.handle(Action::Reset).unwrap();
            let after_reset = boost_session
                .handle(Action::InsertText("kaixin".into()))
                .unwrap();
            assert_eq!(after_reset.candidates[0].text, "开新");

            session.handle(Action::Reset).unwrap();
            commit_steps(&mut session, "bing", &["丙"]);
            store.flush().unwrap();
            let page = store.bigram_page(
                0, 32, yivacy_user::UserDictionarySort::Alphabetical, "开心".into(),
            ).unwrap();
            assert_eq!(page.total_count, page.entries.len() as u64);
            assert!(page.entries.iter().any(|row| {
                row.previous_word == "你好" && row.next_word == "开心"
            }));
            assert!(!page.entries.iter().any(|row| {
                row.previous_word == "开心" && row.next_word == "丙"
            }));

            // 2) max_auto_learn_chars = 0 disables auto phrase creation completely.
            let mut zero_params = yivacy_rules::EngineParameters::default();
            zero_params.learning.max_auto_learn_chars = 0;
            let zero_db = TempDb::new("learning-zero-cap");
            let zero_store = Arc::new(LearningStore::open(zero_db.path()).unwrap());
            let zero_engine = Engine::from_parameters(dict, zero_params)
                .unwrap()
                .with_learning_sink(Arc::clone(&zero_store));
            let mut zero_session = zero_engine.new_session();
            commit_steps(&mut zero_session, "jiayi", &["甲", "乙"]);
            zero_store.flush().unwrap();
            assert!(!zero_store
                .context_score_snapshot()
                .unwrap()
                .has_learned_phrase("jiayi", "甲乙"));
            assert!(zero_store.context_score_snapshot().unwrap().score_q16("甲", "乙") > 0);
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
            let query1 = session.prepare_candidate_query(Arc::clone(&cancel1)).unwrap();
            let stale_result = query1.run().unwrap().unwrap();

            // A newer edit invalidates/cancels previous revision before stale_result is applied.
            let cancel2 = Arc::new(AtomicBool::new(false));
            let _query2 = session.prepare_candidate_query(Arc::clone(&cancel2)).unwrap();
            assert!(cancel1.load(Ordering::Acquire));

            let edit2 = session.edit(Action::InsertText("hao".into())).unwrap();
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
                ..KeyRoutingContext::default()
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
            assert_eq!(down.disposition, KeyDisposition::PassThrough);
            assert!(down.effect.is_none());
            assert!(down.awaits_release);
            let up = session
                .route_key_event(KeyInputEvent { phase: KeyEventPhase::Up, stroke: shift_down }, &ctx)
                .unwrap();
            assert_eq!(up.effect, Some(KeyEffect::ToggleInputMode));
            assert_eq!(up.disposition, KeyDisposition::PassThrough);
            assert!(!up.awaits_release);

            // Chorded Shift + A cancels tap gesture.
            let _ = session.route_key_event(KeyInputEvent { phase: KeyEventPhase::Down, stroke: shift_down }, &ctx).unwrap();
            let chord_a = KeyStroke {
                virtual_key: key_codes::VK_A,
                unicode: Some('A'),
                modifiers: KeyModifiers(KeyModifiers::SHIFT),
                ..KeyStroke::text('A')
            };
            let chord = session.route_key_event(KeyInputEvent { phase: KeyEventPhase::Down, stroke: chord_a }, &ctx).unwrap();
            assert!(!chord.awaits_release);
            let shift_up = session
                .route_key_event(KeyInputEvent { phase: KeyEventPhase::Up, stroke: shift_down }, &ctx)
                .unwrap();
            assert!(shift_up.effect.is_none());

            // Host-reported tap_chorded cancels the tap gesture on KeyUp and resets it for later taps.
            let _ = session.route_key_event(KeyInputEvent { phase: KeyEventPhase::Down, stroke: shift_down }, &ctx).unwrap();
            let chorded_up = session
                .route_key_event(
                    KeyInputEvent { phase: KeyEventPhase::Up, stroke: shift_down },
                    &KeyRoutingContext {
                        tap_chorded: true,
                        ..ctx.clone()
                    },
                )
                .unwrap();
            assert!(chorded_up.effect.is_none());
            assert_eq!(chorded_up.disposition, KeyDisposition::PassThrough);

            // Subsequent tap on the opposite Shift still triggers ToggleInputMode cleanly.
            let rshift = KeyStroke {
                scan_code: key_codes::SC_RSHIFT,
                ..shift_down
            };
            let rdown = session
                .route_key_event(KeyInputEvent { phase: KeyEventPhase::Down, stroke: rshift }, &ctx)
                .unwrap();
            assert!(rdown.awaits_release);
            let rup = session
                .route_key_event(KeyInputEvent { phase: KeyEventPhase::Up, stroke: rshift }, &ctx)
                .unwrap();
            assert_eq!(rup.effect, Some(KeyEffect::ToggleInputMode));

            // Shift pressed while Ctrl is held is a chord, not a tap.
            let ctrl_shift = KeyStroke { modifiers: KeyModifiers(KeyModifiers::SHIFT | KeyModifiers::CONTROL), ..shift_down };
            let _ = session.route_key_event(KeyInputEvent { phase: KeyEventPhase::Down, stroke: ctrl_shift }, &ctx).unwrap();
            let held = session
                .route_key_event(KeyInputEvent { phase: KeyEventPhase::Up, stroke: ctrl_shift }, &ctx)
                .unwrap();
            assert!(held.effect.is_none());

            // The release of a key without a tap mapping passes through.
            let a_up = session
                .route_key_event(KeyInputEvent { phase: KeyEventPhase::Up, stroke: chord_a }, &ctx)
                .unwrap();
            assert_eq!(a_up.disposition, KeyDisposition::PassThrough);
            assert!(a_up.effect.is_none());

            // Alternating quotes emit “ then ” cleanly.
            let quote = KeyStroke { virtual_key: key_codes::VK_OEM_7, unicode: Some('\''), ..KeyStroke::text('\'') };
            let q1 = session.route_key_event(KeyInputEvent { phase: KeyEventPhase::Down, stroke: quote }, &ctx).unwrap();
            assert_eq!(q1.snapshot.as_ref().and_then(|s| s.committed.as_ref()).map(|c| c.text.as_str()), Some("“"));
            let q2 = session.route_key_event(KeyInputEvent { phase: KeyEventPhase::Down, stroke: quote }, &ctx).unwrap();
            assert_eq!(q2.snapshot.as_ref().and_then(|s| s.committed.as_ref()).map(|c| c.text.as_str()), Some("”"));

            // Navigation dispatches immediately; candidate-requiring Commit computes its
            // candidates inline.
            session.handle(Action::Cancel).unwrap();
            let _ = session.edit(Action::InsertText("nihao".into())).unwrap();
            let right = KeyStroke { virtual_key: key_codes::VK_RIGHT, unicode: None, modifiers: KeyModifiers(0), ..KeyStroke::text('\0') };
            let nav_res = session.route_key_event(
                KeyInputEvent { phase: KeyEventPhase::Down, stroke: right },
                &KeyRoutingContext {
                    input_mode: InputMode::Chinese,
                    viewport: Some(KeyCandidateViewport {
                        generation: session.snapshot().generation,
                        page_start: 0,
                        page_len: 0,
                        selected_index: None,
                    }),
                    ..KeyRoutingContext::default()
                },
            ).unwrap();
            assert_eq!(nav_res.disposition, KeyDisposition::Consume);
            assert_eq!(
                nav_res.effect,
                Some(KeyEffect::Navigate { nav: CandidateNav::Move { delta: 1 } })
            );

            let space = KeyStroke { virtual_key: key_codes::VK_SPACE, unicode: Some(' '), modifiers: KeyModifiers(0), ..KeyStroke::text(' ') };
            session.handle(Action::Cancel).unwrap();
            let _ = session.edit(Action::InsertText("nihao".into())).unwrap();
            let committed = session.route_key_event(
                KeyInputEvent { phase: KeyEventPhase::Down, stroke: space },
                &KeyRoutingContext {
                    input_mode: InputMode::Chinese,
                    ..KeyRoutingContext::default()
                },
            ).unwrap();
            assert_eq!(committed.disposition, KeyDisposition::Consume);
            assert_eq!(
                committed.snapshot.as_ref().and_then(|s| s.committed.as_ref()).map(|c| c.text.as_str()),
                Some("你好")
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
                let dictionary = MemoryDictionary::new([
                    DictionaryEntry::from_syllables("软件", ["ruan", "jian"], 1_000)
                        .with_annotation("内存条"),
                ]);
                let engine = Engine::from_parameters(dictionary, EngineParameters::default())
                    .unwrap()
                    .with_extension_resources(
                        Arc::new(ExtensionResources::builtin()),
                        ExtensionConfig { opencc_profile: profile, ..ExtensionConfig::default() },
                    );
                let mut session = engine.new_session();
                let snapshot = session.handle(Action::InsertText("ruanjian".into())).unwrap();
                let candidate = &snapshot.candidates[0];
                assert_eq!(candidate.text, text, "{profile:?}");
                assert_eq!(candidate.annotation.as_deref(), Some(annotation), "{profile:?}");
                let snapshot = session.handle(Action::Commit).unwrap();
                assert_eq!(snapshot.committed.as_ref().unwrap().text, text, "{profile:?}");
            }
        }

        #[test]
        fn extension_modes_teardown_policy_and_emoji_toggle_work_end_to_end() {
            let sink = Arc::new(RecordingSink::default());
            let enabled_engine = make_engine(Arc::clone(&sink), ExtensionConfig::default());
            let mut session = enabled_engine.new_session();

            // Emoji enabled adds emoji candidate alongside normal word.
            let kaixin = session.handle(Action::InsertText("kaixin".into())).unwrap();
            assert!(kaixin.candidates.iter().any(|c| c.text == "😊"));
            session.handle(Action::Cancel).unwrap();

            // Symbol extension adds symbol candidates (加->+, 阿尔法->α, 欧元->€).
            let jia = session.handle(Action::InsertText("jia".into())).unwrap();
            assert!(jia.candidates.iter().any(|c| c.text == "+"));
            session.handle(Action::Cancel).unwrap();

            let aerfa = session.handle(Action::InsertText("aerfa".into())).unwrap();
            assert!(aerfa.candidates.iter().any(|c| c.text == "α"));
            session.handle(Action::Cancel).unwrap();

            let ouyuan = session.handle(Action::InsertText("ouyuan".into())).unwrap();
            assert!(ouyuan.candidates.iter().any(|c| c.text == "€"));
            session.handle(Action::Cancel).unwrap();

            // Extension mode activates CancelComposition teardown and skips learning on commit.
            let time_res = session.handle(Action::InsertText("uusj".into())).unwrap();
            assert_eq!(session.teardown_policy(), TeardownPolicy::CancelComposition);
            assert!(time_res.candidates.iter().any(|c| c.source == CandidateSource::Generated));
            let commit_time = session.handle(Action::Commit).unwrap();
            assert!(commit_time.committed.is_some());
            assert!(sink.take().is_empty());

            // Emoji disabled hides emoji entries.
            let disabled_engine = make_engine(
                Arc::clone(&sink),
                ExtensionConfig {
                    emoji_enabled: false,
                    symbol_enabled: true,
                    opencc_profile: OpenCcProfile::Unchanged,
                },
            );
            let mut disabled_session = disabled_engine.new_session();
            let plain = disabled_session.handle(Action::InsertText("kaixin".into())).unwrap();
            assert!(!plain.candidates.iter().any(|c| c.text == "😊"));

            // Symbol disabled hides symbol entries.
            let sym_disabled_engine = make_engine(
                sink,
                ExtensionConfig {
                    emoji_enabled: true,
                    symbol_enabled: false,
                    opencc_profile: OpenCcProfile::Unchanged,
                },
            );
            let mut sym_disabled_session = sym_disabled_engine.new_session();
            let plain_jia = sym_disabled_session.handle(Action::InsertText("jia".into())).unwrap();
            assert!(!plain_jia.candidates.iter().any(|c| c.text == "+"));
        }

        #[test]
        fn extension_entry_uu_menu_selects_modes_without_committing_labels() {
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(sink, ExtensionConfig::default());
            let mut session = engine.new_session();

            let menu = session.handle(Action::InsertText("uu".into())).unwrap();
            assert_eq!(menu.preedit, "uu");
            assert_eq!(session.teardown_policy(), TeardownPolicy::CancelComposition);
            assert_eq!(
                menu.candidates
                    .iter()
                    .map(|candidate| candidate.text.as_str())
                    .collect::<Vec<_>>(),
                ["时间", "数字"]
            );
            assert!(menu.candidates.iter().all(|candidate| candidate.id != 0));

            let filtered = session.handle(Action::InsertText("s".into())).unwrap();
            assert_eq!(filtered.preedit, "uus");
            assert_eq!(
                filtered
                    .candidates
                    .iter()
                    .map(|candidate| candidate.text.as_str())
                    .collect::<Vec<_>>(),
                ["时间", "数字"]
            );

            let time_id = filtered.candidates[0].id;
            let entered = session.commit_candidate(time_id).unwrap();
            assert_eq!(entered.preedit, "uusj");
            assert!(entered.committed.is_none());
            assert!(entered.candidates.iter().any(|c| c.text.contains("2026")));

            let partial = session.handle(Action::Backspace).unwrap();
            assert_eq!(partial.preedit, "uus");
            session.handle(Action::Backspace).unwrap();
            let normal = session.handle(Action::Backspace).unwrap();
            assert_eq!(normal.preedit, "u");
            assert_eq!(session.teardown_policy(), TeardownPolicy::CommitPreedit);
        }

        #[test]
        fn extension_entry_lifts_a_mid_buffer_cursor_to_the_selector_boundary() {
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(sink, ExtensionConfig::default());
            let mut session = engine.new_session();

            let first = session.handle(Action::InsertText("u".into())).unwrap();
            assert_eq!(first.preedit, "u");
            session.handle(Action::MoveCursor { delta: -1 }).unwrap();

            let entered = session.handle(Action::InsertText("u".into())).unwrap();
            assert_eq!(entered.preedit, "uu");
            assert_eq!(entered.cursor_utf16, 2);
            assert_eq!(session.teardown_policy(), TeardownPolicy::CancelComposition);

            let removed = session.handle(Action::Backspace).unwrap();
            assert_eq!(removed.preedit, "u");
            assert_eq!(removed.cursor_utf16, 1);
            assert_eq!(session.teardown_policy(), TeardownPolicy::CommitPreedit);
        }

        #[test]
        fn mid_buffer_edits_entering_a_provider_keep_the_query_start_behind_the_caret() {
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(sink, ExtensionConfig::default());
            let mut session = engine.new_session();

            session.handle(Action::InsertText("sj".into())).unwrap();
            let rewound = session.handle(Action::MoveCursor { delta: -2 }).unwrap();
            assert_eq!(rewound.cursor_utf16, 0);

            let entered = session.handle(Action::InsertText("uu".into())).unwrap();
            assert_eq!(entered.preedit, "uusj");
            assert_eq!(entered.cursor_utf16, 4);
            assert_eq!(session.teardown_policy(), TeardownPolicy::CancelComposition);
            assert!(entered
                .candidates
                .iter()
                .any(|candidate| candidate.text.contains("2026")));

            let query = session.handle(Action::InsertText("1".into())).unwrap();
            assert_eq!(query.preedit, "uusj1");
            assert_eq!(query.cursor_utf16, 5);
        }

        #[test]
        fn extension_menu_commit_and_punctuation_do_not_commit_menu_labels() {
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(sink, ExtensionConfig::default());
            let mut session = engine.new_session();

            session.handle(Action::InsertText("uu".into())).unwrap();
            let entered = session.handle(Action::Commit).unwrap();
            assert_eq!(entered.preedit, "uusj");
            assert!(entered.committed.is_none());
            assert!(entered.candidates.iter().any(|c| c.text.contains("2026")));

            session.handle(Action::Cancel).unwrap();
            let menu = session.handle(Action::InsertText("uu".into())).unwrap();
            let num_id = menu
                .candidates
                .iter()
                .find(|candidate| candidate.text == "数字")
                .unwrap()
                .id;
            let with_punctuation = session.commit_candidate_with_suffix(num_id, "，").unwrap();
            assert_eq!(
                with_punctuation.committed.as_ref().map(|commit| commit.text.as_str()),
                Some("，")
            );
            assert!(with_punctuation.preedit.is_empty());
        }

        #[test]
        fn extension_time_alias_rq_matches_sj_candidates() {
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(sink, ExtensionConfig::default());
            let mut session = engine.new_session();

            let sj = session.handle(Action::InsertText("uusj".into())).unwrap();
            let sj_texts: Vec<_> = sj.candidates.iter().map(|c| c.text.clone()).collect();
            session.handle(Action::Cancel).unwrap();
            let rq = session.handle(Action::InsertText("uurq".into())).unwrap();
            let rq_texts: Vec<_> = rq.candidates.iter().map(|c| c.text.clone()).collect();
            assert_eq!(sj_texts, rq_texts);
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

            // OpenCC projects "汉语" -> "漢語", but gram context keeps canonical Simplified text.
            session.handle(Action::InsertText("hanyu".into())).unwrap();
            let s2t_id = session
                .snapshot()
                .candidates
                .iter()
                .find(|c| c.text == "漢語")
                .unwrap()
                .id;
            session.commit_candidate(s2t_id).unwrap();
            assert_eq!(session.gram_context(), "汉语");

            // Subsequent dictionary commits append and keep the trailing 5 characters.
            session.handle(Action::InsertText("kaixin".into())).unwrap();
            let kaixin_id = session
                .snapshot()
                .candidates
                .iter()
                .find(|c| c.text == "開心")
                .unwrap()
                .id;
            session.commit_candidate(kaixin_id).unwrap();
            assert_eq!(session.gram_context(), "汉语开心");

            // Action::Cancel preserves committed context; pure modifier PassThrough preserves it.
            session.handle(Action::InsertText("ni".into())).unwrap();
            session.handle(Action::Cancel).unwrap();
            assert_eq!(session.gram_context(), "汉语开心");

            let routing_ctx = KeyRoutingContext {
                input_mode: InputMode::Chinese,
                ..KeyRoutingContext::default()
            };
            let shift_down = KeyInputEvent {
                phase: KeyEventPhase::Down,
                stroke: KeyStroke {
                    virtual_key: key_codes::VK_SHIFT,
                    modifiers: KeyModifiers(KeyModifiers::SHIFT),
                    ..KeyStroke::default()
                },
            };
            let shift_res = session.route_key_event(shift_down, &routing_ctx).unwrap();
            assert_eq!(shift_res.disposition, KeyDisposition::PassThrough);
            assert_eq!(session.gram_context(), "汉语开心");

            let backspace_up = KeyInputEvent {
                phase: KeyEventPhase::Up,
                stroke: KeyStroke {
                    virtual_key: key_codes::VK_BACK,
                    ..KeyStroke::default()
                },
            };
            let _ = session.route_key_event(backspace_up, &routing_ctx).unwrap();
            assert_eq!(session.gram_context(), "汉语开心");

            // Non-modifier editing PassThrough (e.g. Backspace when idle) clears context.
            let backspace_down = KeyInputEvent {
                phase: KeyEventPhase::Down,
                stroke: KeyStroke {
                    virtual_key: key_codes::VK_BACK,
                    ..KeyStroke::default()
                },
            };
            let back_res = session.route_key_event(backspace_down, &routing_ctx).unwrap();
            assert_eq!(back_res.disposition, KeyDisposition::PassThrough);
            assert_eq!(session.gram_context(), "");

            // Punctuation commit (LiteralText) and punctuation suffix clear context.
            session.handle(Action::InsertText("nihao".into())).unwrap();
            session.handle(Action::Commit).unwrap();
            assert_eq!(session.gram_context(), "你好");
            session.handle(Action::CommitText("，".into())).unwrap();
            assert_eq!(session.gram_context(), "");

            session.handle(Action::InsertText("nihao".into())).unwrap();
            let nihao_id = session
                .snapshot()
                .candidates
                .iter()
                .find(|c| c.text == "你好")
                .unwrap()
                .id;
            session
                .commit_candidate_with_suffix(nihao_id, "。")
                .unwrap();
            assert_eq!(session.gram_context(), "");

            // Generated candidates (e.g. emoji) and Action::Reset clear context.
            session.handle(Action::InsertText("nihao".into())).unwrap();
            session.handle(Action::Commit).unwrap();
            assert_eq!(session.gram_context(), "你好");
            session.handle(Action::InsertText("kaixin".into())).unwrap();
            let emoji_id = session
                .snapshot()
                .candidates
                .iter()
                .find(|c| c.source == CandidateSource::Generated)
                .unwrap()
                .id;
            session.commit_candidate(emoji_id).unwrap();
            assert_eq!(session.gram_context(), "");

            session.handle(Action::InsertText("nihao".into())).unwrap();
            session.handle(Action::Commit).unwrap();
            assert_eq!(session.gram_context(), "你好");
            session.handle(Action::Reset).unwrap();
            assert_eq!(session.gram_context(), "");

            // External left_context injection replaces gram_context using the same break & length rules.
            session.set_left_context(LeftContext::Provided("今天天气真好啊，我们去")).unwrap();
            assert_eq!(session.gram_context(), "我们去");
            session.set_left_context(LeftContext::Provided("一二三四五六七")).unwrap();
            assert_eq!(session.gram_context(), "三四五六七");
            session.set_left_context(LeftContext::Provided("")).unwrap();
            assert_eq!(session.gram_context(), "");

            // Default parameters enable Octagram context; an explicit opt-out stops propagation.
            let mut disabled_params = EngineParameters::default();
            assert!(disabled_params.octagram.context_enabled);
            disabled_params.octagram.context_enabled = false;
            let disabled_engine = Engine::from_parameters(
                MemoryDictionary::new([DictionaryEntry::from_syllables("你好", ["ni", "hao"], 1_000)]),
                disabled_params,
            )
            .unwrap();
            let mut disabled_session = disabled_engine.new_session();
            disabled_session.handle(Action::InsertText("nihao".into())).unwrap();
            disabled_session.handle(Action::Commit).unwrap();
            assert_eq!(disabled_session.gram_context(), "");
        }

        #[test]
        fn host_context_is_model_only_and_expires_after_each_composition() {
            let sink = Arc::new(RecordingSink::default());
            let engine =
                make_engine_with_parameters(Arc::clone(&sink), ExtensionConfig::default(), EngineParameters::default());
            let mut session = engine.new_session();
            session.last_committed_learning_word = Some("汉语".into());
            session.set_left_context(LeftContext::Host("上一句。前台")).unwrap();

            let query_input = session.candidate_input("hanyu".into(), &[]);
            assert!(matches!(query_input.reranker_context, yivacy_lm::TextScoringContext::Host(_)));
            assert_eq!(query_input.reranker_context.as_deref().text(), "前台");
            assert_eq!(query_input.user_context_word.as_deref(), Some("汉语"));
            assert_eq!(session.gram_context(), "前台");
            session.handle(Action::InsertText("hanyu".into())).unwrap();
            session.handle(Action::Cancel).unwrap();
            assert_eq!(session.reranker_context(&[]), "");
            assert_eq!(session.gram_context(), "");

            session.set_left_context(LeftContext::Host("前台")).unwrap();
            session.handle(Action::InsertText("hanyu".into())).unwrap();
            session.handle(Action::Commit).unwrap();
            let events = sink.take();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].previous_word.as_deref(), Some("汉语"));
            assert_eq!(session.reranker_context(&[]), "");
            assert_eq!(session.gram_context(), "");
            assert!(session.host_context_authoritative);
            assert!(matches!(session.candidate_input("nihao".into(), &[]).reranker_context, yivacy_lm::TextScoringContext::Session(_)));

            session.set_left_context(LeftContext::Host("前台")).unwrap();
            session.set_left_context(LeftContext::Host("")).unwrap();
            assert_eq!(session.reranker_context(&[]), "");

            session.set_left_context(LeftContext::Provided("汉语")).unwrap();
            assert!(!session.host_context_authoritative);
            assert!(matches!(session.candidate_input("nihao".into(), &[]).reranker_context, yivacy_lm::TextScoringContext::Session(_)));
            assert_eq!(session.reranker_context(&[]), "汉语");
            assert!(session.last_committed_learning_word.is_none());
        }

        #[test]
        fn reranker_context_tracks_commits_and_clears_on_breaks_reset_and_fallback() {
            let sink = Arc::new(RecordingSink::default());
            let engine =
                make_engine_with_parameters(Arc::clone(&sink), ExtensionConfig::default(), EngineParameters::default());
            let mut session = engine.new_session();

            session.handle(Action::InsertText("hanyu".into())).unwrap();
            session.handle(Action::Commit).unwrap();
            assert_eq!(session.committed_reranker_context, "汉语");

            session.handle(Action::InsertText("nihao".into())).unwrap();
            session.handle(Action::Commit).unwrap();
            assert_eq!(session.committed_reranker_context, "汉语你好");
            assert_eq!(session.reranker_context(&[]), "汉语你好");
            // The conditioned context never exceeds its documented window.
            for _ in 0..12 {
                session.handle(Action::InsertText("nihao".into())).unwrap();
                session.handle(Action::Commit).unwrap();
            }
            assert_eq!(
                session.reranker_context(&[]).chars().count(),
                yivacy_lm::RERANKER_CONTEXT_CHARS
            );
            session.handle(Action::Reset).unwrap();
            // Octagram context stays off; the reranker context is independent of it.
            assert_eq!(session.gram_context(), "");

            // A strong sentence terminator drops everything committed before it.
            session.handle(Action::InsertText("hanyu".into())).unwrap();
            let id = session.snapshot().candidates[0].id;
            session.commit_candidate_with_suffix(id, "。").unwrap();
            assert_eq!(session.committed_reranker_context, "");

            // In-sentence punctuation keeps the clause context.
            session.handle(Action::InsertText("hanyu".into())).unwrap();
            let id = session.snapshot().candidates[0].id;
            session.commit_candidate_with_suffix(id, "，").unwrap();
            assert_eq!(session.committed_reranker_context, "汉语，");

            // A pass-through editing key while idle (e.g. Backspace) clears context.
            let routing_ctx = KeyRoutingContext {
                input_mode: InputMode::Chinese,
                ..KeyRoutingContext::default()
            };
            let back_res = session
                .route_key_event(
                    KeyInputEvent {
                        phase: KeyEventPhase::Down,
                        stroke: KeyStroke {
                            virtual_key: key_codes::VK_BACK,
                            ..KeyStroke::default()
                        },
                    },
                    &routing_ctx,
                )
                .unwrap();
            assert_eq!(back_res.disposition, KeyDisposition::PassThrough);
            assert_eq!(session.committed_reranker_context, "");

            // Literal commits are fallback-sourced and clear the context.
            session.handle(Action::InsertText("hanyu".into())).unwrap();
            session.handle(Action::Commit).unwrap();
            assert_eq!(session.committed_reranker_context, "汉语");
            session.handle(Action::CommitText("abc".into())).unwrap();
            assert_eq!(session.committed_reranker_context, "");

            // With the switch off nothing is recorded at all.
            let mut disabled = EngineParameters::default();
            disabled.reranker.context_enabled = false;
            let mut disabled_session = make_engine_with_parameters(
                Arc::new(RecordingSink::default()),
                ExtensionConfig::default(),
                disabled,
            )
            .new_session();
            disabled_session
                .handle(Action::InsertText("hanyu".into()))
                .unwrap();
            disabled_session.handle(Action::Commit).unwrap();
            assert_eq!(disabled_session.committed_reranker_context, "");

            let mut long = "一二三四五六七八九十".repeat(3);
            truncate_trailing_chars(&mut long, yivacy_lm::RERANKER_CONTEXT_CHARS);
            assert_eq!(long.chars().count(), yivacy_lm::RERANKER_CONTEXT_CHARS);
            assert!(!is_reranker_context_break('，'));
            assert!(is_reranker_context_break('！'));
        }

        #[cfg(feature = "neural-reranker")]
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
                    ["zhe", "fen", "xin", "fang", "an", "xia", "yue", "zheng", "shi"],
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
                plain.handle(Action::InsertText(code.into())).unwrap();
                let before = &plain.snapshot().candidates[0];
                assert_eq!(before.text, default);
                assert!(!before.has_attribute(CandidateAttribute::Onnx));

                let mut session = engine.new_session();
                session.handle(Action::InsertText(prior_code.into())).unwrap();
                let commit = session.handle(Action::Commit).unwrap();
                let left = &commit.committed.as_ref().unwrap().text;
                session.handle(Action::InsertText(code.into())).unwrap();
                let after = &session.snapshot().candidates[0];
                assert_eq!(after.text, contextual);
                assert!(after.has_attribute(CandidateAttribute::Onnx));

                let mut host = engine.new_session();
                host.set_left_context(LeftContext::Host(left)).unwrap();
                let host_snapshot = host.handle(Action::InsertText(code.into())).unwrap();
                let mut portable = engine.new_session();
                portable.set_left_context(LeftContext::Provided(left)).unwrap();
                let portable_snapshot = portable.handle(Action::InsertText(code.into())).unwrap();
                assert_eq!(host_snapshot.candidates, portable_snapshot.candidates);
                assert_eq!(host_snapshot.candidates[0].text, contextual);
                assert!(host_snapshot.candidates[0].has_attribute(CandidateAttribute::Onnx));
            }
        }

        #[test]
        fn mixed_input_session_supports_case_insensitive_typing_idle_shift_passthrough_and_learning() {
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

            // Idle Shift+A still passes through untouched.
            let ctx = KeyRoutingContext {
                input_mode: InputMode::Chinese,
                ..KeyRoutingContext::default()
            };
            let shift_a = KeyStroke {
                virtual_key: key_codes::VK_A,
                unicode: Some('A'),
                modifiers: KeyModifiers(KeyModifiers::SHIFT),
                ..KeyStroke::text('A')
            };
            let idle_route = session
                .route_key_event(KeyInputEvent { phase: KeyEventPhase::Down, stroke: shift_a }, &ctx)
                .unwrap();
            assert_eq!(idle_route.disposition, KeyDisposition::PassThrough);

            // Case-insensitive composition recalls mixed word cleanly.
            let ad = session.handle(Action::InsertText("ADGaiNai".into())).unwrap();
            assert_eq!(ad.candidates[0].text, "AD钙奶");
            session.handle(Action::Cancel).unwrap();

            // Chinese stays #1 while exact zero-weight mixed/English words land on page 1.
            let agu = session.handle(Action::InsertText("agu".into())).unwrap();
            assert_eq!(agu.candidates[0].text, "啊鼓");
            assert!(agu
                .candidates
                .iter()
                .take(5)
                .any(|c| c.text == "A股"));
            session.handle(Action::Cancel).unwrap();

            let make_res = session.handle(Action::InsertText("make".into())).unwrap();
            assert_eq!(make_res.candidates[0].text, "麻科");
            let make_id = make_res
                .candidates
                .iter()
                .take(5)
                .find(|c| c.text == "make")
                .expect("exact English candidate `make` reserved on page 1")
                .id;
            session.commit_candidate(make_id).unwrap();
            store.flush().unwrap();

            // Repeated preference promotion can elevate learned literal English word.
            for _ in 0..3 {
                let res = session.handle(Action::InsertText("make".into())).unwrap();
                let id = res
                    .candidates
                    .iter()
                    .find(|c| c.text == "make")
                    .unwrap()
                    .id;
                session.commit_candidate(id).unwrap();
            }
            store.flush().unwrap();
            let learned_make = session.handle(Action::InsertText("make".into())).unwrap();
            assert_eq!(learned_make.candidates[0].text, "make");
            session.handle(Action::Cancel).unwrap();

            // Mixed sentence composition with Chinese words + mixed dictionary word.
            let sentence = session.handle(Action::InsertText("woyaoheadgainai".into())).unwrap();
            assert!(sentence.candidates.iter().any(|c| c.text == "我要喝AD钙奶"));
        }

        fn numbered_mapping(virtual_key: u16, ordinal: u8) -> KeyMapping {
            KeyMapping {
                key: KeyPattern {
                    virtual_key,
                    scan_code: None,
                    extended: None,
                    unicode: None,
                    modifiers: KeyModifiers(0),
                    input_mode: Some(InputMode::Chinese),
                    when_composing: Some(true),
                },
                trigger: KeyMappingTrigger::Down,
                output: KeyOutput::SelectCandidateAt { ordinal },
            }
        }

        fn route_numbered(
            session: &mut Session,
            ordinal: u8,
            viewport: Option<KeyCandidateViewport>,
        ) -> KeyRoutingDecision {
            session
                .route_key_event(
                    KeyInputEvent {
                        phase: KeyEventPhase::Down,
                        stroke: KeyStroke {
                            virtual_key: key_codes::VK_1 + u16::from(ordinal) - 1,
                            unicode: Some(char::from(b'0' + ordinal)),
                            ..KeyStroke::text('1')
                        },
                    },
                    &KeyRoutingContext {
                        input_mode: InputMode::Chinese,
                        viewport,
                        ..KeyRoutingContext::default()
                    },
                )
                .unwrap()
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
        fn numbered_keys_resolve_through_the_current_page_seats() {
            let engine = make_engine(Arc::new(RecordingSink::default()), ExtensionConfig::default());
            let mut session = engine.new_session_with_key_mappings(vec![
                numbered_mapping(key_codes::VK_1, 1),
                numbered_mapping(key_codes::VK_2, 2),
            ]);
            session.handle(Action::InsertText("nihao".into())).unwrap();
            let candidates = test_candidates(&session);
            assert!(candidates.len() >= 2, "fixture needs at least two candidates");
            let generation = session.snapshot().generation;

            let decision = route_numbered(
                &mut session,
                1,
                Some(KeyCandidateViewport {
                    generation,
                    page_start: 1,
                    page_len: 2,
                    selected_index: None,
                }),
            );
            assert_eq!(decision.disposition, KeyDisposition::Consume);
            assert_eq!(
                decision
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.committed.as_ref())
                    .map(|commit| commit.text.as_str()),
                Some(candidates[1].as_str())
            );
        }

        #[test]
        fn stale_generation_resolves_the_same_ordinal_in_the_fresh_table() {
            let engine = make_engine(Arc::new(RecordingSink::default()), ExtensionConfig::default());
            let mut session = engine.new_session_with_key_mappings(vec![
                numbered_mapping(key_codes::VK_1, 1),
                numbered_mapping(key_codes::VK_2, 2),
            ]);
            session.handle(Action::InsertText("ni".into())).unwrap();
            let stale_generation = session.snapshot().generation;
            session.handle(Action::InsertText("hao".into())).unwrap();
            let candidates = test_candidates(&session);
            assert!(candidates.len() >= 2, "fresh table needs two candidates");

            let decision = route_numbered(
                &mut session,
                2,
                Some(KeyCandidateViewport {
                    generation: stale_generation,
                    page_start: 5,
                    page_len: 2,
                    selected_index: None,
                }),
            );
            assert_eq!(decision.disposition, KeyDisposition::Consume);
            assert_eq!(
                decision
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.committed.as_ref())
                    .map(|commit| commit.text.as_str()),
                Some(candidates[1].as_str())
            );
        }

        #[test]
        fn ordinal_beyond_the_page_cancels_and_releases_the_digit() {
            let engine = make_engine(Arc::new(RecordingSink::default()), ExtensionConfig::default());
            let mut session = engine.new_session_with_key_mappings(vec![numbered_mapping(key_codes::VK_3, 3)]);
            session.handle(Action::InsertText("ni".into())).unwrap();
            let generation = session.snapshot().generation;

            let decision = route_numbered(
                &mut session,
                3,
                Some(KeyCandidateViewport {
                    generation,
                    page_start: 0,
                    page_len: 2,
                    selected_index: None,
                }),
            );
            assert_eq!(decision.disposition, KeyDisposition::PassThrough);
            let snapshot = decision.snapshot.expect("cancel publishes a snapshot");
            assert!(snapshot.committed.is_none());
            assert!(snapshot.preedit.is_empty());
            assert!(session.snapshot().preedit.is_empty());
        }

        #[test]
        fn stale_generation_out_of_range_releases_the_digit_without_committing_pinyin() {
            let engine = make_engine(Arc::new(RecordingSink::default()), ExtensionConfig::default());
            let mut session = engine.new_session_with_key_mappings(vec![numbered_mapping(key_codes::VK_9, 9)]);
            session.handle(Action::InsertText("ni".into())).unwrap();
            let stale_generation = session.snapshot().generation;
            session.handle(Action::InsertText("hao".into())).unwrap();
            assert!(session.snapshot().candidates.len() < 9);

            let decision = route_numbered(
                &mut session,
                9,
                Some(KeyCandidateViewport {
                    generation: stale_generation,
                    page_start: 0,
                    page_len: 8,
                    selected_index: None,
                }),
            );
            assert_eq!(decision.disposition, KeyDisposition::PassThrough);
            let snapshot = decision.snapshot.expect("cancel publishes a snapshot");
            assert!(snapshot.committed.is_none());
            assert!(snapshot.preedit.is_empty());
        }

        #[test]
        fn space_commits_the_highlighted_page_relative_candidate() {
            let engine = make_engine(Arc::new(RecordingSink::default()), ExtensionConfig::default());
            let mut session = engine.new_session_with_key_mappings(vec![KeyMapping {
                key: KeyPattern {
                    virtual_key: key_codes::VK_SPACE,
                    scan_code: None,
                    extended: None,
                    unicode: Some(' '),
                    modifiers: KeyModifiers(0),
                    input_mode: Some(InputMode::Chinese),
                    when_composing: Some(true),
                },
                trigger: KeyMappingTrigger::Down,
                output: KeyOutput::Commit,
            }]);
            session.handle(Action::InsertText("nihao".into())).unwrap();
            let candidates = test_candidates(&session);
            assert!(candidates.len() >= 2, "fixture needs at least two candidates");
            let generation = session.snapshot().generation;

            let decision = session
                .route_key_event(
                    KeyInputEvent {
                        phase: KeyEventPhase::Down,
                        stroke: KeyStroke {
                            virtual_key: key_codes::VK_SPACE,
                            unicode: Some(' '),
                            ..KeyStroke::text(' ')
                        },
                    },
                    &KeyRoutingContext {
                        input_mode: InputMode::Chinese,
                        viewport: Some(KeyCandidateViewport {
                            generation,
                            page_start: 0,
                            page_len: 2,
                            selected_index: Some(1),
                        }),
                        ..KeyRoutingContext::default()
                    },
                )
                .unwrap();
            assert_eq!(decision.disposition, KeyDisposition::Consume);
            assert_eq!(
                decision
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.committed.as_ref())
                    .map(|commit| commit.text.as_str()),
                Some(candidates[1].as_str())
            );
        }

        #[test]
        fn space_ignores_stale_generation_viewport_selection() {
            let engine = make_engine(Arc::new(RecordingSink::default()), ExtensionConfig::default());
            let mut session = engine.new_session_with_key_mappings(vec![KeyMapping {
                key: KeyPattern {
                    virtual_key: key_codes::VK_SPACE,
                    scan_code: None,
                    extended: None,
                    unicode: Some(' '),
                    modifiers: KeyModifiers(0),
                    input_mode: Some(InputMode::Chinese),
                    when_composing: Some(true),
                },
                trigger: KeyMappingTrigger::Down,
                output: KeyOutput::Commit,
            }]);
            session.handle(Action::InsertText("ni".into())).unwrap();
            let stale_generation = session.snapshot().generation;
            session.handle(Action::InsertText("hao".into())).unwrap();
            let candidates = test_candidates(&session);
            assert!(candidates.len() >= 2, "fixture needs at least two candidates");

            let space_event = KeyInputEvent {
                phase: KeyEventPhase::Down,
                stroke: KeyStroke {
                    virtual_key: key_codes::VK_SPACE,
                    unicode: Some(' '),
                    ..KeyStroke::text(' ')
                },
            };
            let decision = session
                .route_key_event(
                    space_event,
                    &KeyRoutingContext {
                        input_mode: InputMode::Chinese,
                        viewport: Some(KeyCandidateViewport {
                            generation: stale_generation,
                            page_start: 0,
                            page_len: 2,
                            selected_index: Some(1),
                        }),
                        ..KeyRoutingContext::default()
                    },
                )
                .unwrap();
            assert_eq!(decision.disposition, KeyDisposition::Consume);
            assert_eq!(
                decision
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.committed.as_ref())
                    .map(|commit| commit.text.as_str()),
                Some(candidates[0].as_str())
            );

            // Stale `selected_index` pointing at a Generated candidate must be ignored.
            session.handle(Action::InsertText("jia".into())).unwrap();
            let gen_index = session
                .snapshot()
                .candidates
                .iter()
                .position(|c| c.source == CandidateSource::Generated)
                .expect("jia should include a generated symbol candidate");
            let generated_decision = session
                .route_key_event(
                    KeyInputEvent {
                        phase: KeyEventPhase::Down,
                        stroke: KeyStroke {
                            virtual_key: key_codes::VK_SPACE,
                            unicode: Some(' '),
                            ..KeyStroke::text(' ')
                        },
                    },
                    &KeyRoutingContext {
                        input_mode: InputMode::Chinese,
                        viewport: Some(KeyCandidateViewport {
                            generation: stale_generation,
                            page_start: 0,
                            page_len: gen_index as u16 + 1,
                            selected_index: Some(gen_index as u32),
                        }),
                        ..KeyRoutingContext::default()
                    },
                )
                .unwrap();
            assert_eq!(
                generated_decision
                    .snapshot
                    .as_ref()
                    .and_then(|snapshot| snapshot.committed.as_ref())
                    .map(|commit| (commit.text.as_str(), commit.source)),
                Some(("jia", CandidateSource::Fallback))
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
            let resources = Arc::new(ExtensionResources::builtin());
            let engine = Engine::with_dictionary(dict)
                .with_extension_resources(
                    Arc::clone(&resources),
                    ExtensionConfig {
                        emoji_enabled: true,
                        symbol_enabled: true,
                        opencc_profile: OpenCcProfile::S2t,
                    },
                )
                .with_learning_sink(Arc::clone(&store));
            let mut session = engine.new_session();

            // Single-syllable query puts presentation candidates after regular candidates.
            let jia = session.handle(Action::InsertText("jia".into())).unwrap();
            let first_generated_pos = jia
                .candidates
                .iter()
                .position(|c| c.source == CandidateSource::Generated)
                .expect("jia has generated symbol");
            let last_regular_pos = jia
                .candidates
                .iter()
                .rposition(|c| c.source == CandidateSource::Dictionary)
                .expect("jia has dictionary candidates");
            assert!(first_generated_pos > last_regular_pos);
            session.handle(Action::Cancel).unwrap();

            // Multi-syllable abbreviation `kx` links top reading `kaixin` -> emojis,
            // projects annotations with OpenCC (开心 -> 開心), and keeps <=2 ahead of tail.
            let kx = session.handle(Action::InsertText("kx".into())).unwrap();
            let kx_gen_count = kx
                .candidates
                .iter()
                .filter(|c| c.source == CandidateSource::Generated)
                .count();
            assert!(kx_gen_count >= 2);
            let happy_emoji = kx
                .candidates
                .iter()
                .find(|c| c.text == "😊")
                .expect("kx links to kaixin emoji 😊");
            assert_eq!(happy_emoji.annotation.as_deref(), Some("開心"));

            // Committing a presentation candidate outside extension mode never records user learning.
            let second_emoji_id = kx
                .candidates
                .iter()
                .filter(|c| c.source == CandidateSource::Generated)
                .nth(1)
                .expect("kx has at least two emojis")
                .text
                .clone();
            let second_id = kx
                .candidates
                .iter()
                .find(|c| c.text == second_emoji_id)
                .unwrap()
                .id;
            session.commit_candidate(second_id).unwrap();
            assert_eq!(session.gram_context(), "");
            store.flush().unwrap();
            assert_eq!(
                store
                    .dictionary_page(yivacy_user::UserDictionaryLayer::Frequency, 0, 8, yivacy_user::UserDictionarySort::Alphabetical, String::new())
                    .unwrap()
                    .total_count,
                0
            );
            assert_eq!(
                store
                    .dictionary_page(yivacy_user::UserDictionaryLayer::Permanent, 0, 8, yivacy_user::UserDictionarySort::Alphabetical, String::new())
                    .unwrap()
                    .total_count,
                0
            );

            // `uusz` mode accepts numpad digits, decimal, and minus, while main-row `1` selects candidate #1.
            let num_mappings = vec![numbered_mapping(key_codes::VK_1, 1)];
            let mut num_session = engine.new_session_with_key_mappings(num_mappings);
            let ctx = KeyRoutingContext {
                input_mode: InputMode::Chinese,
                ..KeyRoutingContext::default()
            };
            num_session
                .handle(Action::InsertText("uusz".into()))
                .unwrap();

            for vk in [
                key_codes::VK_SUBTRACT,
                key_codes::VK_NUMPAD1,
                key_codes::VK_NUMPAD0,
                key_codes::VK_NUMPAD0,
                key_codes::VK_DECIMAL,
                key_codes::VK_NUMPAD5,
            ] {
                let res = num_session
                    .route_key_event(
                        KeyInputEvent {
                            phase: KeyEventPhase::Down,
                            stroke: KeyStroke {
                                virtual_key: vk,
                                scan_code: 0,
                                extended: false,
                                repeat: false,
                                caps_lock: false,
                                unicode: None,
                                modifiers: KeyModifiers(0),
                            },
                        },
                        &ctx,
                    )
                    .unwrap();
                assert_eq!(res.disposition, KeyDisposition::Consume);
            }
            let query = num_session
                .prepare_candidate_query(Arc::new(std::sync::atomic::AtomicBool::new(false)))
                .unwrap();
            let query_result = query.run().unwrap().unwrap();
            num_session.apply_candidate_query(query_result).unwrap().unwrap();
            let num_snap = num_session.snapshot();
            assert_eq!(num_snap.preedit, "uusz-100.5");
            assert_eq!(num_snap.candidates[0].text, "負壹佰點伍");

            let select_one = num_session
                .route_key_event(
                    KeyInputEvent {
                        phase: KeyEventPhase::Down,
                        stroke: KeyStroke {
                            virtual_key: key_codes::VK_1,
                            unicode: Some('1'),
                            ..KeyStroke::text('1')
                        },
                    },
                    &ctx,
                )
                .unwrap();
            assert_eq!(
                select_one
                    .snapshot
                    .as_ref()
                    .and_then(|s| s.committed.as_ref())
                    .map(|c| c.text.as_str()),
                Some("負壹佰點伍")
            );

            // Smart halfwidth punctuation after a preceding digit when idle, vs fullwidth when not.
            let punct_mappings = vec![
                KeyMapping {
                    key: KeyPattern {
                        virtual_key: key_codes::VK_OEM_PERIOD,
                        scan_code: None,
                        extended: None,
                        unicode: None,
                        modifiers: KeyModifiers(0),
                        input_mode: Some(InputMode::Chinese),
                        when_composing: None,
                    },
                    trigger: KeyMappingTrigger::Down,
                    output: KeyOutput::CommitTextAfterComposition {
                        text: "。".to_owned(),
                    },
                },
                KeyMapping {
                    key: KeyPattern {
                        virtual_key: key_codes::VK_OEM_1,
                        scan_code: None,
                        extended: None,
                        unicode: None,
                        modifiers: KeyModifiers(KeyModifiers::SHIFT),
                        input_mode: Some(InputMode::Chinese),
                        when_composing: None,
                    },
                    trigger: KeyMappingTrigger::Down,
                    output: KeyOutput::CommitTextAfterComposition {
                        text: "：".to_owned(),
                    },
                },
                KeyMapping {
                    key: KeyPattern {
                        virtual_key: key_codes::VK_OEM_COMMA,
                        scan_code: None,
                        extended: None,
                        unicode: None,
                        modifiers: KeyModifiers(0),
                        input_mode: Some(InputMode::Chinese),
                        when_composing: None,
                    },
                    trigger: KeyMappingTrigger::Down,
                    output: KeyOutput::CommitTextAfterComposition {
                        text: "，".to_owned(),
                    },
                },
            ];
            let mut punct_session = engine.new_session_with_key_mappings(punct_mappings);
            let digit_ctx = KeyRoutingContext {
                input_mode: InputMode::Chinese,
                preceded_by_digit: true,
                ..KeyRoutingContext::default()
            };
            for (vk, modifiers, expected_half, expected_full) in [
                (key_codes::VK_OEM_PERIOD, 0u16, ".", "。"),
                (key_codes::VK_OEM_1, KeyModifiers::SHIFT, ":", "："),
                (key_codes::VK_OEM_COMMA, 0u16, ",", "，"),
            ] {
                let half = punct_session
                    .route_key_event(
                        KeyInputEvent {
                            phase: KeyEventPhase::Down,
                            stroke: KeyStroke {
                                virtual_key: vk,
                                scan_code: 0,
                                extended: false,
                                repeat: false,
                                caps_lock: false,
                                unicode: None,
                                modifiers: KeyModifiers(modifiers),
                            },
                        },
                        &digit_ctx,
                    )
                    .unwrap();
                assert_eq!(
                    half.snapshot
                        .as_ref()
                        .and_then(|s| s.committed.as_ref())
                        .map(|c| c.text.as_str()),
                    Some(expected_half)
                );
                let full = punct_session
                    .route_key_event(
                        KeyInputEvent {
                            phase: KeyEventPhase::Down,
                            stroke: KeyStroke {
                                virtual_key: vk,
                                scan_code: 0,
                                extended: false,
                                repeat: false,
                                caps_lock: false,
                                unicode: None,
                                modifiers: KeyModifiers(modifiers),
                            },
                        },
                        &ctx,
                    )
                    .unwrap();
                assert_eq!(
                    full.snapshot
                        .as_ref()
                        .and_then(|s| s.committed.as_ref())
                        .map(|c| c.text.as_str()),
                    Some(expected_full)
                );
            }
            // While composing, `.` after Chinese keeps fullwidth `。` even if `preceded_by_digit` were set.
            punct_session.handle(Action::InsertText("jia".into())).unwrap();
            let composing_period = punct_session
                .route_key_event(
                    KeyInputEvent {
                        phase: KeyEventPhase::Down,
                        stroke: KeyStroke {
                            virtual_key: key_codes::VK_OEM_PERIOD,
                            ..KeyStroke::text('.')
                        },
                    },
                    &digit_ctx,
                )
                .unwrap();
            assert_eq!(
                composing_period
                    .snapshot
                    .as_ref()
                    .and_then(|s| s.committed.as_ref())
                    .map(|c| c.text.as_str()),
                Some("家。")
            );

            // Mixed-case composition preserves casing in `preedit` and fallback commit
            // while lowercasing dictionary lookup (`KaiXin` -> `开心`).
            let mixed_lookup = session.handle(Action::InsertText("KaiXin".into())).unwrap();
            assert_eq!(mixed_lookup.preedit, "KaiXin");
            assert_eq!(mixed_lookup.candidates[0].text, "開心");
            session.handle(Action::Cancel).unwrap();

            let iphone = session.handle(Action::InsertText("iPhone".into())).unwrap();
            assert_eq!(iphone.preedit, "iPhone");
            let iphone_commit = session.handle(Action::Commit).unwrap();
            assert_eq!(
                iphone_commit.committed.as_ref().map(|c| c.text.as_str()),
                Some("iPhone")
            );
        }

        #[test]
        fn preflight_rules_match_engine_key_down_consumption() {
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(sink, ExtensionConfig::default());
            let outputs = [
                KeyOutput::InsertCode { text: "n".into() },
                KeyOutput::CommitText { text: "甲".into() },
                KeyOutput::CommitTextAfterComposition { text: "，".into() },
                KeyOutput::AlternateTextAfterComposition {
                    first: "“".into(),
                    second: "”".into(),
                },
                KeyOutput::MoveCursor { delta: -1 },
                KeyOutput::Backspace,
                KeyOutput::Delete,
                KeyOutput::Cancel,
                KeyOutput::Commit,
                KeyOutput::SelectCandidate,
                KeyOutput::SelectCandidateAt { ordinal: 1 },
                KeyOutput::Navigate {
                    nav: CandidateNav::Move { delta: 1 },
                },
                KeyOutput::ToggleInputMode,
                KeyOutput::Consume,
                KeyOutput::PassThrough,
            ];
            let pattern = KeyPattern {
                virtual_key: key_codes::VK_A,
                scan_code: None,
                extended: None,
                unicode: Some('a'),
                modifiers: KeyModifiers(0),
                input_mode: Some(InputMode::Chinese),
                when_composing: None,
            };
            let stroke = KeyStroke {
                virtual_key: key_codes::VK_A,
                unicode: Some('a'),
                ..KeyStroke::text('a')
            };

            for output in outputs {
                let down_mapping = KeyMapping {
                    key: pattern,
                    trigger: KeyMappingTrigger::Down,
                    output: output.clone(),
                };
                let rule = down_mapping.preflight_rule();
                for composing in [false, true] {
                    let mut session = engine.new_session_with_key_mappings(vec![down_mapping.clone()]);
                    let mut ctx = KeyRoutingContext {
                        input_mode: InputMode::Chinese,
                        ..KeyRoutingContext::default()
                    };
                    if composing {
                        let res = session.handle(Action::InsertText("ni".into())).unwrap();
                        ctx.viewport = Some(KeyCandidateViewport {
                            generation: res.generation,
                            page_start: 0,
                            page_len: res.candidates.len() as u16,
                            selected_index: Some(0),
                        });
                    }
                    let decision = session
                        .route_key_event(
                            KeyInputEvent {
                                phase: KeyEventPhase::Down,
                                stroke,
                            },
                            &ctx,
                        )
                        .unwrap();
                    let engine_claims_key_down = decision.disposition == KeyDisposition::Consume
                        || (composing && matches!(output, KeyOutput::PassThrough));
                    assert_eq!(
                        rule.consumes(composing),
                        engine_claims_key_down,
                        "mismatch for {output:?} composing={composing}"
                    );
                }

                let tap_mapping = KeyMapping {
                    key: pattern,
                    trigger: KeyMappingTrigger::Tap,
                    output,
                };
                if matches!(tap_mapping.output, KeyOutput::ToggleInputMode) {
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
        fn candidate_actions_store_overrides_under_the_recomputed_reading() {
            let db = TempDb::new("candidate-action-override");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let engine = make_engine(Arc::clone(&store), ExtensionConfig::default());
            let mut session = engine.new_session();

            let typed = session.handle(Action::InsertText("nihao".into())).unwrap();
            let nihao_id = typed
                .candidates
                .iter()
                .find(|candidate| candidate.text == "你好")
                .expect("nihao recalls 你好")
                .id;

            // Each override action persists exactly one row under the reading the
            // engine recomputed from the candidate's own decoded token path.
            for (action, kind, weight) in [
                (CandidateAction::Block, CandidateOverrideKind::Blocked, 0),
                (CandidateAction::Pin, CandidateOverrideKind::Pinned, 0),
            ] {
                let outcome = session.apply_candidate_action(nihao_id, action).unwrap();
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

            // An override is keyed by reading and text, so a homophone keeps its own row.
            let nihao_homophone = typed
                .candidates
                .iter()
                .find(|candidate| candidate.text == "泥嚎")
                .expect("nihao recalls 泥嚎")
                .id;
            let homophone = session
                .apply_candidate_action(nihao_homophone, CandidateAction::Pin)
                .unwrap();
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
        fn pinning_a_pinned_candidate_clears_the_override() {
            let db = TempDb::new("candidate-action-unpin");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let engine = make_engine(Arc::clone(&store), ExtensionConfig::default());
            let mut session = engine.new_session();

            let typed = session.handle(Action::InsertText("nihao".into())).unwrap();
            let nihao_id = typed
                .candidates
                .iter()
                .find(|candidate| candidate.text == "你好")
                .expect("nihao recalls 你好")
                .id;

            session
                .apply_candidate_action(nihao_id, CandidateAction::Pin)
                .unwrap();
            let pinned = session.refresh_candidates().unwrap();
            let pinned_candidate = pinned
                .candidates
                .iter()
                .find(|candidate| candidate.text == "你好")
                .expect("a pinned candidate stays recalled");
            assert!(pinned_candidate.has_attribute(yivacy_types::CandidateAttribute::Pinned));
            assert_eq!(
                pinned.candidates[0].text, "你好",
                "a pinned candidate moves to the front"
            );

            // The same action on an already pinned candidate cancels the pin.
            let pinned_id = pinned_candidate.id;
            session
                .apply_candidate_action(pinned_id, CandidateAction::Pin)
                .unwrap();
            assert_eq!(store.override_page(0, 8).unwrap().total_count, 0);
            let unpinned = session.refresh_candidates().unwrap();
            assert!(unpinned.candidates.iter().all(|candidate| {
                !candidate.has_attribute(yivacy_types::CandidateAttribute::Pinned)
            }));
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
                .with_learning_sink(store.clone());
            let score = |code: &str| {
                engine.new_session().handle(Action::InsertText(code.into())).unwrap()
                    .candidates.iter().find(|c| c.text == "行").unwrap().score_q16
            };
            let before = score("xing");
            let mut session = engine.new_session();
            let typed = session.handle(Action::InsertText("hang".into())).unwrap();
            let hang = typed.candidates.iter().find(|c| c.text == "行").unwrap();
            session.apply_candidate_action(hang.id, CandidateAction::AdjustCount { delta: 5 }).unwrap();
            let snapshot = store.context_score_snapshot().unwrap();
            assert!(snapshot.phrase_bonus_q16("hang", "行") > 0);
            assert_eq!(snapshot.phrase_bonus_q16("xing", "行"), 0);
            assert!(score("hang") > hang.score_q16);
            assert_eq!(score("xing"), before);
        }

        #[test]
        fn adjust_count_action_targets_the_layer_of_the_candidate() {
            let db = TempDb::new("candidate-action-count");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let engine = make_engine(Arc::clone(&store), ExtensionConfig::default());
            let mut session = engine.new_session();

            let typed = session.handle(Action::InsertText("nihao".into())).unwrap();
            let nihao_id = typed
                .candidates
                .iter()
                .find(|candidate| candidate.text == "你好")
                .expect("nihao recalls 你好")
                .id;

            // A dictionary word counts in the dynamic frequency layer.
            session
                .apply_candidate_action(nihao_id, CandidateAction::AdjustCount { delta: 2 })
                .unwrap();
            assert_eq!(
                store
                    .dictionary_page(
                        yivacy_user::UserDictionaryLayer::Frequency,
                        0,
                        8,
                        yivacy_user::UserDictionarySort::Alphabetical,
                        String::new()
                    )
                    .unwrap()
                    .entries[0]
                    .frequency,
                Some(2)
            );
            assert_eq!(
                store
                    .dictionary_page(
                        yivacy_user::UserDictionaryLayer::Permanent,
                        0,
                        8,
                        yivacy_user::UserDictionarySort::Alphabetical,
                        String::new()
                    )
                    .unwrap()
                    .total_count,
                0
            );

            // During probation the static dictionary candidate still targets Frequency.
            store.merge_json(r#"{
                "entries": [
                    {
                        "layer": "permanent", "code": "nihao", "text": "你好",
                        "reading": ["ni", "hao"], "frequency": 1, "effective_frequency": 1
                    }
                ],
                "context_bigrams": []
            }"#.as_bytes()).unwrap();
            let probation = session.refresh_candidates().unwrap();
            let candidate = probation.candidates.iter().find(|c| c.text == "你好").unwrap();
            assert!(!candidate.has_attribute(yivacy_types::CandidateAttribute::User));
            let deleted = session.apply_candidate_action(candidate.id, CandidateAction::DeleteUserEntry).unwrap();
            assert_eq!(deleted.deleted_entries, 0);
            session.apply_candidate_action(candidate.id, CandidateAction::AdjustCount { delta: 1 }).unwrap();
            let frequency = store.dictionary_page(
                yivacy_user::UserDictionaryLayer::Frequency, 0, 8,
                yivacy_user::UserDictionarySort::Alphabetical, String::new(),
            ).unwrap();
            assert_eq!(frequency.entries[0].frequency, Some(3));

            // Raising the permanent count to two makes the same candidate a user word.
            store.adjust_dictionary_frequency(
                yivacy_user::UserDictionaryLayer::Permanent, "nihao".into(), "你好".into(), 1,
            ).unwrap();
            session.refresh_candidates().unwrap();
            let refreshed = session.handle(Action::InsertText("".into())).unwrap();
            let user_id = refreshed
                .candidates
                .iter()
                .find(|candidate| candidate.text == "你好")
                .expect("nihao still recalls 你好")
                .id;
            session
                .apply_candidate_action(user_id, CandidateAction::AdjustCount { delta: 3 })
                .unwrap();
            assert_eq!(
                store
                    .dictionary_page(
                        yivacy_user::UserDictionaryLayer::Permanent,
                        0,
                        8,
                        yivacy_user::UserDictionarySort::Alphabetical,
                        String::new()
                    )
                    .unwrap()
                    .entries[0]
                    .frequency,
                Some(5)
            );
        }

        #[test]
        fn delete_user_entry_action_preserves_frequency_rows() {
            let db = TempDb::new("candidate-action-delete");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let engine = make_engine(Arc::clone(&store), ExtensionConfig::default());
            let mut session = engine.new_session();

            // Seed the same reading and text in both user layers.
            store.merge_json(r#"{
                "entries": [
                    {
                        "layer": "permanent", "code": "nihao", "text": "你好",
                        "reading": ["ni", "hao"], "frequency": 3, "effective_frequency": 3
                    },
                    {
                        "layer": "frequency", "code": "nihao", "text": "你好",
                        "reading": ["ni", "hao"], "frequency": 3, "effective_frequency": 3, "source": "dictionary"
                    }
                ],
                "context_bigrams": []
            }"#.as_bytes()).unwrap();
            assert_eq!(
                store
                    .dictionary_page(yivacy_user::UserDictionaryLayer::Frequency, 0, 8, yivacy_user::UserDictionarySort::Alphabetical, String::new())
                    .unwrap()
                    .total_count,
                1
            );
            assert_eq!(
                store
                    .dictionary_page(yivacy_user::UserDictionaryLayer::Permanent, 0, 8, yivacy_user::UserDictionarySort::Alphabetical, String::new())
                    .unwrap()
                    .total_count,
                1
            );

            let typed = session.handle(Action::InsertText("nihao".into())).unwrap();
            let nihao_id = typed
                .candidates
                .iter()
                .find(|candidate| candidate.text == "你好")
                .expect("nihao recalls 你好")
                .id;
            let outcome = session
                .apply_candidate_action(nihao_id, CandidateAction::DeleteUserEntry)
                .unwrap();
            assert_eq!(outcome.code, "nihao");
            assert_eq!(outcome.text, "你好");
            assert_eq!(outcome.deleted_entries, 1);
            let frequency_page = store
                .dictionary_page(yivacy_user::UserDictionaryLayer::Frequency, 0, 8, yivacy_user::UserDictionarySort::Alphabetical, String::new())
                .unwrap();
            assert_eq!(frequency_page.total_count, 1);
            assert_eq!(frequency_page.entries[0].frequency, Some(3));
            assert_eq!(
                store
                    .dictionary_page(yivacy_user::UserDictionaryLayer::Permanent, 0, 8, yivacy_user::UserDictionarySort::Alphabetical, String::new())
                    .unwrap()
                    .total_count,
                0
            );

            let repeated = session
                .apply_candidate_action(nihao_id, CandidateAction::DeleteUserEntry)
                .unwrap();
            assert_eq!(repeated.deleted_entries, 0);
            assert_eq!(
                store
                    .dictionary_page(yivacy_user::UserDictionaryLayer::Frequency, 0, 8, yivacy_user::UserDictionarySort::Alphabetical, String::new())
                    .unwrap(),
                frequency_page
            );
        }

        #[test]
        fn candidate_actions_reject_stale_unknown_and_undecoded_candidates() {
            let sink = Arc::new(RecordingSink::default());
            let engine = make_engine(Arc::clone(&sink), ExtensionConfig::default());
            let mut session = engine.new_session();

            // A presentation candidate carries no decoded metadata.
            let typed = session.handle(Action::InsertText("kaixin".into())).unwrap();
            let emoji_id = typed
                .candidates
                .iter()
                .find(|candidate| candidate.text == "😊")
                .expect("kaixin recalls the 😊 presentation candidate")
                .id;
            assert_eq!(
                session
                    .apply_candidate_action(emoji_id, CandidateAction::Block)
                    .unwrap_err()
                    .code(),
                ErrorCode::InvalidInput
            );

            // An identifier that no candidate ever took never resolves.
            assert_eq!(
                session
                    .apply_candidate_action(u32::MAX, CandidateAction::Block)
                    .unwrap_err()
                    .code(),
                ErrorCode::CandidateOutOfRange
            );

            // A deferred edit leaves the published list stale.
            let _ = session.edit(Action::InsertText("x".into())).unwrap();
            assert!(!session.candidates_current());
            assert_eq!(
                session
                    .apply_candidate_action(emoji_id, CandidateAction::Block)
                    .unwrap_err()
                    .code(),
                ErrorCode::CandidateOutOfRange
            );
        }

        #[test]
        fn correction_candidates_reject_every_candidate_action_without_writing() {
            let db = TempDb::new("correction-action");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("北", ["bei"], 1_000),
                DictionaryEntry::from_syllables("京", ["jing"], 1_000),
                DictionaryEntry::from_syllables("北京", ["bei", "jing"], 2_000),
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
            let mut session = engine.new_session();

            let typed = session.handle(Action::InsertText("bejiing".into())).unwrap();
            let correction = typed
                .candidates
                .iter()
                .find(|candidate| candidate.is_correction())
                .expect("a transposed code recalls a correction candidate");
            let correction_id = correction.id;
            let correction_text = correction.text.clone();

            // The product exposes no correction overrides, so every action is rejected.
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
                .any(|candidate| candidate.id == correction_id && candidate.text == correction_text));

            // Nothing was written to either dictionary layer or the override table.
            assert_eq!(store.override_page(0, 8).unwrap().total_count, 0);
            for layer in [
                yivacy_user::UserDictionaryLayer::Frequency,
                yivacy_user::UserDictionaryLayer::Permanent,
            ] {
                assert_eq!(
                    store
                        .dictionary_page(
                            layer,
                            0,
                            8,
                            yivacy_user::UserDictionarySort::Alphabetical,
                            String::new()
                        )
                        .unwrap()
                        .total_count,
                    0
                );
            }
        }

        #[test]
        fn disabled_learning_stops_new_writes_but_keeps_learned_ranking() {
            let db = TempDb::new("learning-switch");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let enabled = make_engine(Arc::clone(&store), ExtensionConfig::default());
            let mut session = enabled.new_session();

            let typed = session.handle(Action::InsertText("nihao".into())).unwrap();
            assert_ne!(typed.candidates[0].text, "泥嚎");
            let target = typed
                .candidates
                .iter()
                .find(|candidate| candidate.text == "泥嚎")
                .expect("nihao recalls 泥嚎")
                .id;
            session.commit_candidate(target).unwrap();
            store.flush().unwrap();
            let learned = store
                .dictionary_page(yivacy_user::UserDictionaryLayer::Frequency, 0, 8, yivacy_user::UserDictionarySort::Alphabetical, String::new())
                .unwrap();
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

            // Already-learned content still recalls and still ranks first.
            let typed = session.handle(Action::InsertText("nihao".into())).unwrap();
            assert_eq!(typed.candidates[0].text, "泥嚎");
            let nihao_id = typed
                .candidates
                .iter()
                .find(|candidate| candidate.text == "你好")
                .expect("nihao recalls 你好")
                .id;
            session.commit_candidate(nihao_id).unwrap();
            store.flush().unwrap();

            // No learning event was produced, so no row and no frequency changed.
            assert_eq!(store.stats().accepted, accepted_before);
            let after = store
                .dictionary_page(yivacy_user::UserDictionaryLayer::Frequency, 0, 8, yivacy_user::UserDictionarySort::Alphabetical, String::new())
                .unwrap();
            assert_eq!(after.total_count, 1);
            assert_eq!(after.entries[0].frequency, learned_frequency);
        }

        fn punctuation_mapping() -> KeyMapping {
            KeyMapping {
                key: KeyPattern {
                    virtual_key: key_codes::VK_OEM_COMMA,
                    scan_code: None,
                    extended: None,
                    unicode: Some(','),
                    modifiers: KeyModifiers(0),
                    input_mode: Some(InputMode::Chinese),
                    when_composing: Some(true),
                },
                trigger: KeyMappingTrigger::Down,
                output: KeyOutput::CommitTextAfterComposition { text: "，".to_owned() },
            }
        }

        fn route_comma(session: &mut Session, index: Option<usize>) -> Arc<Snapshot> {
            let viewport = index.map(|i| KeyCandidateViewport {
                generation: session.snapshot().generation,
                page_start: (i / 7 * 7) as u32,
                page_len: 7,
                selected_index: Some((i % 7) as u32),
            });
            session.route_key_event(
                KeyInputEvent {
                    phase: KeyEventPhase::Down,
                    stroke: KeyStroke { virtual_key: key_codes::VK_OEM_COMMA, ..KeyStroke::text(',') },
                },
                &KeyRoutingContext { viewport, ..Default::default() },
            ).unwrap().snapshot.unwrap()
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
                .unwrap().with_learning_sink(Arc::clone(&sink));
            for (code, corrected) in [("wo'jintain", true), ("wo'jintian", false)] {
                let make = || {
                    let mut session = engine.new_session_with_key_mappings(vec![punctuation_mapping()]);
                    let snapshot = session.handle(Action::InsertText(code.to_owned())).unwrap();
                    let index = snapshot.candidates.iter().position(|candidate| candidate.text == "我").unwrap();
                    (session, index)
                };
                let (mut split, index) = make();
                let id = split.snapshot().candidates[index].id;
                split.select_candidate_deferred(id).unwrap();
                assert!(sink.take().is_empty());
                assert_eq!(split.refresh_candidates().unwrap().candidates[0].is_correction(), corrected);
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
            store.set_override("jin".into(), "今".into(), yivacy_types::CandidateOverride::new(CandidateOverrideKind::Pinned)).unwrap();
            let engine = Engine::from_parameters(dict, EngineParameters::default()).unwrap().with_learning_sink(store);
            let mut session = engine.new_session_with_key_mappings(vec![punctuation_mapping()]);
            session.handle(Action::InsertText("jintian".into())).unwrap();
            assert_eq!(session.snapshot().candidates[0].text, "今");
            assert_eq!(session.snapshot().candidates[0].consumed_code_len, 3);
            let typed = session.handle(Action::Cancel).and_then(|_| session.handle(Action::InsertText("wo'jintian".into()))).unwrap();
            let leading = typed.candidates.iter().position(|c| c.text == "我").unwrap();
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

            let typed = session
                .handle(Action::InsertText("jin'tian'tian'qi'zhen'hao".into()))
                .unwrap();
            assert_eq!(typed.candidates[0].text, "今天天气真好");
            let prefix_id = typed
                .candidates
                .iter()
                .find(|candidate| candidate.text == "今天天气真")
                .expect("expected composed prefix partial candidate")
                .id;

            let partial = session.commit_candidate(prefix_id).unwrap();
            assert!(partial.committed.is_none());
            assert_eq!(partial.status, SnapshotStatus::CandidateVisible);
            assert_eq!(partial.preedit, "今天天气真hao");

            let tail_id = partial
                .candidates
                .iter()
                .find(|candidate| candidate.text == "号")
                .expect("expected alternate tail character candidate")
                .id;
            let committed = session.commit_candidate(tail_id).unwrap();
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

            // A synthesized prefix uses the exact same override key as any dictionary row,
            // even when the full sentence that supplied it remains selectable.
            let db = TempDb::new("composed-prefix-block");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let mut session = engine.clone().with_learning_sink(store).new_session();
            let code = "jin'tian'tian'qi'zhen'hao";
            let typed = session.handle(Action::InsertText(code.into())).unwrap();
            let prefix = typed.candidates.iter().find(|c| c.text == "今天天气真").unwrap();
            session.apply_candidate_action(prefix.id, CandidateAction::Block).unwrap();
            let refreshed = session.refresh_candidates().unwrap();
            assert_eq!(refreshed.candidates[0].text, "今天天气真好");
            assert!(refreshed.candidates.iter().all(|c| c.text != "今天天气真"));

            drop(session);
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let mut reopened = engine.with_learning_sink(store).new_session();
            let after = reopened.handle(Action::InsertText(code.into())).unwrap();
            assert_eq!(after.candidates[0].text, "今天天气真好");
            assert!(after.candidates.iter().all(|c| c.text != "今天天气真"));
        }
    };
    (engine) => {
        use super::*;
        use yivacy_dict::{DictionaryEntry, MemoryDictionary};
        use yivacy_types::{Action, ErrorCode};

        #[test]
        fn engine_open_loads_resources_and_reports_failing_stage() {
            let empty_engine = Engine::open(EngineOpenOptions::new())
                .expect("empty dictionary_bytes should open empty dictionary");
            assert_eq!(empty_engine.dictionary_size(), 0);

            let corrupt_opts =
                EngineOpenOptions::with_dictionary_bytes(Arc::new(b"bad".to_vec()));
            let corrupt_err = Engine::open(corrupt_opts)
                .err()
                .expect("corrupt dictionary bytes must fail");
            assert_eq!(corrupt_err.stage, EngineOpenStage::Dictionary);

            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 1_000),
                DictionaryEntry::from_syllables("鼻塞", ["bi", "sai"], 500).with_annotation("鼻塞(sè)"),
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
            });
            let reranker_err = Engine::open(reranker_opts)
                .err()
                .expect("invalid reranker should fail when enabled");
            assert_eq!(reranker_err.stage, EngineOpenStage::Reranker);

            let mut bad_params = (*default_engine_parameters()).as_ref().clone();
            bad_params.pinyin.max_correction_edits =
                yivacy_rules::PinyinParameters::CORRECTION_EDIT_LIMIT + 1;
            let mut param_opts =
                EngineOpenOptions::with_dictionary_bytes(Arc::clone(&dict_bytes));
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
            let result = session.handle(Action::InsertText("nihao".into())).unwrap();
            assert_eq!(result.candidates[0].text, "你好");
            assert_eq!(result.candidates[0].annotation, None);
            session.handle(Action::Cancel).unwrap();
            let annotated = session.handle(Action::InsertText("bisai".into())).unwrap();
            assert_eq!(annotated.candidates[0].text, "鼻塞");
            assert_eq!(
                annotated.candidates[0].annotation.as_deref(),
                Some("鼻塞(sè)")
            );
            let num = session.handle(Action::Cancel).unwrap();
            assert!(num.candidates.is_empty());
            let num_res = session.handle(Action::InsertText("uuszyi".into())).unwrap();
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
            let dict = MemoryDictionary::new(entries);
            let engine = Engine::with_dictionary(dict);
            let mut session = engine.new_session();

            let typed = session
                .handle(Action::InsertText("tangzhuangma".into()))
                .unwrap();
            assert_eq!(typed.candidates[0].text, "唐装吗");
            assert!(!typed.candidates[0]
                .attributes
                .contains(&yivacy_types::CandidateAttribute::Correction));

            let committed = session.handle(Action::Commit).unwrap();
            let result = committed
                .committed
                .as_ref()
                .expect("valid full-spelling sentence should commit a candidate");
            assert_eq!(result.source, yivacy_types::CandidateSource::Dictionary);
            assert_eq!(result.text, "唐装吗");
        }

        use std::sync::atomic::{AtomicU64, Ordering};
        use yivacy_rules::ranking_defaults::Q16_SCORE_UNIT;
        yivacy_tests!(temp_db);
        yivacy_tests!(test_reranker);

        fn bigram_log_score(score_q16: i32) -> f32 {
            score_q16 as f32 / Q16_SCORE_UNIT as f32 * std::f32::consts::LN_2
        }

        fn prediction_store(db: &TempDb, character: &str) -> Arc<yivacy_user::LearningStore> {
            let store = yivacy_user::LearningStore::open(db.path()).unwrap();
            let data = format!(r#"{{
                "entries":[{{"layer":"frequency","code":"wo","text":"我","reading":["wo"],
                    "frequency":10000,"effective_frequency":10000,"source":"dictionary"}}],
                "context_bigrams":[
                    {{"previous_word":"天气","next_word":"{character}","frequency":10,"effective_frequency":10}},
                    {{"previous_word":"天气","next_word":"{character}好","frequency":5,"effective_frequency":5}}
                ]
            }}"#);
            store.merge_json(data.as_bytes()).unwrap();
            Arc::new(store)
        }

        #[test]
        fn predict_next_from_learning_store() {
            let db = TempDb::new("prediction");
            let store = prediction_store(&db, "很");
            let snapshot = store.context_score_snapshot().unwrap();
            let engine = Engine::new().with_learning_sink(store);
            let results = engine.predict_next("今天天气", 2).unwrap();
            assert_eq!(results[0].text, "很");
            assert_eq!(results[1].text, "很好");
            assert_eq!(results[1].logit, bigram_log_score(snapshot.score_q16("天气", "很好")));
            assert!(engine.predict_next("今天", 2).unwrap().is_empty());
            assert!(engine.predict_next("今天天气", 0).unwrap().is_empty());
        }

        #[test]
        fn predict_next_requires_a_source() {
            let engine = Engine::new();
            assert_eq!(engine.predict_next("", 0).unwrap_err().code(), ErrorCode::UnsupportedPack);
            assert_eq!(
                engine
                    .predict_next("今天天气", 4)
                    .unwrap_err()
                    .code(),
                ErrorCode::UnsupportedPack
            );
        }

        #[cfg(feature = "neural-reranker")]
        #[test]
        fn predict_next_delegates_to_the_reranker_model() {
            use yivacy_rules::ranking_defaults::PREDICTION_USER_BIGRAM_ALPHA;

            let reranker = open_test_reranker();
            let engine = Engine::new().with_reranker_model(Arc::new(reranker));

            let predictions = engine.predict_next("今天天气", 3).unwrap();
            assert_eq!(predictions.len(), 3);
            let all = engine.predict_next("今天天气", 64).unwrap();
            assert!(all.len() > predictions.len());
            assert_eq!(&all[..predictions.len()], predictions.as_slice());
            assert!(engine
                .predict_next("今天天气", 0)
                .unwrap()
                .is_empty());

            let db = TempDb::new("prediction-fusion");
            let target = &predictions[1];
            let store = prediction_store(&db, &target.text);
            let snapshot = store.context_score_snapshot().unwrap();
            let engine = engine.with_learning_sink(store);
            let fused = engine.predict_next("今天天气", 3).unwrap();
            assert_eq!(fused[0].text, target.text);
            assert!(fused[0].logit > target.logit);
            let word = format!("{}好", target.text);
            let expected = target.logit + PREDICTION_USER_BIGRAM_ALPHA
                * bigram_log_score(snapshot.score_q16("天气", &word));
            assert_eq!(fused[1], NextPrediction { text: word, logit: expected });

            let rare_db = TempDb::new("prediction-floor");
            let rare_store = prediction_store(&rare_db, "龘");
            let snapshot = rare_store.context_score_snapshot().unwrap();
            assert!(all[..32].iter().all(|p| p.text != "龘"));
            let expected = all[31].logit + PREDICTION_USER_BIGRAM_ALPHA
                * bigram_log_score(snapshot.score_q16("天气", "龘好"));
            let fused = engine.with_learning_sink(rare_store).predict_next("今天天气", 32).unwrap();
            assert!(fused.contains(&NextPrediction { text: "龘好".into(), logit: expected }));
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
                code: code.to_owned(),
                context: Vec::new(),
                octagram_context: String::new(),
                user_context_word: None,
                reranker_context: yivacy_lm::TextScoringContext::Session(String::new()),
                prior_utf16_len: 0,
                refresh_cache: None,
                next_candidate_id: 1,
                allow_extension: false,
            }
        }

        /// Returns the canonical override key the engine derives for one candidate.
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
        fn blocked_candidates_leave_the_computed_list() {
            let db = TempDb::new("compute-blocked");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let engine = make_compute_engine(Some(Arc::clone(&store)));

            let baseline = engine.compute(&compute_input("nihao"), None).unwrap().unwrap();
            assert!(baseline.candidates.iter().any(|c| c.text == "你好"));
            let code = override_key(&baseline, "你好");
            assert_eq!(code, "nihao");

            store
                .set_override(code, "你好".to_owned(), yivacy_types::CandidateOverride::new(CandidateOverrideKind::Blocked))
                .unwrap();
            let after = engine.compute(&compute_input("nihao"), None).unwrap().unwrap();
            assert!(!after.candidates.iter().any(|c| c.text == "你好"));

            let expected: Vec<&str> = baseline
                .candidates
                .iter()
                .map(|candidate| candidate.text.as_str())
                .filter(|text| *text != "你好")
                .collect();
            let remaining: Vec<&str> = after
                .candidates
                .iter()
                .map(|candidate| candidate.text.as_str())
                .collect();
            assert_eq!(remaining, expected);
        }

        #[test]
        fn blocked_abbreviations_honor_the_raw_input_override_key() {
            let db = TempDb::new("compute-block-raw-abbreviation");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let engine = make_compute_engine(Some(Arc::clone(&store)));
            let input = compute_input("nh");
            let before = engine.compute(&input, None).unwrap().unwrap();
            let candidate = before.candidates.iter().find(|candidate| candidate.text == "你好").unwrap();
            assert_eq!(candidate.code, "nh");
            store.set_override("nh".into(), "你好".into(), yivacy_types::CandidateOverride::new(CandidateOverrideKind::Blocked)).unwrap();
            let after = engine.compute(&input, None).unwrap().unwrap();
            assert!(!after.candidates.iter().any(|candidate| candidate.text == "你好"));
        }

        #[test]
        fn blocked_candidates_release_their_quota_slot_to_the_next_candidate() {
            let db = TempDb::new("compute-block-refill");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            // An unrelated override keeps the user snapshot rankable in both
            // passes, so only the blocked candidate differs between them.
            store
                .set_override("zzz".into(), "无关".into(), yivacy_types::CandidateOverride::new(CandidateOverrideKind::Blocked))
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

            let baseline = engine.compute(&compute_input("nihao"), None).unwrap().unwrap();
            let before = sentences(&baseline);
            assert_eq!(
                before.len(),
                yivacy_rules::decoder_defaults::MAX_SHORT_SENTENCE_CANDIDATES,
                "the sentence bucket must be full before the block: {before:?}"
            );

            // Fifteen two-character sentences exist, so a blocked member of the
            // full bucket has unseen candidates behind it.
            let blocked = before[0].clone();
            store
                .set_override(
                    override_key(&baseline, &blocked),
                    blocked.clone(),
                    yivacy_types::CandidateOverride::new(CandidateOverrideKind::Blocked),
                )
                .unwrap();
            let after = engine.compute(&compute_input("nihao"), None).unwrap().unwrap();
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
        fn pinned_candidates_move_to_the_front_without_reordering_the_rest() {
            let db = TempDb::new("compute-pinned");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let engine = make_compute_engine(Some(Arc::clone(&store)));

            let baseline = engine.compute(&compute_input("nihao"), None).unwrap().unwrap();
            assert_ne!(baseline.candidates[0].text, "泥嚎");
            let code = override_key(&baseline, "泥嚎");
            assert_eq!(code, "nihao");

            store
                .set_override(code, "泥嚎".to_owned(), yivacy_types::CandidateOverride::new(CandidateOverrideKind::Pinned))
                .unwrap();
            let after = engine.compute(&compute_input("nihao"), None).unwrap().unwrap();
            assert_eq!(after.candidates[0].text, "泥嚎");

            let expected: Vec<&str> = baseline
                .candidates
                .iter()
                .map(|candidate| candidate.text.as_str())
                .filter(|text| *text != "泥嚎")
                .collect();
            let rest: Vec<&str> = after
                .candidates
                .iter()
                .skip(1)
                .map(|candidate| candidate.text.as_str())
                .collect();
            assert_eq!(rest, expected);
        }

        #[test]
        fn an_empty_override_table_computes_exactly_like_no_learning_sink() {
            let db = TempDb::new("compute-empty");
            let store = Arc::new(LearningStore::open(db.path()).unwrap());
            let with_empty_store = make_compute_engine(Some(store));
            let without_sink = make_compute_engine(None);

            let empty = with_empty_store
                .compute(&compute_input("nihao"), None)
                .unwrap()
                .unwrap();
            let none = without_sink
                .compute(&compute_input("nihao"), None)
                .unwrap()
                .unwrap();
            assert!(!empty.candidates.is_empty());
            assert_eq!(empty.candidates, none.candidates);
        }
    };
}
