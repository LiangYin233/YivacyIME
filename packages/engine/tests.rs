use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use yivacy_dict::{DictionaryEntry, MemoryDictionary};
use yivacy_types::key_codes::*;

use super::{
    Action, CandidateSource, ConfigInputMode, ConfigKeyMapping, ConfigKeyMappingTrigger,
    ConfigKeyModifiers, ConfigKeyOutput, ConfigKeyPattern, EmojiTable, Engine, EngineSession,
    ErrorCode, ExtensionConfig, ExtensionResources, KeyCandidateViewport, KeyDisposition,
    KeyEffect, KeyEventPhase, KeyInputEvent, KeyRoutingContext, KeyStroke, LearningEvent,
    LearningSelectionSignal, LearningSink, LearningSinkAdapter, LearningStore, LearningToken,
    ModeCandidate, ModeProvider, ModeRegistry, PhysicalKeyStroke, UserDictionaryLayer, YivacyError,
};

static NEXT_LEARNING_FILE: AtomicU64 = AtomicU64::new(1);

fn learning_database_path(label: &str) -> std::path::PathBuf {
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("learning test clock should follow the Unix epoch")
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
        "yivacy-engine-{label}-{}-{timestamp}-{}.db",
        std::process::id(),
        NEXT_LEARNING_FILE.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::File::create_new(&path).expect("learning test database should be fresh");
    path
}

#[derive(Default)]
struct SignalRecordingSink(Mutex<Vec<LearningEvent>>);

impl LearningSink for SignalRecordingSink {
    fn record(&self, event: LearningEvent) -> bool {
        self.0
            .lock()
            .expect("signal sink lock should work")
            .push(event);
        true
    }
}

#[test]
fn persisted_user_bigram_ranking_follows_commit_order() {
    let db_path = learning_database_path("context");
    let store = LearningStore::open(&db_path).expect("user learning store should open");
    let train = |token_path: Vec<LearningToken>| LearningEvent {
        code: "nihao".to_owned(),
        text: token_path
            .iter()
            .map(|token| token.text.as_str())
            .collect::<String>(),
        source: CandidateSource::Dictionary,
        token_path,
        selection_signals: Vec::new(),
        permanent: false,
    };
    let token = |code: &str, text: &str| LearningToken {
        code: code.to_owned(),
        text: text.to_owned(),
        reading: vec![code.to_owned()],
    };
    for _ in 0..20 {
        store.record(train(vec![token("ni", "你"), token("hao", "好")]));
        store.record(train(vec![token("ni", "我"), token("hao", "们")]));
    }
    store.flush().expect("training rows should reach SQLite");
    let learning = LearningSinkAdapter::new(store);
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("你", ["ni"], 100),
        DictionaryEntry::from_syllables("我", ["ni"], 100),
        DictionaryEntry::from_syllables("好", ["hao"], 100),
        DictionaryEntry::from_syllables("们", ["hao"], 100),
    ]);
    let engine = Engine::with_dictionary(dictionary).with_learning_sink(learning.clone());
    let mut session = engine.new_session().expect("session should create");
    for key in "nihao".chars() {
        session
            .handle(Action::Key(KeyStroke::text(key)))
            .expect("input key should be accepted");
    }

    assert_eq!(session.snapshot().candidates[0].text, "我们");

    drop(session);
    drop(engine);
    drop(learning);
    let _ = std::fs::remove_file(&db_path);
    let _ = std::fs::remove_file(db_path.with_extension("db-wal"));
    let _ = std::fs::remove_file(db_path.with_extension("db-shm"));
}

#[test]
fn permanent_dictionary_rows_are_recalled_by_the_engine() {
    let db_path = learning_database_path("permanent");
    let store = LearningStore::open(&db_path).expect("user dictionary should open");
    let event = LearningEvent {
        code: "nihao".to_owned(),
        text: "你好".to_owned(),
        source: CandidateSource::Dictionary,
        token_path: vec![
            LearningToken {
                code: "ni".to_owned(),
                text: "你".to_owned(),
                reading: vec!["ni".to_owned()],
            },
            LearningToken {
                code: "hao".to_owned(),
                text: "好".to_owned(),
                reading: vec!["hao".to_owned()],
            },
        ],
        selection_signals: Vec::new(),
        permanent: true,
    };
    assert!(store.record(event));
    store.flush().expect("permanent entry should persist");
    let learning = LearningSinkAdapter::new(store);
    let engine = Engine::with_dictionary(MemoryDictionary::new(std::iter::empty()))
        .with_learning_sink(learning.clone());
    let mut session = engine.new_session().expect("session should create");
    for key in "nihao".chars() {
        session
            .handle(Action::Key(KeyStroke::text(key)))
            .expect("input should be accepted");
    }
    assert!(session
        .snapshot()
        .candidates
        .iter()
        .any(|candidate| candidate.text == "你好"));

    drop(session);
    drop(engine);
    drop(learning);
    let _ = std::fs::remove_file(&db_path);
    let _ = std::fs::remove_file(db_path.with_extension("db-wal"));
    let _ = std::fs::remove_file(db_path.with_extension("db-shm"));
}

#[test]
fn long_decoded_paths_keep_complete_readings_after_restart() {
    for token_count in [32, 33, 64] {
        let db_path = learning_database_path("long-path");
        let dictionary =
            || MemoryDictionary::new([DictionaryEntry::from_syllables("啊", ["a"], 100)]);
        let code = "a".repeat(token_count);
        let text = "啊".repeat(token_count);
        let learning = LearningSinkAdapter::new(LearningStore::open(&db_path).unwrap());
        let engine = Engine::with_dictionary(dictionary()).with_learning_sink(learning.clone());
        let mut session = engine.new_session().unwrap();
        for ch in code.chars() {
            session.edit(Action::Key(KeyStroke::text(ch))).unwrap();
        }
        session.refresh_candidates().unwrap();
        let id = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| {
                candidate.text == text && usize::from(candidate.consumed_code_len) == token_count
            })
            .unwrap()
            .id;
        assert_eq!(
            session
                .commit_candidate(id)
                .unwrap()
                .committed
                .unwrap()
                .text,
            text
        );
        learning.flush().unwrap();
        let snapshot = learning.context_score_snapshot().unwrap();
        assert!(snapshot.learned_word_index().groups().iter().any(|group| {
            group.reading == vec!["a"; token_count]
                && group
                    .words
                    .iter()
                    .any(|word| word.code == code && word.text == text)
        }));
        drop(session);
        drop(engine);
        drop(learning);

        let store = LearningStore::open(&db_path).unwrap();
        let shorter_code = "a".repeat(token_count - 1);
        assert_eq!(store.overlay().frequency(&code, &text), 1);
        assert_eq!(store.overlay().frequency(&shorter_code, &text), 0);
        let engine = Engine::with_dictionary(dictionary())
            .with_learning_sink(LearningSinkAdapter::new(store));
        let mut session = engine.new_session().unwrap();
        session.handle(Action::InsertText(code)).unwrap();
        assert!(session.snapshot().candidates.iter().any(|candidate| {
            candidate.text == text && usize::from(candidate.consumed_code_len) == token_count
        }));
        session.handle(Action::Reset).unwrap();
        session.handle(Action::InsertText(shorter_code)).unwrap();
        assert!(!session.snapshot().candidates.iter().any(|candidate| {
            candidate.text == text && usize::from(candidate.consumed_code_len) == token_count - 1
        }));
        drop(session);
        drop(engine);
        let _ = std::fs::remove_file(&db_path);
        let _ = std::fs::remove_file(db_path.with_extension("db-wal"));
        let _ = std::fs::remove_file(db_path.with_extension("db-shm"));
    }
}

#[test]
fn core_session_applies_actions_in_arrival_order() {
    let engine = Engine::default();
    let mut session = engine.new_session().expect("session should create");
    session
        .handle(Action::Key(KeyStroke::text('a')))
        .expect("first key should be accepted");
    session
        .handle(Action::Key(KeyStroke::text('b')))
        .expect("the next key applies to the current session");
    assert_eq!(session.snapshot().preedit, "ab");
}

#[test]
fn configured_shift_mapping_toggles_mode_on_release() {
    let mappings = test_default_key_mappings();
    let mut session = routed_session(mappings);
    let context = routing_context();
    let down = session
        .route_key_event(key_event(KeyEventPhase::Down, VK_SHIFT, None, 1), &context)
        .unwrap();
    assert_eq!(down.disposition, KeyDisposition::PassThrough);
    assert_eq!(down.effect, None);

    let up = session
        .route_key_event(key_event(KeyEventPhase::Up, VK_SHIFT, None, 0), &context)
        .unwrap();
    assert_eq!(up.disposition, KeyDisposition::PassThrough);
    assert_eq!(up.effect, Some(KeyEffect::ToggleInputMode));
    assert!(up.snapshot.is_none());
}

#[test]
fn sided_shift_mappings_match_the_physical_scan_code() {
    for (virtual_key, scan_code, enabled) in [
        (VK_LSHIFT, SC_LSHIFT, true),
        (VK_LSHIFT, SC_RSHIFT, false),
        (VK_RSHIFT, SC_LSHIFT, false),
        (VK_RSHIFT, SC_RSHIFT, true),
    ] {
        let mut mapping = test_default_key_mappings().remove(0);
        mapping.key.virtual_key = virtual_key;
        let mut session = routed_session(vec![mapping]);
        let context = routing_context();
        for phase in [KeyEventPhase::Down, KeyEventPhase::Up] {
            let mut event = key_event(
                phase,
                VK_SHIFT,
                None,
                u16::from(phase == KeyEventPhase::Down),
            );
            event.stroke.scan_code = scan_code;
            let decision = session.route_key_event(event, &context).unwrap();
            assert_eq!(
                decision.effect,
                (enabled && phase == KeyEventPhase::Up).then_some(KeyEffect::ToggleInputMode),
                "virtual_key={virtual_key:#x}, scan_code={scan_code:#x}, phase={phase:?}",
            );
        }
    }
}

#[test]
fn configured_tap_mapping_runs_on_release_for_any_key() {
    let mapping = key_mapping(
        VK_F1,
        ConfigKeyMappingTrigger::Tap,
        ConfigKeyOutput::ToggleInputMode,
    );
    let mut session = routed_session(vec![mapping]);
    let context = routing_context();

    let down = session
        .route_key_event(key_event(KeyEventPhase::Down, VK_F1, None, 0), &context)
        .unwrap();
    assert_eq!(down.disposition, KeyDisposition::PassThrough);
    assert_eq!(down.effect, None);

    let up = session
        .route_key_event(key_event(KeyEventPhase::Up, VK_F1, None, 0), &context)
        .unwrap();
    assert_eq!(up.disposition, KeyDisposition::PassThrough);
    assert_eq!(up.effect, Some(KeyEffect::ToggleInputMode));
}

#[test]
fn tap_toggle_does_not_consume_key_up_when_another_key_was_already_held() {
    let mut shift = key_mapping(
        VK_SHIFT,
        ConfigKeyMappingTrigger::Tap,
        ConfigKeyOutput::ToggleInputMode,
    );
    shift.key.modifiers = ConfigKeyModifiers(1);
    shift.key.input_mode = None;
    let mut session = routed_session(vec![
        shift,
        key_mapping(
            VK_F1,
            ConfigKeyMappingTrigger::Down,
            ConfigKeyOutput::PassThrough,
        ),
    ]);
    let context = routing_context();

    let held = session
        .route_key_event(key_event(KeyEventPhase::Down, VK_F1, None, 0), &context)
        .unwrap();
    assert_eq!(held.disposition, KeyDisposition::PassThrough);

    let down = session
        .route_key_event(key_event(KeyEventPhase::Down, VK_SHIFT, None, 1), &context)
        .unwrap();
    assert_eq!(down.disposition, KeyDisposition::PassThrough);
    assert_eq!(down.effect, None);

    let up = session
        .route_key_event(key_event(KeyEventPhase::Up, VK_SHIFT, None, 0), &context)
        .unwrap();
    assert_eq!(up.disposition, KeyDisposition::PassThrough);
    assert_eq!(up.effect, None);
}

#[test]
fn tap_candidate_key_up_waits_for_stale_candidates_without_consuming_the_gesture() {
    let mut session = routed_session(vec![key_mapping(
        VK_F1,
        ConfigKeyMappingTrigger::Tap,
        ConfigKeyOutput::Commit,
    )]);
    session.handle(Action::InsertText("shi".into())).unwrap();
    session.edit(Action::InsertText("x".into())).unwrap();
    assert!(!session.candidates_current());

    let context = routing_context();
    let down = key_event(KeyEventPhase::Down, VK_F1, None, 0);
    assert!(!session.key_requires_candidates(down, &context));
    assert_eq!(
        session.route_key_event(down, &context).unwrap().disposition,
        KeyDisposition::PassThrough
    );

    let up = key_event(KeyEventPhase::Up, VK_F1, None, 0);
    assert!(session.key_requires_candidates(up, &context));
    assert!(session.key_requires_candidates(up, &context));
    session.refresh_candidates().unwrap();

    let committed = session.route_key_event(up, &context).unwrap();
    assert_eq!(committed.disposition, KeyDisposition::Consume);
    assert!(committed.snapshot.is_some());
}

#[test]
fn pending_navigation_suppresses_commit_and_selection_on_both_key_phases() {
    for trigger in [ConfigKeyMappingTrigger::Down, ConfigKeyMappingTrigger::Tap] {
        for output in [ConfigKeyOutput::Commit, ConfigKeyOutput::SelectCandidate] {
            let mut session = routed_session(vec![key_mapping(VK_F1, trigger, output)]);
            session.handle(Action::InsertText("shi".into())).unwrap();
            let before = session.snapshot().clone();
            let context = KeyRoutingContext {
                navigation_pending: true,
                ..routing_context()
            };

            let down = session
                .route_key_event(key_event(KeyEventPhase::Down, VK_F1, None, 0), &context)
                .unwrap();
            assert_eq!(down.disposition, KeyDisposition::Consume);
            assert!(down.snapshot.is_none());
            assert_eq!(session.snapshot(), &before);

            let up = session
                .route_key_event(key_event(KeyEventPhase::Up, VK_F1, None, 0), &context)
                .unwrap();
            assert_eq!(up.disposition, KeyDisposition::Consume);
            assert!(up.snapshot.is_none());
            assert_eq!(session.snapshot(), &before);
        }
    }
}

#[test]
fn pending_navigation_keeps_empty_composition_commit_mappings_passthrough() {
    for trigger in [ConfigKeyMappingTrigger::Down, ConfigKeyMappingTrigger::Tap] {
        for output in [ConfigKeyOutput::Commit, ConfigKeyOutput::SelectCandidate] {
            let mut session = routed_session(vec![key_mapping(VK_F1, trigger, output)]);
            let context = KeyRoutingContext {
                navigation_pending: true,
                ..routing_context()
            };

            let down = session
                .route_key_event(key_event(KeyEventPhase::Down, VK_F1, None, 0), &context)
                .unwrap();
            assert_eq!(down.disposition, KeyDisposition::PassThrough);
            let up = session
                .route_key_event(key_event(KeyEventPhase::Up, VK_F1, None, 0), &context)
                .unwrap();
            assert_eq!(up.disposition, KeyDisposition::PassThrough);
        }
    }
}

#[test]
fn tap_selection_after_navigation_ack_uses_the_latest_viewport() {
    let mapping = key_mapping(
        VK_F1,
        ConfigKeyMappingTrigger::Tap,
        ConfigKeyOutput::SelectCandidate,
    );
    let engine = Engine::with_dictionary(MemoryDictionary::new([
        DictionaryEntry::from_syllables("是", ["shi"], 100),
        DictionaryEntry::from_syllables("时", ["shi"], 90),
    ]));
    let mut session = EngineSession::new(engine.new_session().unwrap(), vec![mapping]);
    session.handle(Action::InsertText("shi".into())).unwrap();

    let pending_context = KeyRoutingContext {
        navigation_pending: true,
        ..routing_context()
    };
    let down = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_F1, None, 0),
            &pending_context,
        )
        .unwrap();
    assert_eq!(down.disposition, KeyDisposition::Consume);

    let selected = session.snapshot().candidates[1].id;
    let acknowledged_context = KeyRoutingContext {
        viewport: Some(KeyCandidateViewport {
            visible_ids: vec![selected],
            selected_id: Some(selected),
        }),
        navigation_pending: false,
        ..routing_context()
    };
    let up = session
        .route_key_event(
            key_event(KeyEventPhase::Up, VK_F1, None, 0),
            &acknowledged_context,
        )
        .unwrap();
    assert_eq!(up.disposition, KeyDisposition::Consume);
    assert_eq!(up.snapshot.unwrap().committed.unwrap().text, "时");
}

#[test]
fn shifted_symbol_mapping_commits_and_does_not_toggle_mode() {
    let mapping = ConfigKeyMapping {
        key: ConfigKeyPattern {
            when_composing: None,
            virtual_key: VK_OEM_COMMA,
            scan_code: None,
            extended: None,
            unicode: None,
            modifiers: ConfigKeyModifiers(1),
            input_mode: Some(ConfigInputMode::Chinese),
        },
        trigger: ConfigKeyMappingTrigger::Down,
        output: ConfigKeyOutput::CommitTextAfterComposition {
            text: "《".to_owned(),
        },
    };
    let mut session = routed_session(vec![mapping]);
    for character in ['s', 'h', 'i'] {
        session
            .handle(Action::Key(KeyStroke::text(character)))
            .unwrap();
    }
    let context = routing_context();

    session
        .route_key_event(key_event(KeyEventPhase::Down, VK_SHIFT, None, 1), &context)
        .unwrap();
    let symbol = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_OEM_COMMA, Some(','), 1),
            &context,
        )
        .unwrap();
    assert_eq!(symbol.disposition, KeyDisposition::Consume);
    assert_eq!(symbol.snapshot.unwrap().committed.unwrap().text, "是《");

    let symbol_up = session
        .route_key_event(
            key_event(KeyEventPhase::Up, VK_OEM_COMMA, Some(','), 1),
            &context,
        )
        .unwrap();
    assert_eq!(symbol_up.disposition, KeyDisposition::Consume);
    let shift_up = session
        .route_key_event(key_event(KeyEventPhase::Up, VK_SHIFT, None, 0), &context)
        .unwrap();
    assert_eq!(shift_up.effect, None);
}

#[test]
fn standalone_symbol_does_not_enter_frequency_learning() {
    let db_path = learning_database_path("symbol");
    let learning = LearningSinkAdapter::new(
        LearningStore::open(&db_path).expect("learning store should open"),
    );
    let mapping = ConfigKeyMapping {
        key: ConfigKeyPattern {
            when_composing: None,
            virtual_key: VK_OEM_COMMA,
            scan_code: None,
            extended: None,
            unicode: None,
            modifiers: ConfigKeyModifiers(0),
            input_mode: Some(ConfigInputMode::Chinese),
        },
        trigger: ConfigKeyMappingTrigger::Down,
        output: ConfigKeyOutput::CommitTextAfterComposition {
            text: "，".to_owned(),
        },
    };
    let engine = Engine::with_dictionary(MemoryDictionary::new([DictionaryEntry::from_syllables(
        "是",
        ["shi"],
        100,
    )]))
    .with_learning_sink(learning.clone());
    let mut session = EngineSession::new(engine.new_session().unwrap(), vec![mapping]);
    let context = routing_context();

    let symbol = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_OEM_COMMA, Some(','), 0),
            &context,
        )
        .expect("standalone symbol should route");
    assert_eq!(symbol.snapshot.unwrap().committed.unwrap().text, "，");
    assert_eq!(learning.stats().unwrap().accepted, 0);

    for character in "shi".chars() {
        session
            .handle(Action::Key(KeyStroke::text(character)))
            .expect("composition key should be accepted");
    }
    let committed = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_OEM_COMMA, Some(','), 0),
            &context,
        )
        .expect("punctuation after composition should route");
    assert_eq!(committed.snapshot.unwrap().committed.unwrap().text, "是，");
    learning.flush().expect("learning queue should flush");
    let frequency = learning
        .dictionary_page(UserDictionaryLayer::Frequency, 0, 8)
        .expect("frequency layer should be queryable");
    assert_eq!(frequency.total_count, 1);
    assert_eq!(frequency.entries[0].code, "shi");
    assert_eq!(frequency.entries[0].text, "是");

    drop(session);
    drop(engine);
    drop(learning);
    for file in [
        db_path.clone(),
        db_path.with_extension("db-wal"),
        db_path.with_extension("db-shm"),
    ] {
        let _ = std::fs::remove_file(file);
    }
}

#[test]
fn mapped_punctuation_obeys_commit_limit_and_only_learns_dictionary_text() {
    for (word_length, expected_commit_length) in [(1023, 1024), (1024, 1025)] {
        let word = "你".repeat(word_length);
        let learning = Arc::new(SignalRecordingSink::default());
        let engine =
            Engine::with_dictionary(MemoryDictionary::new([DictionaryEntry::from_syllables(
                word.clone(),
                ["ni"],
                100,
            )]))
            .with_learning_sink(learning.clone());
        let mut session = EngineSession::new(
            engine.new_session().unwrap(),
            vec![key_mapping(
                VK_OEM_COMMA,
                ConfigKeyMappingTrigger::Down,
                ConfigKeyOutput::CommitTextAfterComposition {
                    text: "，".to_owned(),
                },
            )],
        );
        session.handle(Action::InsertText("ni".to_owned())).unwrap();
        let selected_id = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == word)
            .expect("the complete word should be selectable")
            .id;
        let context = KeyRoutingContext {
            viewport: Some(KeyCandidateViewport {
                visible_ids: vec![selected_id],
                selected_id: Some(selected_id),
            }),
            ..routing_context()
        };
        let before = session.snapshot().clone();

        let result = session.route_key_event(
            key_event(KeyEventPhase::Down, VK_OEM_COMMA, Some(','), 0),
            &context,
        );
        if word_length == 1023 {
            let committed = result.unwrap().snapshot.unwrap().committed.unwrap();
            assert_eq!(committed.text, format!("{word}，"));
            assert_eq!(
                committed.text.encode_utf16().count(),
                expected_commit_length
            );
            let events = learning.0.lock().unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].code, "ni");
            assert_eq!(events[0].text, word);
        } else {
            let error = result.unwrap_err();
            assert_eq!(error.code(), ErrorCode::ResourceLimit);
            assert_eq!(session.snapshot(), &before);
            let released = session
                .route_key_event(
                    key_event(KeyEventPhase::Up, VK_OEM_COMMA, Some(','), 0),
                    &context,
                )
                .unwrap();
            assert_eq!(released.disposition, KeyDisposition::Consume);
            assert!(released.snapshot.is_none());
            assert_eq!(session.snapshot(), &before);
            assert!(learning.0.lock().unwrap().is_empty());
        }
    }
}

fn deferred_mapped_commit(
    suffix_length: usize,
) -> (EngineSession, Arc<SignalRecordingSink>, String, String) {
    let prefix = "你".repeat(253);
    let suffix = "好".repeat(suffix_length);
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables(prefix.clone(), ["ni"], 100),
        DictionaryEntry::from_syllables(suffix.clone(), ["hao"], 90),
    ]);
    let learning = Arc::new(SignalRecordingSink::default());
    let engine = Engine::with_dictionary(dictionary).with_learning_sink(learning.clone());
    let mut session = EngineSession::new(
        engine.new_session().unwrap(),
        vec![key_mapping(
            VK_OEM_COMMA,
            ConfigKeyMappingTrigger::Down,
            ConfigKeyOutput::CommitTextAfterComposition {
                text: "，".to_owned(),
            },
        )],
    );
    session
        .handle(Action::InsertText("nihao".to_owned()))
        .unwrap();
    let partial = session
        .snapshot()
        .candidates
        .iter()
        .find(|candidate| candidate.text == prefix && candidate.consumed_code_len == 2)
        .expect("the first word should be selectable");
    let context = KeyRoutingContext {
        viewport: Some(KeyCandidateViewport {
            visible_ids: vec![partial.id],
            selected_id: Some(partial.id),
        }),
        ..routing_context()
    };
    let decision = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_OEM_COMMA, Some(','), 0),
            &context,
        )
        .unwrap();
    assert!(!decision.candidates_current);
    assert_eq!(
        decision.snapshot.unwrap().preedit.encode_utf16().count(),
        256
    );
    assert!(session.pending_text());
    (session, learning, prefix, suffix)
}

#[test]
fn deferred_mapped_punctuation_obeys_commit_limit_and_learning_boundary() {
    for (suffix_length, expected_commit_length) in [(770, 1024), (771, 1025)] {
        let (mut session, learning, prefix, suffix) = deferred_mapped_commit(suffix_length);
        let query = session
            .prepare_candidate_query(Arc::new(std::sync::atomic::AtomicBool::new(false)))
            .unwrap();
        let result = std::thread::spawn(move || query.run().unwrap().unwrap())
            .join()
            .unwrap();
        let before_completion = session.snapshot().clone();

        let result = session.complete_candidate_query(result);
        if suffix_length == 770 {
            let committed = result.unwrap().unwrap().committed.unwrap();
            assert_eq!(committed.text, format!("{prefix}{suffix}，"));
            assert_eq!(
                committed.text.encode_utf16().count(),
                expected_commit_length
            );
            let events = learning.0.lock().unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].code, "nihao");
            assert_eq!(events[0].text, format!("{prefix}{suffix}"));
            assert_eq!(events[0].text.encode_utf16().count(), 1023);
            assert!(!session.pending_text());
        } else {
            let error = result.unwrap_err();
            assert_eq!(error.code(), ErrorCode::ResourceLimit);
            assert_eq!(session.snapshot(), &before_completion);
            assert!(!session.candidates_current());
            assert!(session.snapshot().committed.is_none());
            assert!(!session.pending_text());

            let before_key_up = session.snapshot().clone();
            let released = session
                .route_key_event(
                    key_event(KeyEventPhase::Up, VK_OEM_COMMA, Some(','), 0),
                    &routing_context(),
                )
                .unwrap();
            assert_eq!(released.disposition, KeyDisposition::Consume);
            assert!(released.snapshot.is_none());
            assert_eq!(session.snapshot(), &before_key_up);

            session.refresh_candidates().unwrap();
            assert!(session.candidates_current());
            let committed = session.handle(Action::Commit).unwrap().committed.unwrap();
            assert_eq!(committed.text, format!("{prefix}{suffix}"));
            assert_eq!(committed.text.encode_utf16().count(), 1024);
            let events = learning.0.lock().unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].code, "nihao");
            assert_eq!(events[0].text, format!("{prefix}{suffix}"));
        }
    }
}

#[test]
fn stale_candidate_query_does_not_consume_pending_mapped_text() {
    let (mut session, _, _, _) = deferred_mapped_commit(770);
    let query = session
        .prepare_candidate_query(Arc::new(std::sync::atomic::AtomicBool::new(false)))
        .unwrap();
    let result = std::thread::spawn(move || query.run().unwrap().unwrap())
        .join()
        .unwrap();
    session.handle(Action::Backspace).unwrap();
    let before_completion = session.snapshot().clone();

    assert!(session.complete_candidate_query(result).unwrap().is_none());
    assert!(session.pending_text());
    assert_eq!(session.snapshot(), &before_completion);
}

#[test]
fn punctuation_commits_the_remaining_composition_after_partial_selection() {
    let mapping = ConfigKeyMapping {
        key: ConfigKeyPattern {
            when_composing: None,
            virtual_key: VK_OEM_COMMA,
            scan_code: None,
            extended: None,
            unicode: None,
            modifiers: ConfigKeyModifiers(0),
            input_mode: Some(ConfigInputMode::Chinese),
        },
        trigger: ConfigKeyMappingTrigger::Down,
        output: ConfigKeyOutput::CommitTextAfterComposition {
            text: "，".to_owned(),
        },
    };
    let engine = Engine::with_dictionary(MemoryDictionary::new([
        DictionaryEntry::from_syllables("你", ["ni"], 100),
        DictionaryEntry::from_syllables("好吗", ["hao", "ma"], 90),
    ]));
    let mut session = EngineSession::new(engine.new_session().unwrap(), vec![mapping]);
    for character in "nihaoma".chars() {
        session
            .handle(Action::Key(KeyStroke::text(character)))
            .unwrap();
    }
    let partial = session
        .snapshot()
        .candidates
        .iter()
        .find(|candidate| candidate.text == "你" && candidate.consumed_code_len == 2)
        .expect("the first word should be selectable");
    let context = KeyRoutingContext {
        input_mode: ConfigInputMode::Chinese,
        viewport: Some(KeyCandidateViewport {
            visible_ids: vec![partial.id],
            selected_id: Some(partial.id),
        }),
        navigation_pending: false,
    };

    let decision = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_OEM_COMMA, Some(','), 0),
            &context,
        )
        .unwrap();
    assert!(!decision.candidates_current);
    assert!(decision.snapshot.unwrap().committed.is_none());
    let query = session
        .prepare_candidate_query(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(
            false,
        )))
        .unwrap();
    let result = std::thread::spawn(move || query.run().unwrap().unwrap())
        .join()
        .unwrap();
    let committed = session
        .complete_candidate_query(result)
        .unwrap()
        .unwrap()
        .committed
        .unwrap();
    assert_eq!(committed.text, "你好吗，");
}

#[test]
fn unmapped_keys_leave_composition_unchanged_on_both_edges() {
    let mut session = routed_session(Vec::new());
    session.handle(Action::InsertText("shi".into())).unwrap();
    let before = session.snapshot().clone();
    for pending in [false, true] {
        let context = KeyRoutingContext {
            navigation_pending: pending,
            ..routing_context()
        };
        for virtual_key in [
            VK_A, VK_B, VK_C, VK_D, VK_BACK, VK_DELETE, VK_ESCAPE, VK_PRIOR, VK_NEXT, VK_1, VK_7,
            VK_8,
        ] {
            for phase in [KeyEventPhase::Down, KeyEventPhase::Up] {
                let decision = session
                    .route_key_event(key_event(phase, virtual_key, None, 0), &context)
                    .unwrap();
                assert_eq!(decision.disposition, KeyDisposition::PassThrough);
                assert!(decision.snapshot.is_none());
                assert!(decision.effect.is_none());
                assert_eq!(session.snapshot(), &before);
            }
        }
    }
}

#[test]
fn consumed_key_down_pairs_its_key_up_disposition() {
    let mut session = routed_session(test_default_key_mappings());
    let context = routing_context();
    let down = session
        .route_key_event(key_event(KeyEventPhase::Down, VK_A, Some('a'), 0), &context)
        .unwrap();
    assert_eq!(down.disposition, KeyDisposition::Consume);

    let up = session
        .route_key_event(key_event(KeyEventPhase::Up, VK_A, Some('a'), 0), &context)
        .unwrap();
    assert_eq!(up.disposition, KeyDisposition::Consume);
    assert!(up.snapshot.is_none());
}

#[test]
fn inactive_candidate_digits_preserve_composition_and_pair_key_up() {
    let keys = [
        (VK_0, '0'),
        (VK_NUMPAD8, '8'),
        (VK_NUMPAD9, '9'),
        (VK_NUMPAD0, '0'),
    ];
    for pending in [false, true] {
        for stale in [false, true] {
            let mut session = routed_session(test_default_key_mappings());
            session.handle(Action::InsertText("shi".into())).unwrap();
            assert!(!session.snapshot().candidates.is_empty());
            if stale {
                session.edit(Action::Key(KeyStroke::text('s'))).unwrap();
            }
            let before = session.snapshot().clone();
            let context = KeyRoutingContext {
                navigation_pending: pending,
                ..routing_context()
            };
            for (vk, digit) in keys {
                for phase in [KeyEventPhase::Down, KeyEventPhase::Down, KeyEventPhase::Up] {
                    let mut event = key_event(phase, vk, Some(digit), 0);
                    event.stroke.repeat = phase == KeyEventPhase::Down;
                    let decision = session.route_key_event(event, &context).unwrap();
                    assert_eq!(
                        decision.disposition,
                        KeyDisposition::Consume,
                        "{vk:x}, {pending}, {stale}"
                    );
                    assert!(decision.snapshot.is_none());
                    assert!(decision.effect.is_none());
                    assert_eq!(session.snapshot(), &before);
                }
            }
        }
    }
}

#[test]
fn candidate_digits_route_normally_outside_composition_and_for_shortcuts() {
    for (vk, digit) in [
        (VK_1, '1'),
        (VK_2, '2'),
        (VK_3, '3'),
        (VK_4, '4'),
        (VK_5, '5'),
        (VK_6, '6'),
        (VK_7, '7'),
        (VK_8, '8'),
        (VK_9, '9'),
        (VK_0, '0'),
        (VK_NUMPAD8, '8'),
        (VK_NUMPAD9, '9'),
        (VK_NUMPAD0, '0'),
    ] {
        let mut session = routed_session(test_default_key_mappings());
        let context = routing_context();
        let decision = session
            .route_key_event(key_event(KeyEventPhase::Down, vk, Some(digit), 0), &context)
            .unwrap();
        assert_eq!(decision.disposition, KeyDisposition::PassThrough);
        session.handle(Action::InsertText("shi".into())).unwrap();
        let before = session.snapshot().clone();
        for pending in [false, true] {
            let context = KeyRoutingContext {
                navigation_pending: pending,
                ..routing_context()
            };
            for modifiers in [2, 4, 8] {
                for phase in [KeyEventPhase::Down, KeyEventPhase::Up] {
                    let decision = session
                        .route_key_event(key_event(phase, vk, Some(digit), modifiers), &context)
                        .unwrap();
                    assert_eq!(decision.disposition, KeyDisposition::PassThrough);
                    assert!(decision.snapshot.is_none());
                    assert_eq!(session.snapshot(), &before);
                }
            }
        }
    }
    for (vk, symbol) in [(VK_8, '*'), (VK_9, '('), (VK_0, ')')] {
        let mut session = routed_session(vec![{
            let mut mapping = key_mapping(
                vk,
                ConfigKeyMappingTrigger::Down,
                ConfigKeyOutput::PassThrough,
            );
            mapping.key.modifiers = ConfigKeyModifiers(1);
            mapping
        }]);
        session.handle(Action::InsertText("shi".into())).unwrap();
        let decision = session
            .route_key_event(
                key_event(KeyEventPhase::Down, vk, Some(symbol), 1),
                &routing_context(),
            )
            .unwrap();
        assert_eq!(decision.disposition, KeyDisposition::PassThrough);
        assert_eq!(decision.snapshot.unwrap().committed.unwrap().text, "shi");
    }
}

#[test]
fn selection_digits_use_the_current_nine_candidate_page() {
    for ordinal in 1u8..=9 {
        let engine = Engine::with_dictionary(MemoryDictionary::new(
            "一二三四五六七八九十"
                .chars()
                .map(|ch| DictionaryEntry::from_syllables(ch.to_string(), ["shi"], 100)),
        ));
        let mut session =
            EngineSession::new(engine.new_session().unwrap(), test_default_key_mappings());
        session.handle(Action::InsertText("shi".into())).unwrap();
        let page = session
            .snapshot()
            .candidates
            .iter()
            .skip(1)
            .take(9)
            .collect::<Vec<_>>();
        assert_eq!(page.len(), 9);
        let expected = page[usize::from(ordinal - 1)].text.clone();
        let context = KeyRoutingContext {
            viewport: Some(KeyCandidateViewport {
                visible_ids: page.iter().map(|candidate| candidate.id).collect(),
                selected_id: None,
            }),
            ..routing_context()
        };
        let decision = session
            .route_key_event(
                key_event(
                    KeyEventPhase::Down,
                    VK_0 + u16::from(ordinal),
                    char::from_digit(u32::from(ordinal), 10),
                    0,
                ),
                &context,
            )
            .unwrap();
        assert_eq!(decision.disposition, KeyDisposition::Consume);
        assert_eq!(decision.snapshot.unwrap().committed.unwrap().text, expected);
    }
}

#[test]
fn shift_chord_does_not_toggle_mode_when_shift_is_released() {
    let mappings = test_default_key_mappings();
    let mut session = routed_session(mappings);
    let context = routing_context();
    session
        .route_key_event(key_event(KeyEventPhase::Down, VK_SHIFT, None, 1), &context)
        .unwrap();
    session
        .route_key_event(key_event(KeyEventPhase::Down, VK_A, Some('A'), 1), &context)
        .unwrap();
    session
        .route_key_event(key_event(KeyEventPhase::Up, VK_A, Some('A'), 1), &context)
        .unwrap();
    let shift_up = session
        .route_key_event(key_event(KeyEventPhase::Up, VK_SHIFT, None, 0), &context)
        .unwrap();
    assert_eq!(shift_up.effect, None);
}

#[test]
fn shift_held_with_control_does_not_toggle_mode_on_release() {
    let mappings = test_default_key_mappings();
    let mut session = routed_session(mappings);
    let context = routing_context();
    session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_CONTROL, None, 2),
            &context,
        )
        .unwrap();
    session
        .route_key_event(key_event(KeyEventPhase::Down, VK_SHIFT, None, 3), &context)
        .unwrap();

    let shift_up = session
        .route_key_event(key_event(KeyEventPhase::Up, VK_SHIFT, None, 2), &context)
        .unwrap();
    assert_eq!(shift_up.disposition, KeyDisposition::PassThrough);
    assert_eq!(shift_up.effect, None);

    session
        .route_key_event(key_event(KeyEventPhase::Up, VK_CONTROL, None, 0), &context)
        .unwrap();
}

#[test]
fn shift_without_a_configured_mapping_does_not_toggle_mode() {
    let mut session = routed_session(Vec::new());
    let context = routing_context();
    session
        .route_key_event(key_event(KeyEventPhase::Down, VK_SHIFT, None, 1), &context)
        .unwrap();
    let shift_up = session
        .route_key_event(key_event(KeyEventPhase::Up, VK_SHIFT, None, 0), &context)
        .unwrap();
    assert_eq!(shift_up.effect, None);
}

fn key_mapping(
    virtual_key: u16,
    trigger: ConfigKeyMappingTrigger,
    output: ConfigKeyOutput,
) -> ConfigKeyMapping {
    ConfigKeyMapping {
        key: ConfigKeyPattern {
            when_composing: None,
            virtual_key,
            scan_code: None,
            extended: None,
            unicode: None,
            modifiers: ConfigKeyModifiers(0),
            input_mode: Some(ConfigInputMode::Chinese),
        },
        trigger,
        output,
    }
}

fn test_default_key_mappings() -> Vec<ConfigKeyMapping> {
    let mut shift = key_mapping(
        VK_SHIFT,
        ConfigKeyMappingTrigger::Tap,
        ConfigKeyOutput::ToggleInputMode,
    );
    shift.key.modifiers = ConfigKeyModifiers(1);
    shift.key.input_mode = None;

    let mut shifted_enter = key_mapping(
        VK_RETURN,
        ConfigKeyMappingTrigger::Down,
        ConfigKeyOutput::Commit,
    );
    shifted_enter.key.modifiers = ConfigKeyModifiers(1);

    let mut separator = key_mapping(
        VK_OEM_7,
        ConfigKeyMappingTrigger::Down,
        ConfigKeyOutput::InsertCode { text: "'".into() },
    );
    separator.key.unicode = Some('\'');
    separator.key.when_composing = Some(true);

    let mut single_quote = key_mapping(
        VK_OEM_7,
        ConfigKeyMappingTrigger::Down,
        ConfigKeyOutput::AlternateTextAfterComposition {
            first: "‘".into(),
            second: "’".into(),
        },
    );
    single_quote.key.when_composing = Some(false);

    let mut mappings = vec![
        shift,
        key_mapping(
            VK_SPACE,
            ConfigKeyMappingTrigger::Down,
            ConfigKeyOutput::Commit,
        ),
        key_mapping(
            VK_RETURN,
            ConfigKeyMappingTrigger::Down,
            ConfigKeyOutput::Commit,
        ),
        key_mapping(
            VK_LEFT,
            ConfigKeyMappingTrigger::Down,
            ConfigKeyOutput::MoveCursor { delta: -1 },
        ),
        key_mapping(
            VK_RIGHT,
            ConfigKeyMappingTrigger::Down,
            ConfigKeyOutput::MoveCursor { delta: 1 },
        ),
        shifted_enter,
        separator,
        single_quote,
    ];
    for (virtual_key, output) in [
        (VK_BACK, ConfigKeyOutput::Backspace),
        (VK_DELETE, ConfigKeyOutput::Delete),
        (VK_ESCAPE, ConfigKeyOutput::Cancel),
    ] {
        let mut mapping = key_mapping(virtual_key, ConfigKeyMappingTrigger::Down, output);
        mapping.key.when_composing = Some(true);
        mappings.push(mapping);
    }
    for ordinal in 1..=9 {
        let mut mapping = key_mapping(
            VK_0 + u16::from(ordinal),
            ConfigKeyMappingTrigger::Down,
            ConfigKeyOutput::SelectCandidateAt { ordinal },
        );
        mapping.key.when_composing = Some(true);
        mappings.push(mapping);
    }
    for virtual_key in [VK_0, VK_NUMPAD0, VK_NUMPAD8, VK_NUMPAD9] {
        let mut mapping = key_mapping(
            virtual_key,
            ConfigKeyMappingTrigger::Down,
            ConfigKeyOutput::Consume,
        );
        mapping.key.when_composing = Some(true);
        mappings.push(mapping);
    }
    for letter in b'a'..=b'z' {
        for (modifiers, unicode, when_composing) in [
            (0, Some(char::from(letter)), Some(false)),
            (0, None, Some(true)),
            (1, None, Some(true)),
        ] {
            let mut mapping = key_mapping(
                u16::from(letter.to_ascii_uppercase()),
                ConfigKeyMappingTrigger::Down,
                ConfigKeyOutput::InsertCode {
                    text: char::from(letter).to_string(),
                },
            );
            mapping.key.modifiers = ConfigKeyModifiers(modifiers);
            mapping.key.unicode = unicode;
            mapping.key.when_composing = when_composing;
            mappings.push(mapping);
        }
    }
    mappings
}

fn routed_session(mappings: Vec<ConfigKeyMapping>) -> EngineSession {
    let engine = Engine::with_dictionary(MemoryDictionary::new([DictionaryEntry::from_syllables(
        "是",
        ["shi"],
        100,
    )]));
    EngineSession::new(engine.new_session().unwrap(), mappings)
}

struct FixedModeProvider;

impl ModeProvider for FixedModeProvider {
    fn query(
        &self,
        query: &str,
        cancelled: &AtomicBool,
    ) -> Result<Vec<ModeCandidate>, YivacyError> {
        if cancelled.load(Ordering::Acquire) || query == "none" {
            return Ok(Vec::new());
        }
        Ok(vec![ModeCandidate {
            text: format!("测试结果:{query}"),
            annotation: Some("测试".to_owned()),
        }])
    }
}

fn extension_separator_mapping() -> ConfigKeyMapping {
    key_mapping(
        VK_OEM_5,
        ConfigKeyMappingTrigger::Down,
        ConfigKeyOutput::CommitTextAfterComposition {
            text: "、".to_owned(),
        },
    )
}

fn routed_extension_session() -> EngineSession {
    let mut registry = ModeRegistry::new();
    registry
        .register("time", Arc::new(FixedModeProvider))
        .unwrap();
    let resources = ExtensionResources::new(EmojiTable::default(), registry);
    let engine = Engine::with_dictionary(MemoryDictionary::new(std::iter::empty()))
        .with_extension_resources(Arc::new(resources), ExtensionConfig::default());
    let mut mappings = test_default_key_mappings();
    mappings.push(extension_separator_mapping());
    EngineSession::new(engine.new_session().unwrap(), mappings)
}

#[test]
fn extension_entry_is_synchronous_and_the_provider_result_is_selectable() {
    let mut session = routed_extension_session();
    session
        .handle(Action::InsertText("time".to_owned()))
        .unwrap();
    let context = routing_context();
    let separator = key_event(KeyEventPhase::Down, VK_OEM_5, Some('\\'), 0);

    assert!(!session.key_requires_candidates(separator, &context));
    let entry = session.route_key_event(separator, &context).unwrap();
    assert_eq!(entry.disposition, KeyDisposition::Consume);
    assert!(entry.candidates_changed);
    assert!(!entry.candidates_current);
    assert_eq!(entry.snapshot.unwrap().preedit, "time\\");
    assert_eq!(
        session.teardown_policy(),
        super::TeardownPolicy::CancelComposition
    );

    session.refresh_candidates().unwrap();
    assert_eq!(session.snapshot().candidates[0].text, "测试结果:");
    let selected = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_SPACE, Some(' '), 0),
            &context,
        )
        .unwrap();
    assert_eq!(
        selected.snapshot.unwrap().committed.unwrap().text,
        "测试结果:"
    );
}

#[test]
fn extension_query_edits_stay_after_the_separator_and_empty_backspace_exits() {
    let mut session = routed_extension_session();
    session
        .handle(Action::InsertText("time".to_owned()))
        .unwrap();
    let context = routing_context();
    session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_OEM_5, Some('\\'), 0),
            &context,
        )
        .unwrap();

    let inserted = session
        .route_key_event(key_event(KeyEventPhase::Down, VK_A, Some('a'), 0), &context)
        .unwrap();
    assert_eq!(inserted.snapshot.unwrap().preedit, "time\\a");
    session
        .route_key_event(key_event(KeyEventPhase::Down, VK_LEFT, None, 0), &context)
        .unwrap();
    let at_query_start = session.snapshot().clone();
    let backspace = session
        .route_key_event(key_event(KeyEventPhase::Down, VK_BACK, None, 0), &context)
        .unwrap();
    assert_eq!(backspace.snapshot.unwrap(), at_query_start);
    assert!(session.is_extension_mode());

    session
        .route_key_event(key_event(KeyEventPhase::Down, VK_RIGHT, None, 0), &context)
        .unwrap();
    session
        .route_key_event(key_event(KeyEventPhase::Down, VK_BACK, None, 0), &context)
        .unwrap();
    assert_eq!(session.snapshot().preedit, "time\\");
    session
        .route_key_event(key_event(KeyEventPhase::Down, VK_BACK, None, 0), &context)
        .unwrap();
    assert_eq!(session.snapshot().preedit, "time");
    assert!(session.snapshot().candidates.is_empty());
    assert_eq!(
        session.teardown_policy(),
        super::TeardownPolicy::CommitPreedit
    );
}

#[test]
fn extension_no_results_consume_confirmation_and_passthrough_cancels_preedit() {
    let mut session = routed_extension_session();
    session
        .handle(Action::InsertText("time".to_owned()))
        .unwrap();
    let context = routing_context();
    session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_OEM_5, Some('\\'), 0),
            &context,
        )
        .unwrap();
    for letter in "none".chars() {
        session
            .route_key_event(
                key_event(
                    KeyEventPhase::Down,
                    u16::from(letter.to_ascii_uppercase() as u8),
                    Some(letter),
                    0,
                ),
                &context,
            )
            .unwrap();
    }
    session.refresh_candidates().unwrap();
    assert!(session.snapshot().candidates.is_empty());

    let confirm = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_RETURN, Some('\r'), 0),
            &context,
        )
        .unwrap();
    assert_eq!(confirm.disposition, KeyDisposition::Consume);
    assert!(confirm.snapshot.is_none());
    assert!(session.is_extension_mode());

    let pass = session
        .route_key_event(key_event(KeyEventPhase::Down, VK_F1, None, 0), &context)
        .unwrap();
    assert_eq!(pass.disposition, KeyDisposition::PassThrough);
    assert_eq!(pass.snapshot.unwrap().preedit, "");
    assert!(!session.is_extension_mode());
}

#[test]
fn custom_separator_mapping_keeps_precedence_over_extension_entry() {
    let mut mappings = test_default_key_mappings();
    let mut custom = extension_separator_mapping();
    custom.output = ConfigKeyOutput::InsertCode {
        text: "!".to_owned(),
    };
    mappings.push(custom);
    let mut session = {
        let mut registry = ModeRegistry::new();
        registry
            .register("time", Arc::new(FixedModeProvider))
            .unwrap();
        let resources = ExtensionResources::new(EmojiTable::default(), registry);
        let engine = Engine::with_dictionary(MemoryDictionary::new(std::iter::empty()))
            .with_extension_resources(Arc::new(resources), ExtensionConfig::default());
        EngineSession::new(engine.new_session().unwrap(), mappings)
    };
    session
        .handle(Action::InsertText("time".to_owned()))
        .unwrap();
    let result = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_OEM_5, Some('\\'), 0),
            &routing_context(),
        )
        .unwrap();
    assert_eq!(result.snapshot.unwrap().preedit, "time!");
    assert!(!session.is_extension_mode());
}

#[test]
fn generated_candidate_is_skipped_by_default_but_commits_when_selected() {
    let dictionary =
        MemoryDictionary::new([DictionaryEntry::from_syllables("开心", ["kai", "xin"], 100)]);
    let table = EmojiTable::from_json(r#"[{"codes":["kaixin"],"emoji":"开心"}]"#, None).unwrap();
    let resources = ExtensionResources::new(table, ModeRegistry::new());
    let engine = Engine::with_dictionary(dictionary)
        .with_extension_resources(Arc::new(resources), ExtensionConfig::default());
    let mappings = test_default_key_mappings();
    let mut default_session = EngineSession::new(engine.new_session().unwrap(), mappings.clone());
    default_session
        .handle(Action::InsertText("kaixin".to_owned()))
        .unwrap();
    assert!(default_session
        .snapshot()
        .candidates
        .iter()
        .any(|candidate| candidate.source == CandidateSource::Generated));
    let implicit = default_session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_SPACE, Some(' '), 0),
            &routing_context(),
        )
        .unwrap();
    let implicit_snapshot = implicit
        .snapshot
        .expect("implicit confirmation updates the view");
    assert!(implicit_snapshot.committed.is_none());
    assert!(implicit_snapshot.preedit.starts_with("开心"));

    let mut explicit_session = EngineSession::new(engine.new_session().unwrap(), mappings);
    explicit_session
        .handle(Action::InsertText("kaixin".to_owned()))
        .unwrap();
    let generated_id = explicit_session
        .snapshot()
        .candidates
        .iter()
        .find(|candidate| candidate.source == CandidateSource::Generated)
        .unwrap()
        .id;
    let context = KeyRoutingContext {
        viewport: Some(KeyCandidateViewport {
            visible_ids: vec![generated_id],
            selected_id: Some(generated_id),
        }),
        ..routing_context()
    };
    let selected = explicit_session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_SPACE, Some(' '), 0),
            &context,
        )
        .unwrap();
    assert_eq!(selected.snapshot.unwrap().committed.unwrap().text, "开心");
}

#[test]
fn emoji_code_is_independent_of_chinese_dictionary_candidates() {
    let table = EmojiTable::from_json(
        r#"[{"codes":["kaixin"],"emoji":"😊","label":"开心"}]"#,
        None,
    )
    .unwrap();
    let resources = ExtensionResources::new(table, ModeRegistry::new());
    let engine = Engine::with_dictionary(MemoryDictionary::new(std::iter::empty()))
        .with_extension_resources(Arc::new(resources), ExtensionConfig::default());
    let mut session =
        EngineSession::new(engine.new_session().unwrap(), test_default_key_mappings());

    session
        .handle(Action::InsertText("kaixin".to_owned()))
        .unwrap();
    let (generated_id, generated_text) = session
        .snapshot()
        .candidates
        .iter()
        .find(|candidate| candidate.source == CandidateSource::Generated)
        .map(|candidate| (candidate.id, candidate.text.clone()))
        .expect("the custom code should produce an emoji without a Chinese dictionary row");
    assert_eq!(generated_text, "😊");

    let context = KeyRoutingContext {
        viewport: Some(KeyCandidateViewport {
            visible_ids: vec![generated_id],
            selected_id: Some(generated_id),
        }),
        ..routing_context()
    };
    let selected = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_SPACE, Some(' '), 0),
            &context,
        )
        .unwrap();
    assert_eq!(selected.snapshot.unwrap().committed.unwrap().text, "😊");
}

#[test]
fn implicit_confirmation_keeps_the_existing_partial_first_candidate_behavior() {
    let dictionary = MemoryDictionary::new([DictionaryEntry::from_syllables("书", ["shu"], 100)]);
    let mut session = EngineSession::new(
        Engine::with_dictionary(dictionary).new_session().unwrap(),
        test_default_key_mappings(),
    );
    session
        .handle(Action::InsertText("shuv".to_owned()))
        .unwrap();
    assert_eq!(session.snapshot().candidates[0].text, "书");
    assert_eq!(session.snapshot().candidates[0].consumed_code_len, 3);

    let decision = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_SPACE, Some(' '), 0),
            &routing_context(),
        )
        .unwrap();
    let snapshot = decision.snapshot.unwrap();
    assert!(snapshot.committed.is_none());
    assert_eq!(snapshot.preedit, "书v");
}

#[test]
fn mapped_separator_does_not_advance_single_quote_alternation() {
    let mut session = routed_session(test_default_key_mappings());
    let context = routing_context();
    let down = key_event(KeyEventPhase::Down, VK_OEM_7, Some('\''), 0);
    let up = key_event(KeyEventPhase::Up, VK_OEM_7, Some('\''), 0);
    let opening = session.route_key_event(down, &context).unwrap();
    assert_eq!(opening.snapshot.unwrap().committed.unwrap().text, "‘");
    session.route_key_event(up, &context).unwrap();

    session.edit(Action::InsertText("d".to_owned())).unwrap();
    let separator = session.route_key_event(down, &context).unwrap();
    let snapshot = separator.snapshot.unwrap();
    assert_eq!(snapshot.preedit, "d'");
    assert!(snapshot.committed.is_none());
    let released = session.route_key_event(up, &context).unwrap();
    assert_eq!(released.disposition, KeyDisposition::Consume);
    assert!(released.snapshot.is_none());
    session.handle(Action::Cancel).unwrap();

    let closing = session.route_key_event(down, &context).unwrap();
    assert_eq!(closing.snapshot.unwrap().committed.unwrap().text, "’");
}

#[test]
fn mapped_apostrophe_can_be_inserted_at_the_cursor_and_deleted() {
    let mut session = routed_session(test_default_key_mappings());
    session
        .handle(Action::InsertText("xian".to_owned()))
        .unwrap();
    let context = routing_context();
    for _ in 0..2 {
        session
            .route_key_event(key_event(KeyEventPhase::Down, VK_LEFT, None, 0), &context)
            .unwrap();
    }
    let inserted = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_OEM_7, Some('\''), 0),
            &context,
        )
        .unwrap();
    let snapshot = inserted.snapshot.unwrap();
    assert_eq!(snapshot.preedit, "xi'an");
    assert_eq!(snapshot.cursor_utf16, 3);
    assert!(snapshot.committed.is_none());
    let deleted = session
        .route_key_event(key_event(KeyEventPhase::Down, VK_BACK, None, 0), &context)
        .unwrap();
    let snapshot = deleted.snapshot.unwrap();
    assert_eq!(snapshot.preedit, "xian");
    assert_eq!(snapshot.cursor_utf16, 2);
    assert!(snapshot.committed.is_none());
}

fn routing_context() -> KeyRoutingContext {
    KeyRoutingContext {
        input_mode: ConfigInputMode::Chinese,
        viewport: None,
        navigation_pending: false,
    }
}

fn key_event(
    phase: KeyEventPhase,
    virtual_key: u16,
    unicode: Option<char>,
    modifiers: u16,
) -> KeyInputEvent {
    KeyInputEvent {
        phase,
        stroke: PhysicalKeyStroke {
            virtual_key,
            scan_code: 0,
            extended: false,
            repeat: false,
            caps_lock: false,
            unicode,
            modifiers,
        },
    }
}

fn arrow_key_mappings() -> Vec<ConfigKeyMapping> {
    let mapping =
        |virtual_key, output| key_mapping(virtual_key, ConfigKeyMappingTrigger::Down, output);
    vec![
        mapping(VK_LEFT, ConfigKeyOutput::MoveCursor { delta: -1 }),
        mapping(VK_RIGHT, ConfigKeyOutput::MoveCursor { delta: 1 }),
        mapping(
            VK_UP,
            ConfigKeyOutput::Navigate {
                nav: super::ConfigCandidateNav::Move { delta: -1 },
            },
        ),
        mapping(
            VK_DOWN,
            ConfigKeyOutput::Navigate {
                nav: super::ConfigCandidateNav::Move { delta: 1 },
            },
        ),
    ]
}

#[test]
fn enter_commit_is_selected_by_key_mapping_configuration() {
    for modifiers in [0, 1] {
        let mappings = test_default_key_mappings();
        let mut session = routed_session(mappings);
        for character in ['s', 'h', 'i'] {
            session
                .handle(Action::Key(KeyStroke::text(character)))
                .unwrap();
        }

        let decision = session
            .route_key_event(
                key_event(KeyEventPhase::Down, VK_RETURN, Some('\r'), modifiers),
                &routing_context(),
            )
            .unwrap();
        assert_eq!(decision.disposition, KeyDisposition::Consume);
        assert_eq!(decision.snapshot.unwrap().committed.unwrap().text, "是");
    }
}

#[test]
fn key_routed_enter_default_records_unchanged_selection_signal() {
    let sink = Arc::new(SignalRecordingSink::default());
    let engine = Engine::with_dictionary(MemoryDictionary::new([
        DictionaryEntry::from_syllables("你", ["ni"], 100),
        DictionaryEntry::from_syllables("尼", ["ni"], 90),
    ]))
    .with_learning_sink(Arc::clone(&sink));
    let mappings = test_default_key_mappings();
    let mut session = EngineSession::new(engine.new_session().unwrap(), mappings);
    for character in ['n', 'i'] {
        session
            .handle(Action::Key(KeyStroke::text(character)))
            .expect("input should be accepted");
    }

    let decision = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_RETURN, Some('\r'), 0),
            &routing_context(),
        )
        .expect("Enter should route");
    assert_eq!(decision.disposition, KeyDisposition::Consume);
    assert_eq!(decision.snapshot.unwrap().committed.unwrap().text, "你");

    let events = sink.0.lock().expect("signal sink lock should work");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].selection_signals.len(), 1);
    assert_eq!(events[0].selection_signals[0].rank, 1);
    assert!(!events[0].selection_signals[0].changed_default);
}

#[test]
fn configured_enter_without_composition_passes_through() {
    let mappings = test_default_key_mappings();
    let mut session = routed_session(mappings);
    let decision = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_RETURN, Some('\r'), 0),
            &routing_context(),
        )
        .unwrap();

    assert_eq!(decision.disposition, KeyDisposition::PassThrough);
    assert!(decision.snapshot.is_none());
}

#[test]
fn enter_without_a_configured_mapping_passes_through() {
    let mut session = routed_session(Vec::new());
    for character in ['s', 'h', 'i'] {
        session
            .handle(Action::Key(KeyStroke::text(character)))
            .unwrap();
    }

    let decision = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_RETURN, Some('\r'), 0),
            &routing_context(),
        )
        .unwrap();
    assert_eq!(decision.disposition, KeyDisposition::PassThrough);
    assert!(decision.snapshot.is_none());
    assert_eq!(session.snapshot().preedit, "shi");
}

#[test]
fn configured_space_commits_the_active_candidate() {
    let mappings = test_default_key_mappings();
    let mut session = routed_session(mappings);
    for character in ['s', 'h', 'i'] {
        session
            .handle(Action::Key(KeyStroke::text(character)))
            .unwrap();
    }

    let decision = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_SPACE, Some(' '), 0),
            &routing_context(),
        )
        .unwrap();
    assert_eq!(decision.disposition, KeyDisposition::Consume);
    assert_eq!(decision.snapshot.unwrap().committed.unwrap().text, "是");
}

#[test]
fn configured_space_without_composition_passes_through() {
    let mappings = test_default_key_mappings();
    let mut session = routed_session(mappings);
    let decision = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_SPACE, Some(' '), 0),
            &routing_context(),
        )
        .unwrap();

    assert_eq!(decision.disposition, KeyDisposition::PassThrough);
    assert!(decision.snapshot.is_none());
}

#[test]
fn mapped_left_and_right_move_the_preedit_cursor_while_up_and_down_navigate_candidates() {
    let mut session = routed_session(arrow_key_mappings());
    for character in ['s', 'h', 'i'] {
        session
            .handle(Action::Key(KeyStroke::text(character)))
            .unwrap();
    }
    let context = routing_context();

    let left = session
        .route_key_event(key_event(KeyEventPhase::Down, VK_LEFT, None, 0), &context)
        .unwrap();
    assert_eq!(left.disposition, KeyDisposition::Consume);
    assert_eq!(left.snapshot.unwrap().cursor_utf16, 2);
    assert_eq!(session.snapshot().cursor_utf16, 2);
    let left_up = session
        .route_key_event(key_event(KeyEventPhase::Up, VK_LEFT, None, 0), &context)
        .unwrap();
    assert_eq!(left_up.disposition, KeyDisposition::Consume);

    let right = session
        .route_key_event(key_event(KeyEventPhase::Down, VK_RIGHT, None, 0), &context)
        .unwrap();
    assert_eq!(right.disposition, KeyDisposition::Consume);
    assert_eq!(right.snapshot.unwrap().cursor_utf16, 3);

    for _ in 0..4 {
        session
            .route_key_event(key_event(KeyEventPhase::Down, VK_LEFT, None, 0), &context)
            .unwrap();
    }
    assert_eq!(session.snapshot().cursor_utf16, 0);

    for (virtual_key, delta) in [(VK_UP, -1), (VK_DOWN, 1)] {
        let decision = session
            .route_key_event(
                key_event(KeyEventPhase::Down, virtual_key, None, 0),
                &context,
            )
            .unwrap();
        assert_eq!(decision.disposition, KeyDisposition::Consume);
        assert_eq!(decision.snapshot, None);
        assert_eq!(
            decision.effect,
            Some(KeyEffect::Navigate {
                nav: super::ConfigCandidateNav::Move { delta },
            })
        );
    }
}

#[test]
fn mapped_cursor_move_does_not_rank_when_the_candidate_snapshot_is_stale() {
    let mut session = routed_session(arrow_key_mappings());
    session.handle(Action::InsertText("shi".into())).unwrap();
    session.edit(Action::InsertText("a".into())).unwrap();
    let stale_candidates = session.snapshot().candidates.clone();
    assert!(!session.candidates_current());

    let left = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_LEFT, None, 0),
            &routing_context(),
        )
        .unwrap();
    assert_eq!(left.disposition, KeyDisposition::Consume);
    assert!(!left.candidates_current);
    let snapshot = left.snapshot.expect("cursor move should publish the view");
    assert_eq!(snapshot.preedit, "shia");
    assert_eq!(snapshot.cursor_utf16, 3);
    assert_eq!(snapshot.candidates, stale_candidates);
}

#[test]
fn mapped_arrow_keys_pass_through_outside_chinese_composition_and_with_modifiers() {
    let mut session = routed_session(arrow_key_mappings());
    let context = routing_context();
    for virtual_key in [VK_LEFT, VK_RIGHT, VK_UP, VK_DOWN] {
        let decision = session
            .route_key_event(
                key_event(KeyEventPhase::Down, virtual_key, None, 0),
                &context,
            )
            .unwrap();
        assert_eq!(decision.disposition, KeyDisposition::PassThrough);
    }

    for character in ['s', 'h', 'i'] {
        session
            .handle(Action::Key(KeyStroke::text(character)))
            .unwrap();
    }
    let shifted_left = session
        .route_key_event(key_event(KeyEventPhase::Down, VK_LEFT, None, 1), &context)
        .unwrap();
    assert_eq!(shifted_left.disposition, KeyDisposition::PassThrough);

    let mut english = context;
    english.input_mode = ConfigInputMode::English;
    let right_in_english = session
        .route_key_event(key_event(KeyEventPhase::Down, VK_RIGHT, None, 0), &english)
        .unwrap();
    assert_eq!(right_in_english.disposition, KeyDisposition::PassThrough);
}

#[test]
fn dynamic_learning_evaluation_covers_selection_curve_holdout_and_restart_decay() {
    let db_path = learning_database_path("learning-eval");
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("你", ["ni"], 100),
        DictionaryEntry::from_syllables("我", ["ni"], 100),
        DictionaryEntry::from_syllables("好", ["hao"], 100),
        DictionaryEntry::from_syllables("号", ["hao"], 100),
        DictionaryEntry::from_syllables("吃", ["chi"], 1_000),
        DictionaryEntry::from_syllables("持", ["chi"], 1),
    ]);
    let learning = LearningSinkAdapter::new(
        LearningStore::open(&db_path).expect("learning evaluation store should open"),
    );
    let engine = Engine::with_dictionary(dictionary.clone())
        .with_max_correction_edits(0)
        .with_learning_sink(learning.clone())
        .with_extension_config(ExtensionConfig {
            emoji_enabled: false,
            ..ExtensionConfig::default()
        });
    let query = |engine: &Engine, code: &str| {
        let mut session = engine.new_session().expect("session should create");
        session
            .handle(Action::InsertText(code.to_owned()))
            .expect("evaluation input should be accepted");
        session.snapshot().candidates.clone()
    };
    let score = |engine: &Engine, code: &str, text: &str| {
        query(engine, code)
            .into_iter()
            .find(|candidate| candidate.text == text)
            .expect("evaluation candidate should be present")
            .score_q16
    };
    let baseline = query(&engine, "ni");
    assert_eq!(baseline.len(), 2);
    let default_word = baseline[0].text.clone();
    let active_word = baseline[1].text.clone();
    let initial_default_score = score(&engine, "ni", &default_word);
    let initial_active_score = score(&engine, "ni", &active_word);
    let held_out_scores: Vec<_> = query(&engine, "hao")
        .iter()
        .map(|candidate| (candidate.text.clone(), candidate.score_q16))
        .collect();

    let commit_default = |engine: &Engine, code: &str| {
        let mut session = engine.new_session().expect("session should create");
        session
            .handle(Action::InsertText(code.to_owned()))
            .expect("training input should be accepted");
        session
            .handle(Action::Commit)
            .expect("default choice should commit")
            .committed
            .expect("default choice should produce a commit")
            .text
    };
    assert_eq!(commit_default(&engine, "ni"), default_word);
    learning.flush().expect("default event should persist");
    let default_gain = score(&engine, "ni", &default_word) - initial_default_score;
    assert!(default_gain > 0, "default commit should raise its word");

    let mut active_session = engine.new_session().expect("session should create");
    active_session
        .handle(Action::InsertText("ni".to_owned()))
        .expect("active-selection input should be accepted");
    let active_candidate_id = active_session
        .snapshot()
        .candidates
        .iter()
        .find(|candidate| candidate.text == active_word)
        .expect("the alternative should remain selectable")
        .id;
    assert_eq!(
        active_session
            .commit_candidate(active_candidate_id)
            .expect("active choice should commit")
            .committed
            .expect("active choice should produce a commit")
            .text,
        active_word
    );
    learning
        .flush()
        .expect("active-selection event should persist");
    let active_gain = score(&engine, "ni", &active_word) - initial_active_score;
    assert!(
        active_gain > default_gain,
        "changing the default should have the stronger first observation"
    );
    assert_eq!(query(&engine, "ni")[0].text, active_word);

    let chi_baseline = query(&engine, "chi");
    assert_eq!(chi_baseline[0].text, "吃");
    let low_frequency_alternative = chi_baseline
        .iter()
        .find(|candidate| candidate.text == "持")
        .expect("low-frequency homophone should be selectable");
    let low_frequency_initial_score = low_frequency_alternative.score_q16;
    let mut misselection_session = engine.new_session().expect("session should create");
    misselection_session
        .handle(Action::InsertText("chi".to_owned()))
        .expect("misselection input should be accepted");
    let low_frequency_alternative_id = misselection_session
        .snapshot()
        .candidates
        .iter()
        .find(|candidate| candidate.text == "持")
        .expect("low-frequency homophone should be selectable in the commit session")
        .id;
    assert_eq!(
        misselection_session
            .commit_candidate(low_frequency_alternative_id)
            .expect("alternative should commit")
            .committed
            .expect("alternative should produce a commit")
            .text,
        "持"
    );
    learning.flush().expect("misselection should persist");
    let chi_after_misselection = query(&engine, "chi");
    assert_eq!(chi_after_misselection[0].text, "吃");
    assert!(
        chi_after_misselection
            .iter()
            .find(|candidate| candidate.text == "持")
            .expect("learned homophone should remain available")
            .score_q16
            > low_frequency_initial_score
    );
    assert_eq!(
        query(&engine, "hao")
            .iter()
            .map(|candidate| (candidate.text.clone(), candidate.score_q16))
            .collect::<Vec<_>>(),
        held_out_scores,
        "one wrong homophone choice should leave the untrained hao holdout unchanged"
    );

    let after_one_active = score(&engine, "ni", &active_word);
    assert_eq!(commit_default(&engine, "ni"), active_word);
    learning.flush().expect("repeat event should persist");
    let after_two_observations = score(&engine, "ni", &active_word);
    assert_eq!(commit_default(&engine, "ni"), active_word);
    learning.flush().expect("second repeat should persist");
    let after_three_observations = score(&engine, "ni", &active_word);
    let second_increment = after_two_observations - after_one_active;
    let third_increment = after_three_observations - after_two_observations;
    assert!(second_increment > 0 && third_increment > 0);
    assert!(
        second_increment > third_increment,
        "log preference increments should diminish as the same choice repeats"
    );

    assert_eq!(
        query(&engine, "hao")
            .iter()
            .map(|candidate| (candidate.text.clone(), candidate.score_q16))
            .collect::<Vec<_>>(),
        held_out_scores,
        "the untouched hao holdout should keep its baseline scores"
    );

    let noise_event = LearningEvent {
        code: "xi".to_owned(),
        text: "西".to_owned(),
        source: CandidateSource::Dictionary,
        token_path: vec![LearningToken {
            code: "xi".to_owned(),
            text: "西".to_owned(),
            reading: vec!["xi".to_owned()],
        }],
        selection_signals: vec![LearningSelectionSignal {
            rank: 1,
            changed_default: false,
        }],
        permanent: false,
    };
    let before_decay_default = score(&engine, "ni", &default_word);
    for _ in 0..1_440 {
        assert!(
            learning.record(noise_event.clone()),
            "noise event should queue"
        );
    }
    learning.flush().expect("decay events should persist");
    let decayed_default = score(&engine, "ni", &default_word);
    assert!(
        decayed_default < before_decay_default,
        "later events should decay the older word preference"
    );
    let decayed_candidates = query(&engine, "ni");

    drop(active_session);
    drop(misselection_session);
    drop(engine);
    drop(learning);
    let reopened = LearningSinkAdapter::new(
        LearningStore::open(&db_path).expect("persisted learning store should reopen"),
    );
    let restarted_engine = Engine::with_dictionary(dictionary)
        .with_max_correction_edits(0)
        .with_learning_sink(reopened.clone())
        .with_extension_config(ExtensionConfig {
            emoji_enabled: false,
            ..ExtensionConfig::default()
        });
    assert_eq!(query(&restarted_engine, "ni"), decayed_candidates);

    drop(restarted_engine);
    drop(reopened);
    std::fs::remove_file(&db_path).expect("learning evaluation database should be closed");
    let _ = std::fs::remove_file(db_path.with_extension("db-wal"));
    let _ = std::fs::remove_file(db_path.with_extension("db-shm"));
}

#[test]
fn configured_input_limit_and_candidate_budget_are_not_capped_by_old_defaults() {
    let dictionary = MemoryDictionary::new((0..40).map(|index| {
        DictionaryEntry::from_syllables(
            format!("{}词", char::from_u32(0x4e00 + index).unwrap()),
            ["ni"],
            100,
        )
    }));
    let mut parameters = super::EngineParameters::default();
    parameters.pinyin.max_correction_edits = 0;
    parameters.pinyin.max_code_length = 128;
    parameters.decoder.max_word_candidates = 40;
    let engine = Engine::from_parameters(dictionary.clone(), parameters).unwrap();
    let mut session = engine.new_session().unwrap();
    let result = session.handle(Action::InsertText("ni".into())).unwrap();
    assert_eq!(result.snapshot.candidates.len(), 40);
    session.handle(Action::Reset).unwrap();
    session.handle(Action::InsertText("a".repeat(65))).unwrap();
    let mut defaults = Engine::with_dictionary(dictionary).new_session().unwrap();
    assert_eq!(
        defaults
            .handle(Action::InsertText("a".repeat(65)))
            .unwrap_err()
            .code(),
        ErrorCode::InputTooLong
    );
}

#[test]
fn runtime_spelling_rules_are_isolated_from_other_engines_and_the_pack() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("你好", ["ni", "hao"], 100),
        DictionaryEntry::from_syllables("书", ["shu"], 100),
    ]);
    let image = dictionary.to_image_bytes().to_vec();
    let defaults = Engine::with_dictionary(dictionary.clone());
    let mut parameters = super::EngineParameters::default();
    parameters.pinyin.abbreviations.clear();
    parameters.pinyin.keyboard_rows.clear();
    parameters.pinyin.final_spelling_derivations.clear();
    parameters.pinyin.initial_spelling_derivations.clear();
    parameters.pinyin.missing_vowel_derivations.clear();
    let configured = Engine::from_parameters(dictionary.clone(), parameters).unwrap();
    for (code, expected) in [("nh", "你好"), ("sju", "书")] {
        let original = defaults
            .new_session()
            .unwrap()
            .handle(Action::InsertText(code.into()))
            .unwrap();
        let changed = configured
            .new_session()
            .unwrap()
            .handle(Action::InsertText(code.into()))
            .unwrap();
        assert!(
            original
                .snapshot
                .candidates
                .iter()
                .any(|row| row.text == expected),
            "{code}"
        );
        assert!(
            !changed
                .snapshot
                .candidates
                .iter()
                .any(|row| row.text == expected),
            "{code}"
        );
    }
    assert_eq!(dictionary.to_image_bytes(), image);
}

#[test]
fn configured_score_scale_changes_ranking_scores_and_disabled_caches_preserve_results() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("甲乙", ["ni", "hao"], 100),
        DictionaryEntry::from_syllables("丙丁", ["ni", "hao"], 1),
    ]);
    let run = |parameters| {
        Engine::from_parameters(dictionary.clone(), parameters)
            .unwrap()
            .new_session()
            .unwrap()
            .handle(Action::InsertText("nihao".into()))
            .unwrap()
            .snapshot
            .candidates
    };
    let defaults = super::EngineParameters::default();
    let original = run(defaults.clone());
    let mut uncached = defaults.clone();
    uncached.cache.max_beam_ranks = 0;
    uncached.cache.max_user_bucket_rows = 0;
    uncached.cache.max_beam_user_scores = 0;
    uncached.cache.max_correction_scores = 0;
    assert_eq!(run(uncached), original);
    let mut scaled = defaults;
    scaled.ranking.q16_score_unit *= 2;
    let changed = run(scaled);
    assert_eq!(
        changed.iter().map(|row| &row.text).collect::<Vec<_>>(),
        original.iter().map(|row| &row.text).collect::<Vec<_>>()
    );
    assert_ne!(changed[0].score_q16, original[0].score_q16);
}
