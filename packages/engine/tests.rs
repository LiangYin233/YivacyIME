use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use yivacy_dict::{DictionaryEntry, MemoryDictionary};
use yivacy_types::key_codes::*;

use super::{
    Action, CandidateSource, ConfigInputMode, ConfigKeyMapping, ConfigKeyMappingTrigger,
    ConfigKeyModifiers, ConfigKeyOutput, ConfigKeyPattern, EmojiTable, Engine, ErrorCode,
    ExtensionConfig, ExtensionResources, KeyCandidateViewport, KeyDisposition, KeyEffect,
    KeyEventPhase, KeyInputEvent, KeyRouteContinuation, KeyRouteOutcome, KeyRoutingContext,
    KeyRoutingDecision, KeyStroke, LearningEvent, LearningSelectionSignal, LearningSink,
    LearningStore, LearningToken, LocalDateTime, ModeCandidate, ModeProvider, ModeRegistry,
    Session, TimeModeProvider, UserDictionaryLayer, YivacyError,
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

fn remove_learning_db(path: &std::path::Path) {
    let _ = std::fs::remove_file(path);
    let _ = std::fs::remove_file(path.with_extension("db-wal"));
    let _ = std::fs::remove_file(path.with_extension("db-shm"));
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
    let learning = Arc::new(store);
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("你", ["ni"], 100),
        DictionaryEntry::from_syllables("我", ["ni"], 100),
        DictionaryEntry::from_syllables("好", ["hao"], 100),
        DictionaryEntry::from_syllables("们", ["hao"], 100),
    ]);
    let engine = Engine::with_dictionary(dictionary).with_learning_sink(learning.clone());
    let mut session = engine.new_session();
    for key in "nihao".chars() {
        session
            .handle(Action::Key(KeyStroke::text(key)))
            .expect("input key should be accepted");
    }

    assert_eq!(session.snapshot().candidates[0].text, "我们");

    drop(session);
    drop(engine);
    drop(learning);
    remove_learning_db(&db_path);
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
    let learning = Arc::new(store);
    let engine = Engine::with_dictionary(MemoryDictionary::new(std::iter::empty()))
        .with_learning_sink(learning.clone());
    let mut session = engine.new_session();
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
    remove_learning_db(&db_path);
}

#[test]
fn long_decoded_paths_keep_complete_readings_after_restart() {
    for token_count in [32, 33, 64] {
        let db_path = learning_database_path("long-path");
        let dictionary =
            || MemoryDictionary::new([DictionaryEntry::from_syllables("啊", ["a"], 100)]);
        let code = "a".repeat(token_count);
        let text = "啊".repeat(token_count);
        let learning = Arc::new(LearningStore::open(&db_path).unwrap());
        let engine = Engine::with_dictionary(dictionary()).with_learning_sink(learning.clone());
        let mut session = engine.new_session();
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
        let page = store
            .dictionary_page(UserDictionaryLayer::Frequency, 0, 16)
            .unwrap();
        assert_eq!(
            page.entries
                .iter()
                .find(|entry| entry.code == code && entry.text == text)
                .map(|entry| entry.frequency),
            Some(Some(1))
        );
        assert!(page
            .entries
            .iter()
            .all(|entry| entry.code != shorter_code || entry.text != text));
        let engine = Engine::with_dictionary(dictionary()).with_learning_sink(Arc::new(store));
        let mut session = engine.new_session();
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
        remove_learning_db(&db_path);
    }
}

#[test]
fn configured_shift_mapping_toggles_mode_on_release() {
    let mappings = fixture_key_mappings();
    let mut session = routed_session(mappings);
    let context = routing_context();
    let down = session
        .route_decision(key_event(KeyEventPhase::Down, VK_SHIFT, None, 1), &context)
        .unwrap();
    assert_eq!(down.disposition, KeyDisposition::PassThrough);
    assert_eq!(down.effect, None);

    let up = session
        .route_decision(key_event(KeyEventPhase::Up, VK_SHIFT, None, 0), &context)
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
        let mut mapping = fixture_key_mappings().remove(0);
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
            let decision = session.route_decision(event, &context).unwrap();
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
        .route_decision(key_event(KeyEventPhase::Down, VK_F1, None, 0), &context)
        .unwrap();
    assert_eq!(down.disposition, KeyDisposition::PassThrough);
    assert_eq!(down.effect, None);

    let up = session
        .route_decision(key_event(KeyEventPhase::Up, VK_F1, None, 0), &context)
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
        .route_decision(key_event(KeyEventPhase::Down, VK_F1, None, 0), &context)
        .unwrap();
    assert_eq!(held.disposition, KeyDisposition::PassThrough);

    let down = session
        .route_decision(key_event(KeyEventPhase::Down, VK_SHIFT, None, 1), &context)
        .unwrap();
    assert_eq!(down.disposition, KeyDisposition::PassThrough);
    assert_eq!(down.effect, None);

    let up = session
        .route_decision(key_event(KeyEventPhase::Up, VK_SHIFT, None, 0), &context)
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
    let KeyRouteOutcome::Decision(down_decision) = session.route_key_event(down, &context).unwrap()
    else {
        panic!("tap key-down should pass through synchronously");
    };
    assert_eq!(
        down_decision,
        KeyRoutingDecision {
            disposition: KeyDisposition::PassThrough,
            effect: None,
            snapshot: None,
            candidates_current: false,
            candidates_changed: false,
        }
    );

    let up = key_event(KeyEventPhase::Up, VK_F1, None, 0);
    assert!(matches!(
        session.route_key_event(up, &context).unwrap(),
        KeyRouteOutcome::PendingQuery { .. }
    ));
    assert!(matches!(
        session.route_key_event(up, &context).unwrap(),
        KeyRouteOutcome::PendingQuery { .. }
    ));
    session.refresh_candidates().unwrap();

    let KeyRouteOutcome::Decision(committed) = session.route_key_event(up, &context).unwrap()
    else {
        panic!("refreshed tap key-up should commit");
    };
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
                .route_decision(key_event(KeyEventPhase::Down, VK_F1, None, 0), &context)
                .unwrap();
            assert_eq!(down.disposition, KeyDisposition::Consume);
            assert!(down.snapshot.is_none());
            assert_eq!(session.snapshot(), &before);

            let up = session
                .route_decision(key_event(KeyEventPhase::Up, VK_F1, None, 0), &context)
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
                .route_decision(key_event(KeyEventPhase::Down, VK_F1, None, 0), &context)
                .unwrap();
            assert_eq!(down.disposition, KeyDisposition::PassThrough);
            let up = session
                .route_decision(key_event(KeyEventPhase::Up, VK_F1, None, 0), &context)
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
    let mut session = engine.new_session_with_key_mappings(vec![mapping]);
    session.handle(Action::InsertText("shi".into())).unwrap();

    let pending_context = KeyRoutingContext {
        navigation_pending: true,
        ..routing_context()
    };
    let down = session
        .route_decision(
            key_event(KeyEventPhase::Down, VK_F1, None, 0),
            &pending_context,
        )
        .unwrap();
    assert_eq!(down.disposition, KeyDisposition::Consume);

    let selected = session.snapshot().candidates[1].id;
    let acknowledged_context = viewport_context(vec![selected], Some(selected));
    let up = session
        .route_decision(
            key_event(KeyEventPhase::Up, VK_F1, None, 0),
            &acknowledged_context,
        )
        .unwrap();
    assert_eq!(up.disposition, KeyDisposition::Consume);
    assert_eq!(up.snapshot.unwrap().committed.unwrap().text, "时");
}

#[test]
fn shifted_symbol_mapping_commits_and_does_not_toggle_mode() {
    let mapping = symbol_mapping(
        ConfigKeyModifiers(1),
        ConfigKeyOutput::CommitTextAfterComposition {
            text: "《".to_owned(),
        },
    );
    let mut session = routed_session(vec![mapping]);
    for character in ['s', 'h', 'i'] {
        session
            .handle(Action::Key(KeyStroke::text(character)))
            .unwrap();
    }
    let context = routing_context();

    session
        .route_decision(key_event(KeyEventPhase::Down, VK_SHIFT, None, 1), &context)
        .unwrap();
    let symbol = session
        .route_decision(
            key_event(KeyEventPhase::Down, VK_OEM_COMMA, Some(','), 1),
            &context,
        )
        .unwrap();
    assert_eq!(symbol.disposition, KeyDisposition::Consume);
    assert_eq!(symbol.snapshot.unwrap().committed.unwrap().text, "是《");

    let symbol_up = session
        .route_decision(
            key_event(KeyEventPhase::Up, VK_OEM_COMMA, Some(','), 1),
            &context,
        )
        .unwrap();
    assert_eq!(symbol_up.disposition, KeyDisposition::Consume);
    let shift_up = session
        .route_decision(key_event(KeyEventPhase::Up, VK_SHIFT, None, 0), &context)
        .unwrap();
    assert_eq!(shift_up.effect, None);
}

#[test]
fn standalone_symbol_does_not_enter_frequency_learning() {
    let db_path = learning_database_path("symbol");
    let learning = Arc::new(LearningStore::open(&db_path).expect("learning store should open"));
    let mapping = symbol_mapping(
        ConfigKeyModifiers(0),
        ConfigKeyOutput::CommitTextAfterComposition {
            text: "，".to_owned(),
        },
    );
    let engine = Engine::with_dictionary(MemoryDictionary::new([DictionaryEntry::from_syllables(
        "是",
        ["shi"],
        100,
    )]))
    .with_learning_sink(learning.clone());
    let mut session = engine.new_session_with_key_mappings(vec![mapping]);
    let context = routing_context();

    let symbol = session
        .route_decision(
            key_event(KeyEventPhase::Down, VK_OEM_COMMA, Some(','), 0),
            &context,
        )
        .expect("standalone symbol should route");
    assert_eq!(symbol.snapshot.unwrap().committed.unwrap().text, "，");
    assert_eq!(learning.stats().accepted, 0);

    for character in "shi".chars() {
        session
            .handle(Action::Key(KeyStroke::text(character)))
            .expect("composition key should be accepted");
    }
    let committed = session
        .route_decision(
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
    remove_learning_db(&db_path);
}

#[test]
fn mapped_punctuation_obeys_commit_limit_and_only_learns_dictionary_text() {
    let word = "😀".repeat(256);
    let mapped_text = "😃".repeat(256);
    let learning = Arc::new(SignalRecordingSink::default());
    let engine = Engine::with_dictionary(MemoryDictionary::new([DictionaryEntry::from_syllables(
        word.clone(),
        ["ni"],
        100,
    )]))
    .with_learning_sink(learning.clone());
    let mut session = engine.new_session_with_key_mappings(vec![key_mapping(
        VK_OEM_COMMA,
        ConfigKeyMappingTrigger::Down,
        ConfigKeyOutput::CommitTextAfterComposition {
            text: mapped_text.clone(),
        },
    )]);
    session.handle(Action::InsertText("ni".to_owned())).unwrap();
    let selected_id = session
        .snapshot()
        .candidates
        .iter()
        .find(|candidate| candidate.text == word)
        .expect("the complete word should be selectable")
        .id;
    let context = viewport_context(vec![selected_id], Some(selected_id));
    let result = session.route_decision(
        key_event(KeyEventPhase::Down, VK_OEM_COMMA, Some(','), 0),
        &context,
    );
    let committed = result.unwrap().snapshot.unwrap().committed.unwrap();
    assert_eq!(committed.text, format!("{word}{mapped_text}"));
    assert_eq!(committed.text.encode_utf16().count(), 1024);
    let events = learning.0.lock().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].code, "ni");
    assert_eq!(events[0].text, word);
}

fn deferred_mapped_commit(
    mapped_text: &str,
) -> (
    Session,
    Arc<SignalRecordingSink>,
    String,
    String,
    super::CandidateQuery,
    KeyRouteContinuation,
) {
    let prefix = "你".repeat(253);
    let suffix = "😀".repeat(256);
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables(prefix.clone(), ["ni"], 100),
        DictionaryEntry::from_syllables(suffix.clone(), ["hao"], 90),
    ]);
    let learning = Arc::new(SignalRecordingSink::default());
    let engine = Engine::with_dictionary(dictionary).with_learning_sink(learning.clone());
    let mut session = engine.new_session_with_key_mappings(vec![key_mapping(
        VK_OEM_COMMA,
        ConfigKeyMappingTrigger::Down,
        ConfigKeyOutput::CommitTextAfterComposition {
            text: mapped_text.to_owned(),
        },
    )]);
    session
        .handle(Action::InsertText("nihao".to_owned()))
        .unwrap();
    let partial = session
        .snapshot()
        .candidates
        .iter()
        .find(|candidate| candidate.text == prefix && candidate.consumed_code_len == 2)
        .expect("the first word should be selectable");
    let context = viewport_context(vec![partial.id], Some(partial.id));
    let KeyRouteOutcome::PendingQuery {
        query,
        continuation,
    } = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_OEM_COMMA, Some(','), 0),
            &context,
        )
        .unwrap()
    else {
        panic!("partial selection before punctuation should yield pending suffix query");
    };
    assert!(!session.candidates_current());
    assert_eq!(session.snapshot().preedit.encode_utf16().count(), 256);
    (session, learning, prefix, suffix, query, continuation)
}

#[test]
fn deferred_mapped_punctuation_obeys_commit_limit_and_learning_boundary() {
    for (mapped_text, expected_commit_length) in [
        (format!("{}，", "😃".repeat(129)), 1024),
        ("😃".repeat(130), 1025),
    ] {
        let (mut session, learning, prefix, suffix, query, continuation) =
            deferred_mapped_commit(&mapped_text);
        let result = std::thread::spawn(move || query.run().unwrap())
            .join()
            .unwrap();
        let before_completion = session.snapshot().clone();

        let KeyRouteOutcome::Decision(decision) =
            session.resume_key_route(result, continuation).unwrap()
        else {
            panic!("completed suffix query should yield a final key routing decision");
        };
        if expected_commit_length == 1024 {
            let committed = decision.snapshot.unwrap().committed.unwrap();
            assert_eq!(committed.text, format!("{prefix}{suffix}{mapped_text}"));
            assert_eq!(
                committed.text.encode_utf16().count(),
                expected_commit_length
            );
            let events = learning.0.lock().unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].code, "nihao");
            assert_eq!(events[0].text, format!("{prefix}{suffix}"));
        } else {
            let snapshot = decision.snapshot.expect("partial view should survive");
            assert_eq!(snapshot, before_completion);
            assert!(snapshot.committed.is_none());
            assert_eq!(session.snapshot(), &before_completion);
            assert!(!session.candidates_current());
            assert!(session.snapshot().committed.is_none());

            let before_key_up = session.snapshot().clone();
            let released = session
                .route_decision(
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
            assert_eq!(committed.text.encode_utf16().count(), 765);
            let events = learning.0.lock().unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].code, "nihao");
            assert_eq!(events[0].text, format!("{prefix}{suffix}"));
        }
    }
}

#[test]
fn stale_candidate_query_does_not_apply_post_commit() {
    let (mut session, _, prefix, suffix, query, continuation) = deferred_mapped_commit("，");
    let result = std::thread::spawn(move || query.run().unwrap())
        .join()
        .unwrap();
    session.handle(Action::Backspace).unwrap();
    let before_completion = session.snapshot().clone();

    let KeyRouteOutcome::Decision(decision) =
        session.resume_key_route(result, continuation).unwrap()
    else {
        panic!("stale suffix query should settle synchronously");
    };
    assert_eq!(decision.snapshot.as_ref(), Some(&before_completion));
    assert!(!decision.candidates_changed);
    assert_eq!(session.snapshot(), &before_completion);
    let committed = session.handle(Action::Commit).unwrap().committed.unwrap();
    assert_eq!(committed.text, format!("{prefix}{suffix}"));
}

#[test]
fn punctuation_commits_the_remaining_composition_after_partial_selection() {
    let mapping = symbol_mapping(
        ConfigKeyModifiers(0),
        ConfigKeyOutput::CommitTextAfterComposition {
            text: "，".to_owned(),
        },
    );
    let engine = Engine::with_dictionary(MemoryDictionary::new([
        DictionaryEntry::from_syllables("你", ["ni"], 100),
        DictionaryEntry::from_syllables("好吗", ["hao", "ma"], 90),
    ]));
    let mut session = engine.new_session_with_key_mappings(vec![mapping]);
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
    let context = viewport_context(vec![partial.id], Some(partial.id));

    let KeyRouteOutcome::PendingQuery {
        query,
        continuation,
    } = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_OEM_COMMA, Some(','), 0),
            &context,
        )
        .unwrap()
    else {
        panic!("partial selection before punctuation should defer suffix commit");
    };
    assert!(!session.candidates_current());
    assert!(session.snapshot().committed.is_none());
    let result = std::thread::spawn(move || query.run().unwrap())
        .join()
        .unwrap();
    let KeyRouteOutcome::Decision(decision) =
        session.resume_key_route(result, continuation).unwrap()
    else {
        panic!("resumed suffix query should produce final decision");
    };
    let committed = decision.snapshot.unwrap().committed.unwrap();
    assert_eq!(committed.text, "你好吗，");
}

#[test]
fn async_key_routing_chains_pending_candidates_into_commit_suffix_via_single_api() {
    let mapping = symbol_mapping(
        ConfigKeyModifiers(0),
        ConfigKeyOutput::CommitTextAfterComposition {
            text: "，".to_owned(),
        },
    );
    let engine = Engine::with_dictionary(MemoryDictionary::new([DictionaryEntry::from_syllables(
        "我们",
        ["wo", "men"],
        100,
    )]));
    let mut session = engine.new_session_with_key_mappings(vec![mapping]);
    for ch in "womenni".chars() {
        session.edit(Action::Key(KeyStroke::text(ch))).unwrap();
    }
    assert!(!session.candidates_current());

    let KeyRouteOutcome::PendingQuery {
        query,
        continuation,
    } = session
        .route_key_event(
            key_event(KeyEventPhase::Down, VK_OEM_COMMA, Some(','), 0),
            &routing_context(),
        )
        .unwrap()
    else {
        panic!("stale candidates should pause key routing");
    };

    let result = std::thread::spawn(move || query.run().unwrap())
        .join()
        .unwrap();
    let KeyRouteOutcome::PendingQuery {
        query: suffix_query,
        continuation: suffix_continuation,
    } = session.resume_key_route(result, continuation).unwrap()
    else {
        panic!("partial selection on replay should chain into suffix commit query");
    };

    let suffix_result = std::thread::spawn(move || suffix_query.run().unwrap())
        .join()
        .unwrap();
    let KeyRouteOutcome::Decision(decision) = session
        .resume_key_route(suffix_result, suffix_continuation)
        .unwrap()
    else {
        panic!("suffix query should settle into final decision");
    };
    assert_eq!(decision.disposition, KeyDisposition::Consume);
    assert_eq!(
        decision.snapshot.unwrap().committed.unwrap().text,
        "我们ni，"
    );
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
                    .route_decision(key_event(phase, virtual_key, None, 0), &context)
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
    let mut session = routed_session(fixture_key_mappings());
    let context = routing_context();
    let down = session
        .route_decision(key_event(KeyEventPhase::Down, VK_A, Some('a'), 0), &context)
        .unwrap();
    assert_eq!(down.disposition, KeyDisposition::Consume);

    let up = session
        .route_decision(key_event(KeyEventPhase::Up, VK_A, Some('a'), 0), &context)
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
            let mut session = routed_session(fixture_key_mappings());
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
                    let decision = session.route_decision(event, &context).unwrap();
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
    let digits = (b'1'..=b'9').map(|digit| (VK_0 + u16::from(digit - b'0'), char::from(digit)));
    let extra_digits = [
        (VK_0, '0'),
        (VK_NUMPAD8, '8'),
        (VK_NUMPAD9, '9'),
        (VK_NUMPAD0, '0'),
    ];
    for (vk, digit) in digits.chain(extra_digits) {
        let mut session = routed_session(fixture_key_mappings());
        let context = routing_context();
        let decision = session
            .route_decision(key_event(KeyEventPhase::Down, vk, Some(digit), 0), &context)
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
                        .route_decision(key_event(phase, vk, Some(digit), modifiers), &context)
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
            .route_decision(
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
        let mut session = engine.new_session_with_key_mappings(fixture_key_mappings());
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
        let context = viewport_context(page.iter().map(|candidate| candidate.id).collect(), None);
        let decision = session
            .route_decision(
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
fn shift_tap_toggle_requires_an_unmodified_release_of_a_configured_shift() {
    let context = routing_context();

    let mut chord = routed_session(fixture_key_mappings());
    chord
        .route_decision(key_event(KeyEventPhase::Down, VK_SHIFT, None, 1), &context)
        .unwrap();
    chord
        .route_decision(key_event(KeyEventPhase::Down, VK_A, Some('A'), 1), &context)
        .unwrap();
    chord
        .route_decision(key_event(KeyEventPhase::Up, VK_A, Some('A'), 1), &context)
        .unwrap();
    assert_eq!(
        chord
            .route_decision(key_event(KeyEventPhase::Up, VK_SHIFT, None, 0), &context)
            .unwrap()
            .effect,
        None
    );

    let mut control = routed_session(fixture_key_mappings());
    control
        .route_decision(
            key_event(KeyEventPhase::Down, VK_CONTROL, None, 2),
            &context,
        )
        .unwrap();
    control
        .route_decision(key_event(KeyEventPhase::Down, VK_SHIFT, None, 3), &context)
        .unwrap();
    let released = control
        .route_decision(key_event(KeyEventPhase::Up, VK_SHIFT, None, 2), &context)
        .unwrap();
    assert_eq!(released.disposition, KeyDisposition::PassThrough);
    assert_eq!(released.effect, None);
    control
        .route_decision(key_event(KeyEventPhase::Up, VK_CONTROL, None, 0), &context)
        .unwrap();

    let mut unconfigured = routed_session(Vec::new());
    unconfigured
        .route_decision(key_event(KeyEventPhase::Down, VK_SHIFT, None, 1), &context)
        .unwrap();
    assert_eq!(
        unconfigured
            .route_decision(key_event(KeyEventPhase::Up, VK_SHIFT, None, 0), &context)
            .unwrap()
            .effect,
        None
    );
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

fn symbol_mapping(modifiers: ConfigKeyModifiers, output: ConfigKeyOutput) -> ConfigKeyMapping {
    let mut mapping = key_mapping(VK_OEM_COMMA, ConfigKeyMappingTrigger::Down, output);
    mapping.key.modifiers = modifiers;
    mapping
}

/// Test-only mapping table shaped like the product defaults.
///
/// The shipped defaults live in `packages/shared/host/src/key_mappings.rs`; keep
/// this fixture minimal and extend it only for the behavior under test.
fn fixture_key_mappings() -> Vec<ConfigKeyMapping> {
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

fn routed_session(mappings: Vec<ConfigKeyMapping>) -> Session {
    let engine = Engine::with_dictionary(MemoryDictionary::new([DictionaryEntry::from_syllables(
        "是",
        ["shi"],
        100,
    )]));
    engine.new_session_with_key_mappings(mappings)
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
        ConfigKeyOutput::EnterExtensionOrCommitText {
            text: "、".to_owned(),
        },
    )
}

fn routed_extension_session() -> Session {
    let mut registry = ModeRegistry::new();
    registry
        .register("time", Arc::new(FixedModeProvider))
        .unwrap();
    let resources = ExtensionResources::new(EmojiTable::default(), registry);
    let engine = Engine::with_dictionary(MemoryDictionary::new(std::iter::empty()))
        .with_extension_resources(Arc::new(resources), ExtensionConfig::default());
    let mut mappings = fixture_key_mappings();
    mappings.push(extension_separator_mapping());
    engine.new_session_with_key_mappings(mappings)
}

#[test]
fn extension_entry_is_synchronous_and_the_provider_result_is_selectable() {
    let mut session = routed_extension_session();
    session
        .handle(Action::InsertText("time".to_owned()))
        .unwrap();
    let context = routing_context();
    let separator = key_event(KeyEventPhase::Down, VK_OEM_5, Some('\\'), 0);

    let KeyRouteOutcome::Decision(entry) = session.route_key_event(separator, &context).unwrap()
    else {
        panic!("extension entry should route synchronously without candidates");
    };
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
        .route_decision(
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
        .route_decision(
            key_event(KeyEventPhase::Down, VK_OEM_5, Some('\\'), 0),
            &context,
        )
        .unwrap();

    let inserted = session
        .route_decision(key_event(KeyEventPhase::Down, VK_A, Some('a'), 0), &context)
        .unwrap();
    assert_eq!(inserted.snapshot.unwrap().preedit, "time\\a");
    session
        .route_decision(key_event(KeyEventPhase::Down, VK_LEFT, None, 0), &context)
        .unwrap();
    let at_query_start = session.snapshot().clone();
    let backspace = session
        .route_decision(key_event(KeyEventPhase::Down, VK_BACK, None, 0), &context)
        .unwrap();
    assert_eq!(backspace.snapshot.unwrap(), at_query_start);
    assert!(session.is_extension_mode_for_test());

    session
        .route_decision(key_event(KeyEventPhase::Down, VK_RIGHT, None, 0), &context)
        .unwrap();
    session
        .route_decision(key_event(KeyEventPhase::Down, VK_BACK, None, 0), &context)
        .unwrap();
    assert_eq!(session.snapshot().preedit, "time\\");
    session
        .route_decision(key_event(KeyEventPhase::Down, VK_BACK, None, 0), &context)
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
        .route_decision(
            key_event(KeyEventPhase::Down, VK_OEM_5, Some('\\'), 0),
            &context,
        )
        .unwrap();
    for letter in "none".chars() {
        session
            .route_decision(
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
        .route_decision(
            key_event(KeyEventPhase::Down, VK_RETURN, Some('\r'), 0),
            &context,
        )
        .unwrap();
    assert_eq!(confirm.disposition, KeyDisposition::Consume);
    assert!(confirm.snapshot.is_none());
    assert!(session.is_extension_mode_for_test());

    let pass = session
        .route_decision(key_event(KeyEventPhase::Down, VK_F1, None, 0), &context)
        .unwrap();
    assert_eq!(pass.disposition, KeyDisposition::PassThrough);
    assert_eq!(pass.snapshot.unwrap().preedit, "");
    assert!(!session.is_extension_mode_for_test());
}

#[test]
fn custom_separator_mapping_keeps_precedence_over_extension_entry() {
    let mut mappings = fixture_key_mappings();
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
        engine.new_session_with_key_mappings(mappings)
    };
    session
        .handle(Action::InsertText("time".to_owned()))
        .unwrap();
    let result = session
        .route_decision(
            key_event(KeyEventPhase::Down, VK_OEM_5, Some('\\'), 0),
            &routing_context(),
        )
        .unwrap();
    assert_eq!(result.snapshot.unwrap().preedit, "time!");
    assert!(!session.is_extension_mode_for_test());
}

const SAMPLE_DATE_TIME: LocalDateTime = LocalDateTime {
    year: 2026,
    month: 11,
    day: 14,
    weekday: 6,
    hour: 9,
    minute: 56,
    second: 22,
    utc_offset_minutes: 480,
    unix_seconds: 1_794_621_382,
};

#[test]
fn time_mode_key_routing_supports_default_commit_ordinal_selection_and_subquery() {
    let mut registry = ModeRegistry::new();
    registry
        .register("time", Arc::new(TimeModeProvider::new(|| SAMPLE_DATE_TIME)))
        .unwrap();
    let resources = ExtensionResources::new(EmojiTable::default(), registry);
    let engine = Engine::with_dictionary(MemoryDictionary::new([]))
        .with_extension_resources(Arc::new(resources), ExtensionConfig::default());
    let mut mappings = fixture_key_mappings();
    mappings.push(extension_separator_mapping());

    let context = routing_context();
    let mut default_commit = engine.new_session_with_key_mappings(mappings.clone());
    default_commit
        .handle(Action::InsertText("time".to_owned()))
        .unwrap();
    default_commit
        .route_decision(
            key_event(KeyEventPhase::Down, VK_OEM_5, Some('\\'), 0),
            &context,
        )
        .unwrap();
    default_commit.refresh_candidates().unwrap();
    let space_commit = default_commit
        .route_decision(
            key_event(KeyEventPhase::Down, VK_SPACE, Some(' '), 0),
            &context,
        )
        .unwrap();
    assert_eq!(
        space_commit.snapshot.unwrap().committed.unwrap().text,
        "2026-11-14 09:56:22"
    );

    let mut ordinal_select = engine.new_session_with_key_mappings(mappings);
    ordinal_select
        .handle(Action::InsertText("time".to_owned()))
        .unwrap();
    ordinal_select
        .route_decision(
            key_event(KeyEventPhase::Down, VK_OEM_5, Some('\\'), 0),
            &context,
        )
        .unwrap();
    ordinal_select
        .route_decision(
            key_event(KeyEventPhase::Down, u16::from(b'W'), Some('w'), 0),
            &context,
        )
        .unwrap();
    ordinal_select.refresh_candidates().unwrap();
    let second_choice = ordinal_select
        .route_decision(key_event(KeyEventPhase::Down, VK_2, Some('2'), 0), &context)
        .unwrap();
    assert_eq!(
        second_choice.snapshot.unwrap().committed.unwrap().text,
        "星期六"
    );
}

#[test]
fn generated_candidate_is_skipped_by_default_but_commits_when_selected() {
    let dictionary =
        MemoryDictionary::new([DictionaryEntry::from_syllables("开心", ["kai", "xin"], 100)]);
    let table = EmojiTable::from_json(r#"[{"codes":["kaixin"],"emoji":"开心"}]"#, None).unwrap();
    let resources = ExtensionResources::new(table, ModeRegistry::new());
    let engine = Engine::with_dictionary(dictionary)
        .with_extension_resources(Arc::new(resources), ExtensionConfig::default());
    let mappings = fixture_key_mappings();
    let mut default_session = engine.new_session_with_key_mappings(mappings.clone());
    default_session
        .handle(Action::InsertText("kaixin".to_owned()))
        .unwrap();
    assert!(default_session
        .snapshot()
        .candidates
        .iter()
        .any(|candidate| candidate.source == CandidateSource::Generated));
    let implicit = default_session
        .route_decision(
            key_event(KeyEventPhase::Down, VK_SPACE, Some(' '), 0),
            &routing_context(),
        )
        .unwrap();
    let implicit_snapshot = implicit
        .snapshot
        .expect("implicit confirmation updates the view");
    assert!(implicit_snapshot.committed.is_none());
    assert!(implicit_snapshot.preedit.starts_with("开心"));

    let mut explicit_session = engine.new_session_with_key_mappings(mappings);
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
    let context = viewport_context(vec![generated_id], Some(generated_id));
    let selected = explicit_session
        .route_decision(
            key_event(KeyEventPhase::Down, VK_SPACE, Some(' '), 0),
            &context,
        )
        .unwrap();
    assert_eq!(selected.snapshot.unwrap().committed.unwrap().text, "开心");
}

#[test]
fn implicit_confirmation_keeps_the_existing_partial_first_candidate_behavior() {
    let dictionary = MemoryDictionary::new([DictionaryEntry::from_syllables("书", ["shu"], 100)]);
    let mut session =
        Engine::with_dictionary(dictionary).new_session_with_key_mappings(fixture_key_mappings());
    session
        .handle(Action::InsertText("shuv".to_owned()))
        .unwrap();
    assert_eq!(session.snapshot().candidates[0].text, "书");
    assert_eq!(session.snapshot().candidates[0].consumed_code_len, 3);

    let decision = session
        .route_decision(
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
    let mut session = routed_session(fixture_key_mappings());
    let context = routing_context();
    let down = key_event(KeyEventPhase::Down, VK_OEM_7, Some('\''), 0);
    let up = key_event(KeyEventPhase::Up, VK_OEM_7, Some('\''), 0);
    let opening = session.route_decision(down, &context).unwrap();
    assert_eq!(opening.snapshot.unwrap().committed.unwrap().text, "‘");
    session.route_decision(up, &context).unwrap();

    session.edit(Action::InsertText("d".to_owned())).unwrap();
    let separator = session.route_decision(down, &context).unwrap();
    let snapshot = separator.snapshot.unwrap();
    assert_eq!(snapshot.preedit, "d'");
    assert!(snapshot.committed.is_none());
    let released = session.route_decision(up, &context).unwrap();
    assert_eq!(released.disposition, KeyDisposition::Consume);
    assert!(released.snapshot.is_none());
    session.handle(Action::Cancel).unwrap();

    let closing = session.route_decision(down, &context).unwrap();
    assert_eq!(closing.snapshot.unwrap().committed.unwrap().text, "’");
}

#[test]
fn mapped_apostrophe_can_be_inserted_at_the_cursor_and_deleted() {
    let mut session = routed_session(fixture_key_mappings());
    session
        .handle(Action::InsertText("xian".to_owned()))
        .unwrap();
    let context = routing_context();
    for _ in 0..2 {
        session
            .route_decision(key_event(KeyEventPhase::Down, VK_LEFT, None, 0), &context)
            .unwrap();
    }
    let inserted = session
        .route_decision(
            key_event(KeyEventPhase::Down, VK_OEM_7, Some('\''), 0),
            &context,
        )
        .unwrap();
    let snapshot = inserted.snapshot.unwrap();
    assert_eq!(snapshot.preedit, "xi'an");
    assert_eq!(snapshot.cursor_utf16, 3);
    assert!(snapshot.committed.is_none());
    let deleted = session
        .route_decision(key_event(KeyEventPhase::Down, VK_BACK, None, 0), &context)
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

fn viewport_context(visible_ids: Vec<u32>, selected_id: Option<u32>) -> KeyRoutingContext {
    KeyRoutingContext {
        viewport: Some(KeyCandidateViewport {
            visible_ids,
            selected_id,
        }),
        ..routing_context()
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
        stroke: KeyStroke {
            virtual_key,
            scan_code: 0,
            extended: false,
            repeat: false,
            caps_lock: false,
            unicode,
            modifiers: ConfigKeyModifiers(modifiers),
        },
    }
}

impl Session {
    fn route_decision(
        &mut self,
        event: KeyInputEvent,
        context: &KeyRoutingContext,
    ) -> Result<KeyRoutingDecision, YivacyError> {
        match self.route_key_event(event, context)? {
            KeyRouteOutcome::Decision(decision) => Ok(decision),
            KeyRouteOutcome::PendingQuery { .. } => {
                panic!("expected synchronous routing decision, got PendingQuery")
            }
        }
    }
}

#[test]
fn extension_entry_follows_configured_output_variant() {
    let mut registry = ModeRegistry::new();
    registry
        .register("time", Arc::new(FixedModeProvider))
        .unwrap();
    let resources = ExtensionResources::new(EmojiTable::default(), registry);
    let engine = Engine::with_dictionary(MemoryDictionary::new([DictionaryEntry::from_syllables(
        "是",
        ["shi"],
        100,
    )]))
    .with_extension_resources(Arc::new(resources), ExtensionConfig::default());

    let custom_key = VK_OEM_2;
    let custom_trigger = key_mapping(
        custom_key,
        ConfigKeyMappingTrigger::Down,
        ConfigKeyOutput::EnterExtensionOrCommitText {
            text: "|".to_owned(),
        },
    );
    let mut session = engine.new_session_with_key_mappings(vec![custom_trigger]);
    let context = routing_context();

    session
        .handle(Action::InsertText("time".to_owned()))
        .unwrap();
    let entered = session
        .route_decision(
            key_event(KeyEventPhase::Down, custom_key, Some('/'), 0),
            &context,
        )
        .unwrap();
    assert_eq!(entered.disposition, KeyDisposition::Consume);
    assert!(session.is_extension_mode_for_test());
    assert_eq!(entered.snapshot.unwrap().preedit, "time\\");

    session.handle(Action::Cancel).unwrap();
    session
        .handle(Action::InsertText("shi".to_owned()))
        .unwrap();
    let fallback = session
        .route_decision(
            key_event(KeyEventPhase::Down, custom_key, Some('/'), 0),
            &context,
        )
        .unwrap();
    assert_eq!(fallback.snapshot.unwrap().committed.unwrap().text, "是|");

    let plain_dunhao = key_mapping(
        VK_OEM_5,
        ConfigKeyMappingTrigger::Down,
        ConfigKeyOutput::CommitTextAfterComposition {
            text: "、".to_owned(),
        },
    );
    let mut mapped_commit = engine.new_session_with_key_mappings(vec![plain_dunhao]);
    mapped_commit
        .handle(Action::InsertText("time".to_owned()))
        .unwrap();
    let committed = mapped_commit
        .route_decision(
            key_event(KeyEventPhase::Down, VK_OEM_5, Some('\\'), 0),
            &context,
        )
        .unwrap();
    assert!(!mapped_commit.is_extension_mode_for_test());
    assert_eq!(
        committed.snapshot.unwrap().committed.unwrap().text,
        "time、"
    );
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
        let mappings = fixture_key_mappings();
        let mut session = routed_session(mappings);
        for character in ['s', 'h', 'i'] {
            session
                .handle(Action::Key(KeyStroke::text(character)))
                .unwrap();
        }

        let decision = session
            .route_decision(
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
    let mappings = fixture_key_mappings();
    let mut session = engine.new_session_with_key_mappings(mappings);
    for character in ['n', 'i'] {
        session
            .handle(Action::Key(KeyStroke::text(character)))
            .expect("input should be accepted");
    }

    let decision = session
        .route_decision(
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
fn configured_space_commits_the_active_candidate() {
    let mut session = routed_session(fixture_key_mappings());
    for character in ['s', 'h', 'i'] {
        session
            .handle(Action::Key(KeyStroke::text(character)))
            .unwrap();
    }

    let decision = session
        .route_decision(
            key_event(KeyEventPhase::Down, VK_SPACE, Some(' '), 0),
            &routing_context(),
        )
        .unwrap();
    assert_eq!(decision.disposition, KeyDisposition::Consume);
    assert_eq!(decision.snapshot.unwrap().committed.unwrap().text, "是");
}

#[test]
fn commit_mappings_pass_through_without_a_configured_mapping_or_composition() {
    for (virtual_key, unicode) in [(VK_RETURN, '\r'), (VK_SPACE, ' ')] {
        let mut idle = routed_session(fixture_key_mappings());
        let decision = idle
            .route_decision(
                key_event(KeyEventPhase::Down, virtual_key, Some(unicode), 0),
                &routing_context(),
            )
            .unwrap();
        assert_eq!(
            decision.disposition,
            KeyDisposition::PassThrough,
            "{virtual_key:#x}"
        );
        assert!(decision.snapshot.is_none());

        let mut unmapped = routed_session(Vec::new());
        for character in ['s', 'h', 'i'] {
            unmapped
                .handle(Action::Key(KeyStroke::text(character)))
                .unwrap();
        }
        let decision = unmapped
            .route_decision(
                key_event(KeyEventPhase::Down, virtual_key, Some(unicode), 0),
                &routing_context(),
            )
            .unwrap();
        assert_eq!(
            decision.disposition,
            KeyDisposition::PassThrough,
            "{virtual_key:#x}"
        );
        assert!(decision.snapshot.is_none());
        assert_eq!(unmapped.snapshot().preedit, "shi");
    }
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
        .route_decision(key_event(KeyEventPhase::Down, VK_LEFT, None, 0), &context)
        .unwrap();
    assert_eq!(left.disposition, KeyDisposition::Consume);
    assert_eq!(left.snapshot.unwrap().cursor_utf16, 2);
    assert_eq!(session.snapshot().cursor_utf16, 2);
    let left_up = session
        .route_decision(key_event(KeyEventPhase::Up, VK_LEFT, None, 0), &context)
        .unwrap();
    assert_eq!(left_up.disposition, KeyDisposition::Consume);

    let right = session
        .route_decision(key_event(KeyEventPhase::Down, VK_RIGHT, None, 0), &context)
        .unwrap();
    assert_eq!(right.disposition, KeyDisposition::Consume);
    assert_eq!(right.snapshot.unwrap().cursor_utf16, 3);

    for _ in 0..4 {
        session
            .route_decision(key_event(KeyEventPhase::Down, VK_LEFT, None, 0), &context)
            .unwrap();
    }
    assert_eq!(session.snapshot().cursor_utf16, 0);

    for (virtual_key, delta) in [(VK_UP, -1), (VK_DOWN, 1)] {
        let decision = session
            .route_decision(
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
        .route_decision(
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
            .route_decision(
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
        .route_decision(key_event(KeyEventPhase::Down, VK_LEFT, None, 1), &context)
        .unwrap();
    assert_eq!(shifted_left.disposition, KeyDisposition::PassThrough);

    let mut english = context;
    english.input_mode = ConfigInputMode::English;
    let right_in_english = session
        .route_decision(key_event(KeyEventPhase::Down, VK_RIGHT, None, 0), &english)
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
    let learning =
        Arc::new(LearningStore::open(&db_path).expect("learning evaluation store should open"));
    let engine = Engine::with_dictionary(dictionary.clone())
        .with_max_correction_edits(0)
        .with_learning_sink(learning.clone())
        .with_extension_config(ExtensionConfig {
            emoji_enabled: false,
            ..ExtensionConfig::default()
        });
    let query = |engine: &Engine, code: &str| {
        let mut session = engine.new_session();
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
        let mut session = engine.new_session();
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

    let mut active_session = engine.new_session();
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
    let mut misselection_session = engine.new_session();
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
    let decay_events = super::EngineParameters::default().learning.half_life_events as u64;
    for _ in 0..decay_events {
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
    let reopened =
        Arc::new(LearningStore::open(&db_path).expect("persisted learning store should reopen"));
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
    let mut session = engine.new_session();
    let result = session.handle(Action::InsertText("ni".into())).unwrap();
    assert_eq!(result.snapshot.candidates.len(), 40);
    session.handle(Action::Reset).unwrap();
    session.handle(Action::InsertText("a".repeat(65))).unwrap();
    let mut defaults = Engine::with_dictionary(dictionary).new_session();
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
            .handle(Action::InsertText(code.into()))
            .unwrap();
        let changed = configured
            .new_session()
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

mod runtime {
    use crate::engine::{Engine, EngineParameters};
    use crate::extensions::{CandidateTextConverter, LearningPolicy};
    use crate::input::InputBuffer;
    use crate::{EmojiTable, ExtensionResources, ModeCandidate, ModeProvider, ModeRegistry};
    use std::collections::BTreeSet;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use yivacy_dict::{DictionaryEntry, MemoryDictionary};
    use yivacy_model::candidate_order;
    use yivacy_model::rank_final_candidates;
    use yivacy_rules::RankingParameters;
    use yivacy_rules::{ExtensionConfig, OpenCcProfile};
    use yivacy_types::CandidateAttribute;
    use yivacy_types::{
        Action, Candidate, CandidateSource, ContextScoreSnapshot, ErrorCode, KeyModifiers,
        KeyStroke, LearningEvent, LearningSink, LearningToken, SnapshotStatus,
    };

    #[test]
    fn full_candidates_respect_the_accumulated_commit_budget() {
        for extra_chars in 0..=2 {
            let prefix = "x".repeat(251);
            let first = "😀".repeat(256);
            let second = format!("{}{}", "😃".repeat(130), "y".repeat(extra_chars));
            let suffix = format!("{first}{second}");
            let engine = Engine::with_dictionary(MemoryDictionary::new([
                DictionaryEntry::from_literal_code(&prefix, "ni", 100),
                DictionaryEntry::from_syllables(&first, ["hao"], 100),
                DictionaryEntry::from_syllables(&second, ["ma"], 100),
            ]));
            let mut session = engine.new_session();
            type_code(&mut session, "nihaoma");
            let id = session
                .snapshot()
                .candidates
                .iter()
                .find(|candidate| candidate.text == prefix && candidate.consumed_code_len == 2)
                .unwrap()
                .id;
            session.commit_candidate(id).unwrap();
            assert_eq!(session.snapshot().preedit.encode_utf16().count(), 256);
            let candidate = session
                .snapshot()
                .candidates
                .iter()
                .find(|candidate| candidate.text == suffix);
            if extra_chars <= 1 {
                let id = candidate.unwrap().id;
                let result = session.commit_candidate(id).unwrap();
                assert_eq!(result.committed.unwrap().text, format!("{prefix}{suffix}"));
            } else {
                assert!(candidate.is_none());
                assert!(
                    session
                        .handle(Action::Commit)
                        .unwrap()
                        .committed
                        .unwrap()
                        .text
                        .encode_utf16()
                        .count()
                        <= 1024
                );
            }
        }
    }

    #[test]
    fn partial_selection_checks_utf16_and_later_edits_preserve_the_bound() {
        for (prefix, fits) in [
            ("x".repeat(252), true),
            ("x".repeat(253), true),
            ("x".repeat(254), false),
            ("x".repeat(256), false),
            (format!("{}x", "😀".repeat(126)), true),
            ("😀".repeat(127), false),
        ] {
            let engine = Engine::with_dictionary(MemoryDictionary::new([
                DictionaryEntry::from_literal_code(&prefix, "ni", 100),
            ]));
            let mut session = engine.new_session();
            type_code(&mut session, "nihao");
            let candidate = session
                .snapshot()
                .candidates
                .iter()
                .find(|candidate| candidate.text == prefix && candidate.consumed_code_len == 2);
            assert_eq!(candidate.is_some(), fits);
            let Some(id) = candidate.map(|candidate| candidate.id) else {
                continue;
            };
            session.commit_candidate(id).unwrap();
            if prefix.encode_utf16().count() == 253 {
                let before = session.snapshot().clone();
                let revision = session.revision_for_test();
                let next_id = session.candidate_learning_for_test().next_id();
                assert_eq!(
                    session
                        .edit(Action::Key(KeyStroke::text('a')))
                        .unwrap_err()
                        .code(),
                    ErrorCode::ResourceLimit
                );
                assert_eq!(*session.snapshot(), before);
                assert_eq!(session.revision_for_test(), revision);
                assert_eq!(session.candidate_learning_for_test().next_id(), next_id);
                session.edit(Action::Backspace).unwrap();
                session.edit(Action::Key(KeyStroke::text('o'))).unwrap();
                assert_eq!(session.snapshot().preedit.encode_utf16().count(), 256);
            }
            session.handle(Action::MoveCursor { delta: -3 }).unwrap();
            session.handle(Action::Backspace).unwrap();
            assert_eq!(session.snapshot().preedit, "nihao");
        }
    }

    #[test]
    fn oversized_direct_commit_leaves_the_composition_and_ids_unchanged() {
        let mut session = Engine::new().new_session();
        type_code(&mut session, "ni");
        let before = session.snapshot().clone();
        let revision = session.revision_for_test();
        let next_id = session.candidate_learning_for_test().next_id();
        assert_eq!(
            session
                .handle(Action::CommitText("x".repeat(1025)))
                .unwrap_err()
                .code(),
            ErrorCode::ResourceLimit
        );
        assert_eq!(*session.snapshot(), before);
        assert_eq!(session.revision_for_test(), revision);
        assert_eq!(session.candidate_learning_for_test().next_id(), next_id);
        for text in ["x".repeat(1023), "😀".repeat(512)] {
            let result = session.handle(Action::CommitText(text.clone())).unwrap();
            assert_eq!(result.committed.unwrap().text, text);
        }
    }

    #[test]
    fn background_query_matches_foreground_and_rejects_changed_input_or_session() {
        let engine = Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::from_syllables("你好", ["ni", "hao"], 200),
            DictionaryEntry::from_syllables("你", ["ni"], 100),
            DictionaryEntry::from_syllables("好", ["hao"], 90),
        ]));
        let mut foreground = engine.new_session();
        let mut background = engine.new_session();
        foreground.edit(Action::InsertText("nihao".into())).unwrap();
        background.edit(Action::InsertText("nihao".into())).unwrap();
        let expected = foreground.refresh_candidates().unwrap().snapshot;
        let query = background
            .prepare_candidate_query(Arc::new(AtomicBool::new(false)))
            .unwrap();
        let result = std::thread::spawn(move || query.run().unwrap().unwrap())
            .join()
            .unwrap();
        assert_eq!(
            background
                .apply_candidate_query(result)
                .unwrap()
                .unwrap()
                .snapshot,
            expected
        );

        let query = background
            .prepare_candidate_query(Arc::new(AtomicBool::new(false)))
            .unwrap();
        let result = std::thread::spawn(move || query.run().unwrap().unwrap())
            .join()
            .unwrap();
        background.edit(Action::Backspace).unwrap();
        let before = background.snapshot().clone();
        assert!(background.apply_candidate_query(result).unwrap().is_none());
        assert_eq!(*background.snapshot(), before);

        let query = background
            .prepare_candidate_query(Arc::new(AtomicBool::new(false)))
            .unwrap();
        let result = std::thread::spawn(move || query.run().unwrap().unwrap())
            .join()
            .unwrap();
        let mut other = engine.new_session();
        assert!(other.apply_candidate_query(result).unwrap().is_none());
    }

    #[test]
    fn a_replaced_query_cannot_publish_or_consume_candidate_ids() {
        let mut session = Engine::new().new_session();
        session.edit(Action::InsertText("ni".into())).unwrap();
        let old = session
            .prepare_candidate_query(Arc::new(AtomicBool::new(false)))
            .unwrap();
        let result = std::thread::spawn(move || old.run().unwrap().unwrap())
            .join()
            .unwrap();
        let current = session
            .prepare_candidate_query(Arc::new(AtomicBool::new(false)))
            .unwrap();
        let next_id = session.candidate_learning_for_test().next_id();
        assert!(session.apply_candidate_query(result).unwrap().is_none());
        assert_eq!(session.candidate_learning_for_test().next_id(), next_id);
        let result = std::thread::spawn(move || current.run().unwrap().unwrap())
            .join()
            .unwrap();
        assert!(session.apply_candidate_query(result).unwrap().is_some());
    }

    fn assert_candidate_state_matches(direct: &crate::Session, background: &crate::Session) {
        assert_eq!(direct.snapshot(), background.snapshot());
        assert_eq!(
            direct.candidate_learning_for_test().entries(),
            background.candidate_learning_for_test().entries()
        );
        assert_eq!(
            direct.candidate_learning_for_test().next_id(),
            background.candidate_learning_for_test().next_id()
        );
        assert_eq!(direct.candidates_current(), background.candidates_current());
        assert_eq!(
            direct.analysis_cache_for_test(),
            background.analysis_cache_for_test()
        );
        assert_eq!(
            direct.selected_code_for_test(),
            background.selected_code_for_test()
        );
    }

    fn run_background_refresh(session: &mut crate::Session) {
        let query = session
            .prepare_candidate_query(Arc::new(AtomicBool::new(false)))
            .unwrap();
        let result = std::thread::spawn(move || query.run().unwrap().unwrap())
            .join()
            .unwrap();
        session.apply_candidate_query(result).unwrap().unwrap();
    }

    #[test]
    fn direct_edits_and_partial_selections_match_background_computation() {
        for profile in [
            OpenCcProfile::Unchanged,
            OpenCcProfile::S2t,
            OpenCcProfile::T2s,
        ] {
            let engine = engine_with_emoji_json(
                MemoryDictionary::new([
                    DictionaryEntry::from_syllables("开心", ["kai", "xin"], 200),
                    DictionaryEntry::from_syllables("开", ["kai"], 100),
                    DictionaryEntry::from_syllables("心", ["xin"], 100),
                ]),
                r#"[{"codes":["kaixin"],"emoji":"😊"}]"#,
                ExtensionConfig {
                    emoji_enabled: true,
                    opencc_profile: profile,
                },
            );
            let mut direct = engine.new_session();
            let mut background = engine.new_session();
            run_background_refresh(&mut background);
            assert_candidate_state_matches(&direct, &background);
            for action in [
                Action::Key(KeyStroke::text('k')),
                Action::InsertText("aixin".into()),
            ] {
                direct.handle(action.clone()).unwrap();
                background.edit(action).unwrap();
                run_background_refresh(&mut background);
                assert_candidate_state_matches(&direct, &background);
            }
            assert!(emoji_candidate(&direct).is_some());
            let partial_id = direct
                .snapshot()
                .candidates
                .iter()
                .find(|candidate| candidate.consumed_code_len == 3)
                .unwrap()
                .id;
            direct.commit_candidate(partial_id).unwrap();
            background.select_candidate_deferred(partial_id).unwrap();
            run_background_refresh(&mut background);
            assert_candidate_state_matches(&direct, &background);

            direct.handle(Action::MoveCursor { delta: -3 }).unwrap();
            background.edit(Action::MoveCursor { delta: -3 }).unwrap();
            assert_candidate_state_matches(&direct, &background);
            direct.handle(Action::Backspace).unwrap();
            background.edit(Action::Backspace).unwrap();
            run_background_refresh(&mut background);
            assert_candidate_state_matches(&direct, &background);
            assert!(direct.selected_text_for_test().is_empty());

            for action in [Action::Delete, Action::Backspace] {
                direct.handle(action.clone()).unwrap();
                background.edit(action).unwrap();
                run_background_refresh(&mut background);
                assert_candidate_state_matches(&direct, &background);
            }
            direct.handle(Action::Cancel).unwrap();
            background.handle(Action::Cancel).unwrap();
            assert_candidate_state_matches(&direct, &background);
        }
    }

    #[test]
    fn cancelled_background_queries_preserve_candidates_cache_and_ids() {
        let mut session = dictionary_engine().new_session();
        type_code(&mut session, "shu");
        let before = session.snapshot().clone();
        let paths = session.candidate_learning_for_test().entries().clone();
        let cache = session.analysis_cache_for_test().cloned();
        let next_id = session.candidate_learning_for_test().next_id();
        let token = Arc::new(AtomicBool::new(true));
        let query = session.prepare_candidate_query(Arc::clone(&token)).unwrap();
        assert!(query.run().unwrap().is_none());
        let token = Arc::new(AtomicBool::new(false));
        let query = session.prepare_candidate_query(Arc::clone(&token)).unwrap();
        let result = query.run().unwrap().unwrap();
        token.store(true, Ordering::Release);
        assert!(session.apply_candidate_query(result).unwrap().is_none());
        assert_eq!(session.snapshot(), &before);
        assert_eq!(session.candidate_learning_for_test().entries(), &paths);
        assert_eq!(session.analysis_cache_for_test(), cache.as_ref());
        assert_eq!(session.candidate_learning_for_test().next_id(), next_id);
    }

    #[test]
    fn failed_query_suffix_commit_preserves_live_candidates_and_candidate_ids() {
        use super::{key_event, key_mapping, viewport_context};
        use crate::{ConfigKeyMappingTrigger, ConfigKeyOutput, KeyEventPhase, KeyRouteOutcome};
        use yivacy_types::key_codes::VK_OEM_COMMA;

        let sink = Arc::new(RecordingSink::default());
        let prefix = "x".repeat(253);
        let suffix = "😀".repeat(256);
        let mapped_text = "😀".repeat(130);
        let engine = Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::from_literal_code(&prefix, "ni", 100),
            DictionaryEntry::from_literal_code(&suffix, "hao", 90),
        ]))
        .with_learning_sink(Arc::clone(&sink));
        let mut session = engine.new_session_with_key_mappings(vec![key_mapping(
            VK_OEM_COMMA,
            ConfigKeyMappingTrigger::Down,
            ConfigKeyOutput::CommitTextAfterComposition { text: mapped_text },
        )]);
        type_code(&mut session, "nihao");
        let partial_id = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == prefix && candidate.consumed_code_len == 2)
            .unwrap()
            .id;
        let KeyRouteOutcome::PendingQuery {
            query,
            continuation,
        } = session
            .route_key_event(
                key_event(KeyEventPhase::Down, VK_OEM_COMMA, Some(','), 0),
                &viewport_context(vec![partial_id], Some(partial_id)),
            )
            .unwrap()
        else {
            panic!("partial selection before punctuation should yield pending suffix query");
        };

        let before_snapshot = session.snapshot().clone();
        let before_candidate_paths = session.candidate_learning_for_test().entries().clone();
        let before_next_id = session.candidate_learning_for_test().next_id();
        let before_revision = session.revision_for_test();
        let result = std::thread::spawn(move || query.run().unwrap())
            .join()
            .unwrap();

        let KeyRouteOutcome::Decision(decision) =
            session.resume_key_route(result, continuation).unwrap()
        else {
            panic!("overlong suffix commit should settle with preserved partial decision");
        };
        assert_eq!(decision.snapshot.as_ref(), Some(&before_snapshot));
        assert!(decision
            .snapshot
            .as_ref()
            .and_then(|s| s.committed.as_ref())
            .is_none());
        assert_eq!(*session.snapshot(), before_snapshot);
        assert!(!session.candidates_current());
        assert_eq!(
            session.candidate_learning_for_test().entries(),
            &before_candidate_paths
        );
        assert_eq!(
            session.candidate_learning_for_test().next_id(),
            before_next_id
        );
        assert_eq!(session.revision_for_test(), before_revision);
        assert!(!session.has_refresh_cancellation_for_test());
        assert!(sink.0.lock().unwrap().is_empty());

        session.refresh_candidates().unwrap();
        assert!(session.candidates_current());
        let candidate_id = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == suffix && candidate.consumed_code_len == 3)
            .unwrap();
        let candidate_id = candidate_id.id;
        assert_eq!(candidate_id, before_next_id);
        let committed = session
            .commit_candidate(candidate_id)
            .unwrap()
            .committed
            .unwrap();
        assert_eq!(committed.text, format!("{prefix}{suffix}"));
        assert_eq!(committed.text.encode_utf16().count(), 765);
        assert_eq!(sink.0.lock().unwrap().len(), 1);
    }

    #[derive(Default)]
    struct RecordingSink(Mutex<Vec<LearningEvent>>);

    impl LearningSink for RecordingSink {
        fn record(&self, event: LearningEvent) -> bool {
            self.0.lock().expect("sink lock should work").push(event);
            true
        }
    }

    /// Discards learning events and serves one fixed context snapshot.
    struct SnapshotSink<S: ContextScoreSnapshot + 'static>(Arc<S>);

    impl<S: ContextScoreSnapshot + 'static> LearningSink for SnapshotSink<S> {
        fn record(&self, _event: LearningEvent) -> bool {
            true
        }

        fn context_score_snapshot(&self) -> Option<Arc<dyn ContextScoreSnapshot>> {
            Some(self.0.clone())
        }
    }

    /// Serves an immutable phrase-preference snapshot.
    #[derive(Clone)]
    struct PreferenceSink {
        code: Option<&'static str>,
        texts: &'static [&'static str],
        bonus_q16: i32,
    }

    impl LearningSink for PreferenceSink {
        fn record(&self, _event: LearningEvent) -> bool {
            true
        }

        fn context_score_snapshot(&self) -> Option<Arc<dyn ContextScoreSnapshot>> {
            Some(Arc::new(self.clone()))
        }
    }

    impl ContextScoreSnapshot for PreferenceSink {
        fn score_q16(&self, _previous_word: &str, _next_word: &str) -> i32 {
            0
        }

        fn phrase_bonus_q16(&self, code: &str, text: &str) -> i32 {
            let matches_text = self.texts.contains(&text);
            if matches_text && self.code.is_none_or(|expected| expected == code) {
                self.bonus_q16
            } else {
                0
            }
        }
    }

    fn type_code(session: &mut crate::session::Session, code: &str) {
        for key in code.chars() {
            session
                .handle(Action::Key(KeyStroke::text(key)))
                .expect("key should be accepted");
        }
    }

    fn configured_engine(dictionary: MemoryDictionary, config: ExtensionConfig) -> Engine {
        Engine::with_dictionary(dictionary).with_extension_config(config)
    }

    fn engine_without_emoji(dictionary: MemoryDictionary) -> Engine {
        configured_engine(
            dictionary,
            ExtensionConfig {
                emoji_enabled: false,
                opencc_profile: OpenCcProfile::Unchanged,
            },
        )
    }

    fn engine_with_emoji_json(
        dictionary: MemoryDictionary,
        emoji_json: &str,
        config: ExtensionConfig,
    ) -> Engine {
        let table = EmojiTable::from_json(emoji_json, None).unwrap();
        let resources = ExtensionResources::new(table, ModeRegistry::new());
        Engine::with_dictionary(dictionary).with_extension_resources(Arc::new(resources), config)
    }

    fn emoji_candidate(session: &crate::session::Session) -> Option<&Candidate> {
        session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.source == CandidateSource::Generated)
    }

    struct FixedModeProvider;

    impl ModeProvider for FixedModeProvider {
        fn query(
            &self,
            query: &str,
            cancelled: &AtomicBool,
        ) -> Result<Vec<ModeCandidate>, yivacy_types::YivacyError> {
            if cancelled.load(Ordering::Acquire) {
                return Ok(Vec::new());
            }
            if query == "none" {
                return Ok(Vec::new());
            }
            Ok(vec![ModeCandidate {
                text: format!("provider:{query}"),
                annotation: Some("纠错".to_owned()),
            }])
        }
    }

    fn mode_test_engine() -> Engine {
        let mut registry = ModeRegistry::new();
        registry
            .register("time", Arc::new(FixedModeProvider))
            .expect("test provider command should register");
        let resources = ExtensionResources::new(EmojiTable::builtin(), registry);
        Engine::with_dictionary(MemoryDictionary::new([]))
            .with_extension_resources(Arc::new(resources), ExtensionConfig::default())
    }

    fn assert_incremental_refresh_matches_cold(
        incremental: &mut crate::session::Session,
        cold: &mut crate::session::Session,
    ) {
        cold.clear_analysis_cache_for_test();
        let incremental_snapshot = incremental
            .refresh_candidates()
            .expect("incremental refresh should complete")
            .snapshot;
        let cold_snapshot = cold
            .refresh_candidates()
            .expect("cold refresh should complete")
            .snapshot;
        assert_eq!(incremental_snapshot, cold_snapshot);
    }

    fn assert_word_candidate_budget(candidates: &[Candidate]) {
        assert!(
            candidates
                .iter()
                .filter(|candidate| candidate.text.chars().count() > 1)
                .count()
                <= yivacy_rules::DecoderParameters::DEFAULT.max_word_candidates
        );
    }

    fn dictionary_engine() -> Engine {
        Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::from_syllables("书", ["shu"], 100),
            DictionaryEntry::from_syllables("数", ["shu"], 90),
        ]))
    }

    #[test]
    fn candidate_pool_keeps_all_single_characters_and_caps_words_at_32() {
        let mut entries = (0..80)
            .map(|index| {
                DictionaryEntry::from_syllables(
                    format!("词语{index}"),
                    ["shu", "fu"],
                    80_000 - index,
                )
            })
            .collect::<Vec<_>>();
        entries.extend((0..80).map(|index| {
            DictionaryEntry::from_syllables(
                char::from_u32(0x4e00 + index)
                    .expect("fixture codepoint is valid")
                    .to_string(),
                ["shu", "fu"],
                40 - i32::try_from(index).expect("fixture index fits i32"),
            )
        }));
        entries.extend([
            DictionaryEntry::from_syllables("书", ["shu"], 100),
            DictionaryEntry::from_syllables("服", ["fu"], 100),
        ]);
        let dictionary = MemoryDictionary::new(entries);

        let engine = engine_without_emoji(dictionary).with_max_correction_edits(0);
        let mut session = engine.new_session();
        type_code(&mut session, "shufu");
        let candidates = &session.snapshot().candidates;

        assert!(
            candidates
                .iter()
                .filter(|candidate| candidate.text.chars().count() == 1)
                .count()
                >= 80
        );
        assert_eq!(
            candidates
                .iter()
                .filter(|candidate| candidate.text.chars().count() > 1)
                .count(),
            yivacy_rules::DecoderParameters::DEFAULT.max_word_candidates
        );
        assert!(candidates
            .windows(2)
            .all(|pair| candidate_order(&pair[0], &pair[1]).is_le()));
        assert!(candidates.windows(2).all(|pair| pair[0].id < pair[1].id));
        let identities = candidates
            .iter()
            .map(|candidate| (candidate.text.as_str(), candidate.consumed_code_len))
            .collect::<BTreeSet<_>>();
        assert_eq!(identities.len(), candidates.len());
    }

    #[test]
    fn candidates_share_one_score_order_and_receive_fresh_ids() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("高分词", ["shu", "fu"], 100_000),
            DictionaryEntry::from_syllables("前导语境", ["shu"], 90_000),
            DictionaryEntry::from_syllables("书", ["shu"], 30_000),
            DictionaryEntry::from_syllables("服", ["fu"], 100),
        ]);
        let engine = Engine::with_dictionary(dictionary).with_max_correction_edits(0);
        let mut session = engine.new_session();
        type_code(&mut session, "shufu");
        let candidates = &session.snapshot().candidates;
        let regular = candidates
            .iter()
            .filter(|candidate| {
                !candidate
                    .attributes
                    .contains(&CandidateAttribute::Correction)
            })
            .collect::<Vec<_>>();
        assert!(regular
            .iter()
            .any(|candidate| candidate.consumed_code_len == 5));
        assert!(regular
            .iter()
            .any(|candidate| candidate.consumed_code_len < 5));
        assert!(regular
            .windows(2)
            .all(|pair| candidate_order(pair[0], pair[1]).is_le()));
        assert!(candidates.windows(2).all(|pair| pair[0].id < pair[1].id));
    }

    #[test]
    fn jie_candidates_follow_the_unified_score_order() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("接", ["jie"], 10_000),
            DictionaryEntry::from_syllables("解", ["jie"], 9_000),
            DictionaryEntry::from_syllables("姐", ["jie"], 8_000),
            DictionaryEntry::from_syllables("结", ["jie"], 7_000),
            DictionaryEntry::from_syllables("界", ["jie"], 6_000),
            DictionaryEntry::from_syllables("饥饿", ["jie"], 1_000),
            DictionaryEntry::from_syllables("极恶", ["jie"], 900),
        ]);
        let engine = engine_without_emoji(dictionary).with_max_correction_edits(0);
        let mut session = engine.new_session();
        type_code(&mut session, "jie");

        let candidates = &session.snapshot().candidates;
        assert!(candidates
            .windows(2)
            .all(|pair| candidate_order(&pair[0], &pair[1]).is_le()));
        for expected in ["接", "解", "姐", "结", "界", "饥饿", "极恶"] {
            assert!(candidates
                .iter()
                .any(|candidate| candidate.text == expected));
        }
    }

    #[test]
    fn cancelled_refresh_leaves_the_previous_candidates_and_ids_untouched() {
        let engine = dictionary_engine()
            .with_learning_sink(Arc::new(SnapshotSink(Arc::new(FixedContextScore))));
        let mut session = engine.new_session();
        type_code(&mut session, "shu");
        let before_edit_candidates = session.snapshot().candidates.clone();
        let cached_analysis_before_edit = session.analysis_cache_for_test().cloned();
        let next_id_before_edit = session.candidate_learning_for_test().next_id();
        let edited = session
            .edit(Action::Key(KeyStroke::text('a')))
            .expect("edit should preserve the previous candidate snapshot");
        let token = AtomicBool::new(true);

        let result = session
            .refresh_candidates_cancellable(&token)
            .expect("cancellation is not an engine error");

        assert!(result.is_none());
        assert_eq!(session.snapshot(), &edited.snapshot);
        assert_eq!(session.snapshot().candidates, before_edit_candidates);
        assert_eq!(
            session.candidate_learning_for_test().next_id(),
            next_id_before_edit
        );
        assert_eq!(
            session.analysis_cache_for_test(),
            cached_analysis_before_edit.as_ref()
        );
        assert!(!session.candidates_current());
    }

    struct CancellingContextSnapshot {
        cancellation: Arc<AtomicBool>,
        cancel_on_next_nonempty_history: AtomicBool,
        nonempty_history_calls: AtomicUsize,
    }

    impl ContextScoreSnapshot for CancellingContextSnapshot {
        fn score_q16(&self, _previous_word: &str, _next_word: &str) -> i32 {
            0
        }

        fn score_context_q16(&self, history: &[String], _next_word: &str) -> i32 {
            if !history.is_empty() {
                self.nonempty_history_calls.fetch_add(1, Ordering::AcqRel);
                if self
                    .cancel_on_next_nonempty_history
                    .swap(false, Ordering::AcqRel)
                {
                    self.cancellation.store(true, Ordering::Release);
                }
            }
            0
        }
    }

    #[test]
    fn cancellation_during_shared_beam_preserves_the_snapshot() {
        let cancellation = Arc::new(AtomicBool::new(false));
        let context = Arc::new(CancellingContextSnapshot {
            cancellation: cancellation.clone(),
            cancel_on_next_nonempty_history: AtomicBool::new(false),
            nonempty_history_calls: AtomicUsize::new(0),
        });
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("长", ["chang"], 10_000),
            DictionaryEntry::from_syllables("场", ["chang"], 9_000),
            DictionaryEntry::from_syllables("城", ["cheng"], 10_000),
            DictionaryEntry::from_syllables("成", ["cheng"], 9_000),
            DictionaryEntry::from_syllables("长城", ["chang", "cheng"], 10_000),
        ]);
        let engine = Engine::with_dictionary(dictionary)
            .with_max_correction_edits(1)
            .with_learning_sink(Arc::new(SnapshotSink(context.clone())));
        let mut session = engine.new_session();
        type_code(&mut session, "chang");
        session
            .edit(Action::InsertText("cheng".to_owned()))
            .expect("long query edit should be accepted");
        let before = session.snapshot().clone();
        let current_before = session.candidates_current();
        cancellation.store(false, Ordering::Release);
        context
            .cancel_on_next_nonempty_history
            .store(true, Ordering::Release);

        let result = session
            .refresh_candidates_cancellable(&cancellation)
            .expect("cancellation is not an engine error");

        assert!(result.is_none());
        assert!(cancellation.load(Ordering::Acquire));
        assert!(context.nonempty_history_calls.load(Ordering::Acquire) > 0);
        assert_eq!(session.snapshot(), &before);
        assert_eq!(session.candidates_current(), current_before);

        cancellation.store(false, Ordering::Release);
        context
            .cancel_on_next_nonempty_history
            .store(true, Ordering::Release);
        let paths = session.candidate_learning_for_test().entries().clone();
        let cache = session.analysis_cache_for_test().cloned();
        let next_id = session.candidate_learning_for_test().next_id();
        let query = session
            .prepare_candidate_query(Arc::clone(&cancellation))
            .unwrap();
        assert!(std::thread::spawn(move || query.run().unwrap())
            .join()
            .unwrap()
            .is_none());
        assert_eq!(session.snapshot(), &before);
        assert_eq!(session.candidate_learning_for_test().entries(), &paths);
        assert_eq!(session.analysis_cache_for_test(), cache.as_ref());
        assert_eq!(session.candidate_learning_for_test().next_id(), next_id);
    }

    #[test]
    fn incremental_session_refreshes_match_cold_rebuilds_across_edits() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("你", ["ni"], 100),
            DictionaryEntry::from_syllables("好", ["hao"], 90),
            DictionaryEntry::from_syllables("你好", ["ni", "hao"], 120),
            DictionaryEntry::from_syllables("你你", ["ni", "ni"], 80),
            DictionaryEntry::from_syllables("你好你", ["ni", "hao", "ni"], 110),
            DictionaryEntry::from_syllables("你好你好", ["ni", "hao", "ni", "hao"], 130),
            DictionaryEntry::from_syllables("你好是", ["ni", "hao", "shi"], 105),
        ]);

        for max_edits in 0..=2 {
            let engine =
                Engine::with_dictionary(dictionary.clone()).with_max_correction_edits(max_edits);
            let mut incremental = engine.new_session();
            let mut cold = engine.new_session();

            for text in ["nihao", "ni"] {
                incremental
                    .edit(Action::InsertText(text.to_owned()))
                    .expect("append edit should apply");
                cold.edit(Action::InsertText(text.to_owned()))
                    .expect("append edit should apply");
                assert_incremental_refresh_matches_cold(&mut incremental, &mut cold);
            }

            incremental
                .edit(Action::Backspace)
                .expect("tail backspace should apply");
            cold.edit(Action::Backspace)
                .expect("tail backspace should apply");
            assert_incremental_refresh_matches_cold(&mut incremental, &mut cold);

            let move_into_middle = Action::MoveCursor { delta: -3 };
            let moved_incremental = incremental
                .handle(move_into_middle.clone())
                .expect("cursor move should apply");
            let moved_cold = cold
                .handle(move_into_middle)
                .expect("cursor move should apply");
            assert_eq!(moved_incremental.snapshot, moved_cold.snapshot);
            incremental
                .edit(Action::Backspace)
                .expect("middle deletion should apply");
            cold.edit(Action::Backspace)
                .expect("middle deletion should apply");
            incremental
                .edit(Action::InsertText("s".to_owned()))
                .expect("middle insertion should apply");
            cold.edit(Action::InsertText("s".to_owned()))
                .expect("middle insertion should apply");
            assert_incremental_refresh_matches_cold(&mut incremental, &mut cold);

            let move_to_end = Action::MoveCursor { delta: 64 };
            let moved_incremental = incremental
                .handle(move_to_end.clone())
                .expect("cursor move to end should apply");
            let moved_cold = cold
                .handle(move_to_end)
                .expect("cursor move to end should apply");
            assert_eq!(moved_incremental.snapshot, moved_cold.snapshot);
            incremental
                .edit(Action::InsertText("'".to_owned()))
                .expect("separator edit should apply");
            cold.edit(Action::InsertText("'".to_owned()))
                .expect("separator edit should apply");
            assert_incremental_refresh_matches_cold(&mut incremental, &mut cold);

            cold.clear_analysis_cache_for_test();
            let reset_incremental = incremental
                .handle(Action::Reset)
                .expect("reset should apply");
            let reset_cold = cold.handle(Action::Reset).expect("reset should apply");
            assert_eq!(reset_incremental.snapshot, reset_cold.snapshot);
            assert!(incremental.snapshot().preedit.is_empty());
            assert!(incremental.analysis_cache_for_test().is_none());
        }
    }

    #[test]
    fn edits_keep_previous_candidates_until_the_requested_refresh() {
        let engine = dictionary_engine();
        let mut session = engine.new_session();
        type_code(&mut session, "shu");
        let previous_candidates = session.snapshot().candidates.clone();
        let previous_last_id = previous_candidates
            .last()
            .expect("typed input has candidates")
            .id;

        let edited = session
            .edit(Action::Key(KeyStroke::text('a')))
            .expect("edit should update preedit");
        assert_eq!(edited.snapshot.preedit, "shua");
        assert_eq!(edited.snapshot.candidates, previous_candidates);
        assert!(!session.candidates_current());
        assert_eq!(
            session.handle(Action::Commit).unwrap_err().code(),
            ErrorCode::CandidateOutOfRange
        );

        session
            .edit(Action::Key(KeyStroke::text('b')))
            .expect("the next edit should update the same current session");
        assert_eq!(session.snapshot().preedit, "shuab");

        let refreshed = session
            .refresh_candidates()
            .expect("refresh should rank the current input");
        assert_eq!(refreshed.snapshot.preedit, "shuab");
        assert!(session.candidates_current());
        assert!(refreshed
            .snapshot
            .candidates
            .iter()
            .all(|candidate| candidate.id > previous_last_id));
    }

    #[test]
    fn cursor_move_preserves_candidate_snapshot_and_freshness() {
        let engine = dictionary_engine();
        let mut empty = engine.new_session();
        let empty_move = empty
            .handle(Action::MoveCursor { delta: -1 })
            .expect("empty cursor move should apply");
        assert!(empty.candidates_current());
        assert!(empty_move.snapshot.candidates.is_empty());
        assert!(empty_move.snapshot.segments.is_empty());

        let mut session = engine.new_session();
        type_code(&mut session, "shu");

        let fresh_candidates = session.snapshot().candidates.clone();
        let fresh_segments = session.snapshot().segments.clone();
        assert!(session.candidates_current());
        session
            .handle(Action::MoveCursor { delta: -1 })
            .expect("fresh cursor move should apply");
        assert!(session.candidates_current());
        assert_eq!(session.snapshot().candidates, fresh_candidates);
        assert_eq!(session.snapshot().segments, fresh_segments);

        session
            .edit(Action::Key(KeyStroke::text('a')))
            .expect("edit should make candidates stale");
        let stale_candidates = session.snapshot().candidates.clone();
        let stale_segments = session.snapshot().segments.clone();
        assert!(!session.candidates_current());
        let moved = session
            .handle(Action::MoveCursor { delta: -1 })
            .expect("stale cursor move should apply without ranking");
        assert!(!session.candidates_current());
        assert_eq!(moved.snapshot.candidates, stale_candidates);
        assert_eq!(moved.snapshot.segments, stale_segments);
        assert_eq!(moved.snapshot.preedit, "shau");
        assert_eq!(moved.snapshot.cursor_utf16, 2);

        let refreshed = session
            .refresh_candidates()
            .expect("background refresh should make candidates current");
        assert!(session.candidates_current());
        assert_eq!(refreshed.snapshot.cursor_utf16, 2);
    }

    #[test]
    fn partial_selection_segments_keep_their_ranges_when_reused() {
        let engine = Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::from_syllables("我们", ["wo", "men"], 100),
            DictionaryEntry::from_syllables("你", ["ni"], 90),
        ]));
        let mut session = engine.new_session();
        type_code(&mut session, "womenni");
        let partial = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "我们" && candidate.consumed_code_len == 5)
            .unwrap()
            .id;
        session.commit_candidate(partial).unwrap();
        let segments = session.snapshot().segments.clone();
        let candidates = session.snapshot().candidates.clone();
        assert_eq!(segments.len(), 1);
        assert_eq!((segments[0].start, segments[0].end), (2, 4));

        for action in [
            Action::MoveCursor { delta: 0 },
            Action::MoveCursor { delta: -1 },
            Action::MoveCursor { delta: 1 },
            Action::Delete,
            Action::InsertText(String::new()),
        ] {
            let result = session.handle(action).unwrap();
            assert_eq!(result.snapshot.preedit, "我们ni");
            assert_eq!(result.snapshot.segments, segments);
            assert_eq!(result.snapshot.candidates, candidates);
        }
        session.refresh_candidates().unwrap();
        assert_eq!(session.snapshot().segments, segments);
        session.handle(Action::MoveCursor { delta: -2 }).unwrap();
        session.handle(Action::Backspace).unwrap();
        assert_eq!(session.snapshot().preedit, "womenni");
        assert_eq!(session.snapshot().segments.first().unwrap().start, 0);
        assert_eq!(session.snapshot().segments.last().unwrap().end, 7);
    }

    #[test]
    fn edits_defer_segmentation_until_the_requested_refresh() {
        let engine = dictionary_engine();
        let mut session = engine.new_session();
        type_code(&mut session, "shu");
        assert!(!session.snapshot().segments.is_empty());

        let edited = session
            .edit(Action::Key(KeyStroke::text('a')))
            .expect("edit should update preedit without segmenting it");
        assert_eq!(edited.snapshot.preedit, "shua");
        assert!(edited.snapshot.segments.is_empty());

        let refreshed = session
            .refresh_candidates()
            .expect("refresh should rebuild segmentation");
        assert_eq!(refreshed.snapshot.preedit, "shua");
        assert!(!refreshed.snapshot.segments.is_empty());
    }

    #[test]
    fn maximum_length_edit_sequence_stays_composable_through_refresh() {
        let engine = Engine::with_dictionary(MemoryDictionary::default());
        let mut session = engine.new_session();
        for _ in 0..64 {
            session
                .edit(Action::Key(KeyStroke::text('a')))
                .expect("maximum-length edit should stay within the input cap");
        }

        assert_eq!(session.snapshot().preedit.chars().count(), 64);
        assert!(session.snapshot().segments.is_empty());
        let refreshed = session
            .refresh_candidates()
            .expect("maximum-length input should still refresh candidates");
        assert_eq!(refreshed.snapshot.preedit.chars().count(), 64);
        assert!(!refreshed.snapshot.candidates.is_empty());
    }

    #[test]
    fn partial_selection_keeps_total_code_within_limit_and_can_be_undone() {
        let engine = Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::from_syllables("你", ["ni"], 100),
            DictionaryEntry::from_syllables("好吗", ["hao", "ma"], 90),
        ]));
        let mut session = engine.new_session();
        type_code(&mut session, "nihaoma");
        let candidate = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "你" && candidate.consumed_code_len == 2)
            .expect("the first word should be selectable")
            .clone();
        session
            .commit_candidate(candidate.id)
            .expect("partial selection should remain in composition");

        session
            .edit(Action::InsertText("a".repeat(57)))
            .expect("remaining code plus the selection should fit the limit");
        let before_overflow = session.snapshot().clone();
        assert_eq!(
            session
                .edit(Action::InsertText("a".to_owned()))
                .unwrap_err()
                .code(),
            ErrorCode::InputTooLong
        );
        assert_eq!(session.snapshot(), &before_overflow);

        session
            .handle(Action::MoveCursor { delta: -62 })
            .expect("cursor should move to the remaining code start");
        session
            .edit(Action::Backspace)
            .expect("the selected prefix should be undoable at the limit");
        assert_eq!(session.snapshot().preedit.chars().count(), 64);
        assert!(session.snapshot().preedit.starts_with("nihaoma"));
    }

    #[test]
    fn correction_candidate_requires_explicit_selection_and_is_not_learned() {
        let sink = Arc::new(RecordingSink::default());
        let engine =
            Engine::with_dictionary(MemoryDictionary::new([DictionaryEntry::from_syllables(
                "是",
                ["shi"],
                100,
            )]))
            .with_learning_sink(Arc::clone(&sink));
        let mut explicit = engine.new_session();
        type_code(&mut explicit, "sji");
        let candidates = &explicit.snapshot().candidates;
        let correction_index = candidates
            .iter()
            .position(|candidate| {
                candidate
                    .attributes
                    .contains(&CandidateAttribute::Correction)
            })
            .unwrap_or_else(|| panic!("the adjacent-key path should be shown: {candidates:?}"));
        assert_eq!(candidates[correction_index].text, "是");
        assert_eq!(candidates[correction_index].code, "sji");
        assert!(candidates.iter().any(|candidate| {
            !candidate
                .attributes
                .contains(&CandidateAttribute::Correction)
        }));
        let correction_id = candidates[correction_index].id;

        let corrected = explicit
            .commit_candidate(correction_id)
            .expect("explicit correction selection should commit");
        assert_eq!(corrected.committed.unwrap().text, "是");
        assert!(sink.0.lock().expect("sink lock should work").is_empty());

        let mut plain_enter = engine.new_session();
        type_code(&mut plain_enter, "sji");
        let committed = plain_enter
            .handle(Action::Commit)
            .expect("plain Enter should commit the raw input");
        assert_eq!(committed.committed.unwrap().text, "sji");
    }

    #[test]
    fn candidate_selection_signal_falls_back_to_first_non_correction_without_full_span() {
        let candidates = vec![
            Candidate {
                id: 7,
                text: "部首".to_owned(),
                consumed_code_len: 2,
                code: "ni".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: 10,
                attributes: Vec::new(),
                annotation: None,
            },
            Candidate {
                id: 8,
                text: "纠错项".to_owned(),
                consumed_code_len: 4,
                code: "nhao".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: 9,
                attributes: vec![CandidateAttribute::Correction],
                annotation: None,
            },
            Candidate {
                id: 9,
                text: "另一个部分".to_owned(),
                consumed_code_len: 3,
                code: "nih".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: 8,
                attributes: Vec::new(),
                annotation: None,
            },
        ];

        let default = crate::candidates::candidate_selection_signal(&candidates, 7, 4)
            .expect("first non-correction should be selectable by default");
        let alternate = crate::candidates::candidate_selection_signal(&candidates, 9, 4)
            .expect("alternate should be selectable");
        assert_eq!(default.rank, 1);
        assert!(!default.changed_default);
        assert_eq!(alternate.rank, 3);
        assert!(alternate.changed_default);
    }

    #[test]
    fn learning_selection_signal_compares_explicit_choice_and_enter_with_default() {
        let sink = Arc::new(RecordingSink::default());
        let engine = Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::from_syllables("你", ["ni"], 100),
            DictionaryEntry::from_syllables("尼", ["ni"], 90),
        ]))
        .with_learning_sink(Arc::clone(&sink));

        let mut explicit = engine.new_session();
        type_code(&mut explicit, "ni");
        let candidates = &explicit.snapshot().candidates;
        let default_id = crate::candidates::default_commit_candidate(candidates, 2)
            .expect("Enter default should exist")
            .id;
        let alternate = candidates
            .iter()
            .find(|candidate| candidate.id != default_id && candidate.consumed_code_len == 2)
            .expect("a second full-span candidate should be available");
        let alternate_id = alternate.id;
        let alternate_rank = candidates
            .iter()
            .position(|candidate| candidate.id == alternate_id)
            .expect("alternate should be in the list")
            + 1;
        explicit
            .commit_candidate(alternate_id)
            .expect("explicit alternate should commit");

        let mut explicit_default = engine.new_session();
        type_code(&mut explicit_default, "ni");
        let explicit_default_id =
            crate::candidates::default_commit_candidate(&explicit_default.snapshot().candidates, 2)
                .expect("Enter default should exist")
                .id;
        explicit_default
            .commit_candidate(explicit_default_id)
            .expect("explicit default should commit");

        let mut default = engine.new_session();
        type_code(&mut default, "ni");
        let default_candidates = &default.snapshot().candidates;
        let default_rank = default_candidates
            .iter()
            .position(|candidate| {
                crate::candidates::default_commit_candidate(default_candidates, 2)
                    .is_some_and(|selected| selected.id == candidate.id)
            })
            .expect("Enter default should be in the list")
            + 1;
        default
            .handle(Action::Commit)
            .expect("Enter should commit the default candidate");

        let events = sink.0.lock().expect("sink lock should work");
        assert_eq!(events.len(), 3);
        assert_eq!(events[0].selection_signals.len(), 1);
        assert_eq!(
            usize::from(events[0].selection_signals[0].rank),
            alternate_rank
        );
        assert!(events[0].selection_signals[0].changed_default);
        assert_eq!(events[1].selection_signals.len(), 1);
        assert_eq!(
            usize::from(events[1].selection_signals[0].rank),
            default_rank
        );
        assert!(!events[1].selection_signals[0].changed_default);
        assert_eq!(events[2].selection_signals.len(), 1);
        assert_eq!(
            usize::from(events[2].selection_signals[0].rank),
            default_rank
        );
        assert!(!events[2].selection_signals[0].changed_default);
    }

    #[test]
    fn partial_selection_signals_aggregate_and_undone_choices_do_not_leak() {
        let sink = Arc::new(RecordingSink::default());
        let engine = Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::from_syllables("中", ["zhong"], 100),
            DictionaryEntry::from_syllables("是", ["shi"], 100),
        ]))
        .with_learning_sink(Arc::clone(&sink));

        let mut composed = engine.new_session();
        type_code(&mut composed, "zhongshi");
        let prefix = composed
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| {
                candidate.text == "中"
                    && candidate.consumed_code_len == 5
                    && !candidate
                        .attributes
                        .contains(&CandidateAttribute::Correction)
            })
            .expect("first word should be selectable")
            .id;
        let prefix_rank = composed
            .snapshot()
            .candidates
            .iter()
            .position(|candidate| candidate.id == prefix)
            .expect("prefix should be in the list")
            + 1;
        let initial_default_id =
            crate::candidates::default_commit_candidate(&composed.snapshot().candidates, 8)
                .expect("full-span default should be available")
                .id;
        let prefix_changed_default = prefix != initial_default_id;
        composed
            .commit_candidate(prefix)
            .expect("first word should remain partial");
        let suffix_candidates = &composed.snapshot().candidates;
        let suffix_default_rank = suffix_candidates
            .iter()
            .position(|candidate| {
                crate::candidates::default_commit_candidate(suffix_candidates, 3)
                    .is_some_and(|selected| selected.id == candidate.id)
            })
            .expect("suffix default should be in the list")
            + 1;
        composed
            .handle(Action::Commit)
            .expect("Enter should commit the suffix");

        let mut undone = engine.new_session();
        type_code(&mut undone, "zhongshi");
        let prefix = undone
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| {
                candidate.text == "中"
                    && candidate.consumed_code_len == 5
                    && !candidate
                        .attributes
                        .contains(&CandidateAttribute::Correction)
            })
            .expect("first word should be selectable")
            .id;
        undone
            .commit_candidate(prefix)
            .expect("first word should remain partial");
        undone
            .handle(Action::MoveCursor { delta: -3 })
            .expect("cursor should move to the suffix start");
        undone
            .handle(Action::Backspace)
            .expect("backspace should undo the partial choice");
        assert_eq!(undone.snapshot().preedit, "zhongshi");
        let restored_candidates = &undone.snapshot().candidates;
        let restored_default_rank = restored_candidates
            .iter()
            .position(|candidate| {
                crate::candidates::default_commit_candidate(restored_candidates, 8)
                    .is_some_and(|selected| selected.id == candidate.id)
            })
            .expect("restored default should be in the list")
            + 1;
        undone
            .handle(Action::Commit)
            .expect("Enter should commit the restored input");

        let events = sink.0.lock().expect("sink lock should work");
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].text, "中是");
        assert_eq!(events[0].selection_signals.len(), 2);
        assert_eq!(
            usize::from(events[0].selection_signals[0].rank),
            prefix_rank
        );
        assert_eq!(
            events[0].selection_signals[0].changed_default,
            prefix_changed_default
        );
        assert_eq!(
            usize::from(events[0].selection_signals[1].rank),
            suffix_default_rank
        );
        assert!(!events[0].selection_signals[1].changed_default);
        assert_eq!(events[1].selection_signals.len(), 1);
        assert_eq!(
            usize::from(events[1].selection_signals[0].rank),
            restored_default_rank
        );
        assert!(!events[1].selection_signals[0].changed_default);
    }

    #[test]
    fn correction_after_a_partial_selection_does_not_enter_either_learning_layer() {
        let sink = Arc::new(RecordingSink::default());
        let engine = Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::from_syllables("中", ["zhong"], 100),
            DictionaryEntry::from_syllables("是", ["shi"], 100),
        ]))
        .with_learning_sink(Arc::clone(&sink));
        let mut session = engine.new_session();
        type_code(&mut session, "zhongsji");
        let first_segment = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| {
                candidate.text == "中"
                    && candidate.consumed_code_len == 5
                    && !candidate
                        .attributes
                        .contains(&CandidateAttribute::Correction)
            })
            .expect("first segment should be selectable")
            .id;
        session
            .commit_candidate(first_segment)
            .expect("partial selection should preserve the composition");
        let correction = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| {
                candidate.text == "是"
                    && candidate
                        .attributes
                        .contains(&CandidateAttribute::Correction)
            })
            .expect("final suffix should have a correction candidate")
            .id;
        let commit = session
            .commit_candidate(correction)
            .expect("corrected final selection should commit");
        assert_eq!(commit.committed.unwrap().text, "中是");
        assert!(sink.0.lock().expect("sink lock should work").is_empty());
    }

    #[test]
    fn correction_limit_zero_disables_correction_candidates() {
        let engine =
            Engine::with_dictionary(MemoryDictionary::new([DictionaryEntry::from_syllables(
                "是",
                ["shi"],
                100,
            )]))
            .with_max_correction_edits(0);
        let mut session = engine.new_session();
        type_code(&mut session, "sji");
        assert!(session
            .snapshot()
            .candidates
            .iter()
            .all(|candidate| !candidate
                .attributes
                .contains(&CandidateAttribute::Correction)));
    }

    #[test]
    fn correction_paths_follow_the_configured_boundary_penalty() {
        let dictionary = MemoryDictionary::new([
            // The complete word is deliberately just below the split path's
            // probability by less than the 64-unit boundary cost.
            DictionaryEntry::from_syllables("世间", ["shi", "jian"], 2_500),
            DictionaryEntry::from_syllables("是", ["shi"], 10_000),
            DictionaryEntry::from_syllables("见", ["jian"], 10_000),
        ]);
        for (boundary, expected) in [(0, "是见"), (64, "世间")] {
            let engine = Engine::from_parameters(dictionary.clone(), {
                let mut parameters = EngineParameters::default();
                parameters.ranking.user_context_weight_percent = 20;
                parameters.ranking.boundary_penalty_units = boundary;
                parameters
            })
            .unwrap();
            let mut session = engine.new_session();
            type_code(&mut session, "sjijian");
            let candidate = session
                .snapshot()
                .candidates
                .iter()
                .find(|candidate| {
                    candidate
                        .attributes
                        .contains(&CandidateAttribute::Correction)
                })
                .expect("a corrected sentence should be available");
            assert_eq!(candidate.text, expected);
        }
    }

    #[test]
    fn recall_keeps_common_words_visible_ahead_of_long_completions() {
        let engine = Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::from_syllables("中国", ["zhong", "guo"], 10_000),
            DictionaryEntry::from_syllables("资格", ["zi", "ge"], 6_000),
            DictionaryEntry::from_syllables("北京", ["bei", "jing"], 9_161),
            DictionaryEntry::from_syllables("不急啊", ["bu", "ji", "a"], 4_000),
            DictionaryEntry::from_literal_code("直挂云帆济沧海", "zgyfjch", 1_000),
            DictionaryEntry::from_literal_code("不拘一格降人才", "bjygjrc", 1_000),
            DictionaryEntry::from_syllables(
                "中高风险地区人员",
                ["zhong", "gao", "feng", "xian", "di", "qu", "ren", "yuan"],
                2_000,
            ),
            DictionaryEntry::from_syllables("谁的", ["shei", "de"], 3_000),
            DictionaryEntry::from_syllables("这个", ["zhei", "ge"], 3_000),
        ]))
        .with_max_correction_edits(0);
        for (code, expected) in [
            ("zg", "中国"),
            ("zhongg", "中国"),
            ("bj", "北京"),
            ("sd", "谁的"),
            ("zheig", "这个"),
        ] {
            let mut session = engine.new_session();
            type_code(&mut session, code);
            assert_eq!(session.snapshot().candidates[0].text, expected, "{code}");
        }
    }

    #[test]
    fn recalled_dictionary_candidates_obey_the_word_budget() {
        let mut entries = (0..10)
            .map(|index| {
                DictionaryEntry::from_syllables(format!("问候{index}"), ["ni", "hao"], 200 - index)
            })
            .collect::<Vec<_>>();
        entries.push(DictionaryEntry::from_syllables("你好", ["ni", "hao"], 100));
        let engine =
            Engine::with_dictionary(MemoryDictionary::new(entries)).with_max_correction_edits(0);
        for code in ["nh", "niha"] {
            let mut session = engine.new_session();
            type_code(&mut session, code);
            let candidates = &session.snapshot().candidates;
            assert_word_candidate_budget(candidates);
            let distinct = candidates
                .iter()
                .map(|candidate| (candidate.text.as_str(), candidate.consumed_code_len))
                .collect::<BTreeSet<_>>();
            assert_eq!(distinct.len(), candidates.len());
            assert!(candidates.iter().any(|candidate| candidate.text == "问候0"));
            assert!(candidates.iter().any(|candidate| candidate.text == "你好"));
        }
    }

    #[test]
    fn learned_candidates_are_scored_before_exact_and_prefix_recall_limits() {
        for (code, target, use_single_character_rows) in
            [("shi", "弑", true), ("nihao", "偏好词", false)]
        {
            let mut entries = (0..80)
                .map(|index| {
                    let character = char::from_u32(0x4e00 + index).unwrap();
                    let text = if use_single_character_rows {
                        character.to_string()
                    } else {
                        format!("词{character}")
                    };
                    let syllables = if code == "shi" {
                        vec!["shi"]
                    } else {
                        vec!["ni", "hao"]
                    };
                    DictionaryEntry::from_syllables(text, syllables, 1_000)
                })
                .collect::<Vec<_>>();
            let syllables = if code == "shi" {
                vec!["shi"]
            } else {
                vec!["ni", "hao"]
            };
            entries.push(DictionaryEntry::from_syllables(
                target,
                syllables.clone(),
                1,
            ));
            let dictionary = MemoryDictionary::new(entries);
            let mut base_score = None;
            yivacy_model::exact_candidates_with_analysis(
                &dictionary,
                &yivacy_model::SegmentationAnalysis::new(&dictionary, code, 0),
                64,
                |candidate| {
                    if candidate.text == target {
                        base_score = Some(candidate.score_q16);
                    }
                },
                None,
            )
            .unwrap();
            let base_score = base_score.expect("all rows are scored before the recall limit");
            let engine = Engine::with_dictionary(dictionary)
                .with_max_correction_edits(0)
                .with_learning_sink(Arc::new(PreferenceSink {
                    code: None,
                    texts: &["弑", "偏好词"],
                    bonus_q16: 81_920,
                }));

            for input in [code.to_owned(), format!("{code}ren")] {
                let mut session = engine.new_session();
                session.edit(Action::InsertText(input.clone())).unwrap();
                let snapshot = session.refresh_candidates().unwrap().snapshot;
                let candidate = &snapshot.candidates[0];
                assert_eq!(candidate.text, target, "{input}");
                assert_eq!(usize::from(candidate.consumed_code_len), code.len());
                assert!(!candidate.attributes.contains(&CandidateAttribute::User));
                let discount = if code == "nihao" {
                    2 * RankingParameters::DEFAULT.multi_syllable_length_discount_q16
                } else {
                    0
                };
                let incomplete = if input == code {
                    0
                } else {
                    3 * RankingParameters::DEFAULT.incomplete_code_penalty_q16
                };
                assert_eq!(
                    candidate.score_q16,
                    base_score + 81_920 - discount - incomplete
                );
            }
        }
    }

    #[test]
    fn personalized_completions_survive_word_and_code_recall_limits() {
        for distinct_codes in [false, true] {
            let syllables = ["ba", "bo", "bi", "bu", "ma", "mo", "mi", "mu", "fa"];
            let mut entries = (0..80)
                .map(|index| {
                    let reading = if distinct_codes {
                        vec!["ni", syllables[index / 9], syllables[index % 9]]
                    } else {
                        vec!["ni", "hao", "ma"]
                    };
                    DictionaryEntry::from_syllables(format!("补全{index}"), reading, 1_000)
                })
                .collect::<Vec<_>>();
            entries.push(DictionaryEntry::from_syllables(
                "偏好词",
                ["ni", "hao", "ma"],
                1,
            ));
            let engine = Engine::with_dictionary(MemoryDictionary::new(entries))
                .with_max_correction_edits(0)
                .with_learning_sink(Arc::new(PreferenceSink {
                    code: None,
                    texts: &["偏好词"],
                    bonus_q16: 81_920,
                }));
            let mut session = engine.new_session();
            type_code(&mut session, "ni");
            assert_eq!(
                session.snapshot().candidates[0].text,
                "偏好词",
                "distinct_codes={distinct_codes}"
            );
            assert_word_candidate_budget(&session.snapshot().candidates);
        }
    }

    #[test]
    fn adaptive_word_frequency_ranking_is_scale_invariant_and_keeps_learning_paths() {
        let cases = [
            (
                "wsm",
                "为什么",
                vec![
                    ("为什么", vec!["wei", "shen", "me"], 100_000),
                    ("我", vec!["wo"], 1_000_000),
                    ("是", vec!["shi"], 1_000_000),
                    ("们", vec!["men"], 10_000),
                ],
                vec![(
                    "weishenme".to_owned(),
                    "为什么".to_owned(),
                    "wei'shen'me".to_owned(),
                )],
            ),
            (
                "qingchu",
                "清楚",
                vec![
                    ("清楚", vec!["qing", "chu"], 100_000),
                    ("请", vec!["qing"], 1_000_000),
                    ("出", vec!["chu"], 1_000_000),
                ],
                vec![(
                    "qingchu".to_owned(),
                    "清楚".to_owned(),
                    "qing'chu".to_owned(),
                )],
            ),
            (
                "diyige",
                "第一个",
                vec![
                    ("第一个", vec!["di", "yi", "ge"], 100_000),
                    ("的", vec!["di"], 1_000_000),
                    ("一", vec!["yi"], 1_000_000),
                    ("个", vec!["ge"], 1_000_000),
                ],
                vec![(
                    "diyige".to_owned(),
                    "第一个".to_owned(),
                    "di'yi'ge".to_owned(),
                )],
            ),
        ];

        for (code, expected, rows, expected_path) in cases {
            let mut baseline_path = None;
            for scale in [1, 1_000] {
                let dictionary =
                    MemoryDictionary::new(rows.iter().map(|(text, syllables, weight)| {
                        DictionaryEntry::from_syllables(*text, syllables.clone(), *weight * scale)
                    }));
                let sink = Arc::new(RecordingSink::default());
                let engine = Engine::with_dictionary(dictionary)
                    .with_max_correction_edits(0)
                    .with_learning_sink(Arc::clone(&sink));
                let mut session = engine.new_session();
                type_code(&mut session, code);

                let first = session
                    .snapshot()
                    .candidates
                    .first()
                    .expect("the input should have a candidate");
                assert_eq!(first.text, expected, "{code} at scale {scale}");
                let commit = session
                    .commit_candidate(first.id)
                    .expect("the top candidate should commit");
                assert_eq!(commit.committed.unwrap().text, expected);

                let events = sink.0.lock().expect("sink should lock");
                assert_eq!(events.len(), 1);
                let path = events[0]
                    .token_path
                    .iter()
                    .map(|token| {
                        (
                            token.code.clone(),
                            token.text.clone(),
                            token.reading.join("'"),
                        )
                    })
                    .collect::<Vec<_>>();
                assert_eq!(path, expected_path, "{code} at scale {scale}");
                if let Some(previous) = &baseline_path {
                    assert_eq!(
                        &path, previous,
                        "scaling all weights must preserve the path"
                    );
                } else {
                    baseline_path = Some(path);
                }
            }
        }
    }

    #[test]
    fn full_decode_remains_default_commit_when_prefix_scores_higher() {
        let sink = Arc::new(RecordingSink::default());
        let engine = Engine::from_parameters(
            MemoryDictionary::new([
                DictionaryEntry::from_syllables("春风", ["chun", "feng"], 1_000_000_000),
                DictionaryEntry::from_syllables("啊", ["a"], 1),
            ]),
            {
                let mut parameters = EngineParameters::default();
                parameters.pinyin.max_correction_edits = 0;
                parameters.ranking.user_context_weight_percent = 20;
                parameters.ranking.boundary_penalty_units = 64;
                parameters
            },
        )
        .expect("engine should create")
        .with_learning_sink(Arc::clone(&sink));
        let mut session = engine.new_session();
        type_code(&mut session, "chunfenga");

        let candidates = &session.snapshot().candidates;
        let first = &candidates[0];
        assert_eq!(first.text, "春风");
        assert_eq!(first.consumed_code_len, 8);
        assert!(candidates
            .windows(2)
            .all(|pair| pair[0].score_q16 >= pair[1].score_q16));
        let prefix = candidates
            .iter()
            .find(|candidate| candidate.text == "春风")
            .unwrap();
        let full_decode = candidates
            .iter()
            .find(|candidate| candidate.text == "春风啊")
            .expect("full decode should remain available");
        assert_eq!(full_decode.consumed_code_len, 9);
        assert!(prefix.score_q16 > full_decode.score_q16);
        assert_eq!(prefix.consumed_code_len, 8);
        let commit = session
            .handle(Action::Commit)
            .expect("the default choice should commit");
        assert_eq!(commit.committed.unwrap().text, "春风啊");

        let events = sink.0.lock().expect("sink should lock");
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0]
                .token_path
                .iter()
                .map(|token| (token.code.as_str(), token.text.as_str()))
                .collect::<Vec<_>>(),
            vec![("chunfeng", "春风"), ("a", "啊")]
        );
    }

    #[test]
    fn longer_prefix_choices_are_scored_before_the_word_budget() {
        let mut entries = (0..32)
            .map(|index| {
                DictionaryEntry::from_syllables(
                    format!("词{}", char::from_u32(0x4e00 + index).unwrap()),
                    ["shi", "shi"],
                    10_000,
                )
            })
            .collect::<Vec<_>>();
        entries.push(DictionaryEntry::from_syllables(
            "事实上",
            ["shi", "shi", "shang"],
            1,
        ));
        let engine =
            Engine::with_dictionary(MemoryDictionary::new(entries)).with_max_correction_edits(0);
        let mut session = engine.new_session();
        session
            .edit(Action::InsertText("shishishangren".to_owned()))
            .unwrap();
        let snapshot = session.refresh_candidates().unwrap().snapshot;
        let candidate = &snapshot.candidates[0];
        assert_eq!(candidate.text, "事实上");
        assert_eq!(candidate.consumed_code_len, 11);
        let selection = session.commit_candidate(candidate.id).unwrap();
        assert!(selection.committed.is_none());
        assert_eq!(selection.snapshot.preedit, "事实上ren");
    }

    #[test]
    fn partial_candidates_share_the_word_candidate_budget() {
        let dictionary = MemoryDictionary::new((0..40).map(|index| {
            DictionaryEntry::from_syllables(
                char::from_u32(0x4e00 + index).unwrap().to_string(),
                ["ni"],
                1_000 - index as i32,
            )
        }));
        let engine = Engine::with_dictionary(dictionary).with_max_correction_edits(0);
        let mut session = engine.new_session();
        session.edit(Action::InsertText("nina".to_owned())).unwrap();
        let snapshot = session.refresh_candidates().unwrap().snapshot;
        assert_word_candidate_budget(&snapshot.candidates);
        assert!(snapshot
            .candidates
            .windows(2)
            .all(|pair| candidate_order(&pair[0], &pair[1]).is_le()));
    }

    #[test]
    fn literal_completion_survives_exact_and_partial_candidate_competition() {
        let mut entries = (0..40)
            .map(|index| DictionaryEntry::from_syllables(format!("你词{index}"), ["ni"], 10_000))
            .collect::<Vec<_>>();
        entries.extend([
            DictionaryEntry::from_syllables("尼哈", ["ni", "ha"], 1_277),
            DictionaryEntry::from_syllables("你好", ["ni", "hao"], 5_508),
        ]);
        let engine =
            Engine::with_dictionary(MemoryDictionary::new(entries)).with_max_correction_edits(0);
        let mut session = engine.new_session();
        type_code(&mut session, "niha");
        let candidates = &session.snapshot().candidates;
        assert_eq!(candidates[0].text, "尼哈");
        assert!(candidates.iter().any(|candidate| candidate.text == "你好"));
    }

    #[test]
    fn session_runs_candidate_fallback_commit_and_returns_to_idle() {
        let engine = dictionary_engine();
        let mut session = engine.new_session();
        assert_eq!(session.snapshot().status, SnapshotStatus::Idle);

        type_code(&mut session, "shu");
        assert_eq!(session.snapshot().preedit, "shu");
        assert_eq!(session.snapshot().candidates[0].text, "书");
        assert_eq!(
            session.snapshot().segments[0].kind,
            yivacy_types::SegmentKind::Exact
        );

        let result = session.handle(Action::Commit).expect("commit should work");
        assert_eq!(
            result.committed.as_ref().map(|commit| commit.text.as_str()),
            Some("书")
        );
        assert_eq!(result.snapshot.status, SnapshotStatus::Idle);
        assert!(result.snapshot.preedit.is_empty());
        assert!(result.snapshot.candidates.is_empty());
    }

    #[test]
    fn empty_input_cancel_and_repeated_reset_are_deterministic() {
        let engine = dictionary_engine();
        let mut session = engine.new_session();
        let empty = session
            .handle(Action::Backspace)
            .expect("empty backspace is a no-op");
        assert_eq!(empty.snapshot.preedit, "");
        let reset = session.handle(Action::Reset).expect("reset is idempotent");
        assert_eq!(reset.snapshot.status, SnapshotStatus::Idle);
        let cancelled = session
            .handle(Action::Cancel)
            .expect("cancel on idle is safe");
        assert_eq!(cancelled.snapshot.status, SnapshotStatus::Idle);
    }

    #[test]
    fn raw_input_fallback_and_late_actions_use_current_session_state() {
        let engine = dictionary_engine();
        let mut session = engine.new_session();
        type_code(&mut session, "zzq");
        assert_eq!(
            session.snapshot().candidates[0].source,
            CandidateSource::Fallback
        );
        assert_eq!(session.snapshot().candidates[0].text, "zzq");
        session
            .handle(Action::Backspace)
            .expect("a late key action applies to the current session");
        assert_eq!(session.snapshot().preedit, "zz");
    }

    #[test]
    fn rejected_actions_preserve_input_snapshot_and_learning() {
        let sink = Arc::new(RecordingSink::default());
        let engine = dictionary_engine().with_learning_sink(Arc::clone(&sink));
        let mut session = engine.new_session();
        type_code(&mut session, "shu");
        let snapshot = session.snapshot().clone();
        let input = session.input_for_test().clone();
        let next_id = session.candidate_learning_for_test().next_id();
        let unchanged = |session: &crate::session::Session| {
            assert_eq!(session.snapshot(), &snapshot);
            assert_eq!(*session.input_for_test(), input);
            assert_eq!(session.candidate_learning_for_test().next_id(), next_id);
            assert!(sink.0.lock().unwrap().is_empty());
        };

        assert_eq!(
            session.commit_candidate(u32::MAX).unwrap_err().code(),
            ErrorCode::CandidateOutOfRange
        );
        unchanged(&session);
        assert_eq!(
            session
                .handle(Action::CommitText(String::new()))
                .unwrap_err()
                .code(),
            ErrorCode::InvalidInput
        );
        unchanged(&session);

        session
            .candidate_learning_mut_for_test()
            .set_next_id_for_test(u32::MAX - 1);
        assert_eq!(
            session.handle(Action::Backspace).unwrap_err().code(),
            ErrorCode::ResourceLimit
        );
        assert_eq!(
            session.candidate_learning_for_test().next_id(),
            u32::MAX - 1
        );
        session
            .candidate_learning_mut_for_test()
            .set_next_id_for_test(next_id);
        unchanged(&session);

        let committed = session.commit_candidate(snapshot.candidates[0].id).unwrap();
        assert_eq!(committed.committed.unwrap().text, "书");
        assert_eq!(sink.0.lock().unwrap().len(), 1);
    }

    #[test]
    fn cursor_moves_reuse_candidates_and_return_independent_snapshots() {
        let mut session = dictionary_engine().new_session();
        type_code(&mut session, "shu");
        let before = session.snapshot().clone();
        let mut moved = session.handle(Action::MoveCursor { delta: -1 }).unwrap();
        assert_eq!(moved.snapshot.candidates, before.candidates);
        assert_eq!(moved.snapshot.cursor_utf16, 2);
        let current = session.snapshot().clone();
        moved.snapshot.candidates.clear();
        assert_eq!(session.snapshot(), &current);
        let committed = session.commit_candidate(before.candidates[0].id).unwrap();
        assert_eq!(committed.committed.unwrap().text, "书");
    }

    #[test]
    fn same_text_candidates_with_different_consumed_lengths_remain_selectable() {
        let engine = Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::from_syllables("你好", ["ni"], 100),
            DictionaryEntry::from_syllables("你好", ["ni", "hao"], 90),
            DictionaryEntry::from_syllables("好", ["hao"], 80),
        ]))
        .with_max_correction_edits(0);

        let mut partial = engine.new_session();
        type_code(&mut partial, "nihao");
        let candidates = &partial.snapshot().candidates;
        let partial_id = candidates
            .iter()
            .find(|candidate| candidate.text == "你好" && candidate.consumed_code_len == 2)
            .expect("the shorter selection should remain available")
            .id;
        let full_id = candidates
            .iter()
            .find(|candidate| candidate.text == "你好" && candidate.consumed_code_len == 5)
            .expect("the full-span selection should remain available")
            .id;
        assert_ne!(partial_id, full_id);
        assert_word_candidate_budget(candidates);

        let partial_result = partial
            .commit_candidate(partial_id)
            .expect("the shorter candidate should be selectable");
        assert!(partial_result.committed.is_none());
        assert_eq!(partial_result.snapshot.preedit, "你好hao");

        let mut full = engine.new_session();
        type_code(&mut full, "nihao");
        let full_id = full
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "你好" && candidate.consumed_code_len == 5)
            .expect("the full-span candidate should remain available")
            .id;
        let full_result = full
            .commit_candidate(full_id)
            .expect("the full-span candidate should be selectable");
        assert_eq!(full_result.committed.unwrap().text, "你好");
    }

    #[test]
    fn default_commit_skips_a_higher_ranked_correction() {
        let regular = Candidate {
            id: 1,
            text: "普通0".to_owned(),
            consumed_code_len: 5,
            code: "input".to_owned(),
            source: CandidateSource::Dictionary,
            score_q16: 64,
            attributes: Vec::new(),
            annotation: None,
        };
        let correction = Candidate {
            id: 100,
            text: "纠正0".to_owned(),
            score_q16: 65,
            attributes: vec![CandidateAttribute::Correction],
            ..regular.clone()
        };
        let combined =
            rank_final_candidates(vec![regular, correction], "input", &Default::default());
        assert_eq!(combined[0].text, "纠正0");
        assert_eq!(combined[1].text, "普通0");
        assert_eq!(
            crate::candidates::default_commit_candidate(&combined, 5)
                .map(|candidate| candidate.text.as_str()),
            Some("普通0")
        );
    }

    #[test]
    fn configured_correction_word_limit_reaches_the_final_candidate_list() {
        let dictionary = MemoryDictionary::new((0..20).map(|index| {
            DictionaryEntry::from_syllables(
                format!("{}好", char::from_u32(0x4e00 + index).unwrap()),
                ["ni", "hao"],
                100,
            )
        }));
        for limit in [0, 4, 8, 16] {
            let mut parameters = yivacy_rules::EngineParameters::default();
            parameters.pinyin.abbreviations.clear();
            parameters.decoder.max_correction_candidates = limit;
            let mut session = Engine::from_parameters(dictionary.clone(), parameters)
                .unwrap()
                .new_session();
            let result = session.handle(Action::InsertText("nuhao".into())).unwrap();
            assert_eq!(
                result
                    .snapshot
                    .candidates
                    .iter()
                    .filter(|candidate| {
                        candidate
                            .attributes
                            .contains(&CandidateAttribute::Correction)
                    })
                    .count(),
                limit
            );
        }
    }

    #[test]
    fn candidate_ids_are_monotonic_across_state_updates() {
        let engine = dictionary_engine();
        let mut session = engine.new_session();
        type_code(&mut session, "shu");
        let old_ids: Vec<_> = session
            .snapshot()
            .candidates
            .iter()
            .map(|candidate| candidate.id)
            .collect();
        session
            .handle(Action::Backspace)
            .expect("backspace should update code");
        let new_ids: Vec<_> = session
            .snapshot()
            .candidates
            .iter()
            .map(|candidate| candidate.id)
            .collect();
        assert!(new_ids
            .iter()
            .all(|id| *id > *old_ids.iter().max().unwrap()));
    }

    #[test]
    fn exact_full_code_matches_fill_the_word_candidate_budget() {
        for partial_entries in [
            vec![],
            vec![
                DictionaryEntry::from_syllables("书", ["shu"], 90),
                DictionaryEntry::from_syllables("服", ["fu"], 80),
            ],
        ] {
            let full_code_only = partial_entries.is_empty();
            let entries = (0..40)
                .map(|index| {
                    DictionaryEntry::from_syllables(
                        format!("匹配项{index}"),
                        ["shu", "fu"],
                        100 - index,
                    )
                })
                .chain(partial_entries);
            let engine = Engine::with_dictionary(MemoryDictionary::new(entries));
            let mut session = engine.new_session();
            type_code(&mut session, "shufu");

            let candidates = &session.snapshot().candidates;
            let direct_matches: Vec<_> = candidates
                .iter()
                .filter(|candidate| {
                    candidate.code == "shufu"
                        && candidate.consumed_code_len == 5
                        && candidate.text != "书服"
                })
                .collect();
            assert_eq!(
                direct_matches.len(),
                yivacy_rules::DecoderParameters::DEFAULT.max_word_candidates
            );
            assert_word_candidate_budget(candidates);
            if full_code_only {
                assert!(
                    candidates
                        .iter()
                        .all(|candidate| candidate.code == "shufu"
                            && candidate.consumed_code_len == 5)
                );
            }
            assert!(candidates[1..]
                .windows(2)
                .all(|pair| candidate_order(&pair[0], &pair[1]).is_le()));

            let selected = direct_matches.last().unwrap();
            let selected_id = selected.id;
            let selected_text = selected.text.clone();
            let committed = session
                .commit_candidate(selected_id)
                .expect("a full-code word candidate should commit")
                .committed
                .expect("commit result should be present");
            assert_eq!(committed.candidate_id, selected_id);
            assert_eq!(committed.text, selected_text);
        }
    }

    #[test]
    fn composed_candidates_share_the_word_budget_and_score_order() {
        let mut entries = Vec::new();
        entries.extend((0..8).map(|index| {
            DictionaryEntry::from_syllables(format!("左词{index}"), ["shu"], 100 - index)
        }));
        entries.extend((0..8).map(|index| {
            DictionaryEntry::from_syllables(format!("右词{index}"), ["fu"], 100 - index)
        }));
        let engine = Engine::with_dictionary(MemoryDictionary::new(entries));
        let mut session = engine.new_session();
        type_code(&mut session, "shufu");

        let candidates = &session.snapshot().candidates;
        let regular = candidates
            .iter()
            .filter(|candidate| {
                !candidate
                    .attributes
                    .contains(&CandidateAttribute::Correction)
            })
            .collect::<Vec<_>>();
        assert_word_candidate_budget(candidates);
        assert!(regular
            .get(1..)
            .unwrap_or_default()
            .windows(2)
            .all(|pair| candidate_order(pair[0], pair[1]).is_le()));
        assert!(candidates
            .iter()
            .any(|candidate| candidate.consumed_code_len == 5));
    }

    #[test]
    fn full_span_combinations_keep_their_learning_path() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("你", ["ni"], 10_000),
            DictionaryEntry::from_syllables("尼", ["ni"], 9_000),
            DictionaryEntry::from_syllables("好", ["hao"], 10_000),
            DictionaryEntry::from_syllables("号", ["hao"], 9_000),
        ]);
        let sink = Arc::new(RecordingSink::default());
        let engine = Engine::with_dictionary(dictionary)
            .with_max_correction_edits(0)
            .with_learning_sink(Arc::clone(&sink));
        let mut session = engine.new_session();
        type_code(&mut session, "nihao");

        let combinations = session
            .snapshot()
            .candidates
            .iter()
            .filter(|candidate| {
                candidate.consumed_code_len == 5 && candidate.text.chars().count() == 2
            })
            .collect::<Vec<_>>();
        assert!(!combinations.is_empty());
        let selected = *combinations.last().unwrap();
        let selected_id = selected.id;
        let selected_text = selected.text.clone();
        let committed = session
            .commit_candidate(selected_id)
            .expect("a full-span combination should be selectable");
        assert_eq!(
            committed
                .committed
                .expect("the full-span word should commit")
                .text,
            selected_text
        );
        let events = sink.0.lock().expect("sink should lock");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].token_path.len(), 2);
        assert_eq!(
            events[0]
                .token_path
                .iter()
                .map(|token| token.code.as_str())
                .collect::<Vec<_>>(),
            vec!["ni", "hao"]
        );
        assert_eq!(
            events[0]
                .token_path
                .iter()
                .map(|token| token.text.as_str())
                .collect::<String>(),
            selected_text
        );
        assert_eq!(
            events[0]
                .token_path
                .iter()
                .map(|token| token.reading.join("'"))
                .collect::<Vec<_>>(),
            vec!["ni", "hao"]
        );
    }

    #[test]
    fn high_scoring_short_combinations_compete_in_the_global_order() {
        let mut entries = (0..32)
            .map(|index| {
                DictionaryEntry::from_syllables(format!("偏低候选{index}"), ["ni"], 32 - index)
            })
            .collect::<Vec<_>>();
        entries.extend(
            ["甲", "丙", "戊", "庚", "壬", "子"]
                .map(|text| DictionaryEntry::from_syllables(text, ["ni"], 100_000)),
        );
        entries.extend(
            ["乙", "丁", "己", "辛", "癸", "丑"]
                .map(|text| DictionaryEntry::from_syllables(text, ["hao"], 100_000)),
        );
        let engine =
            engine_without_emoji(MemoryDictionary::new(entries)).with_max_correction_edits(0);
        let mut session = engine.new_session();
        type_code(&mut session, "nihao");

        let candidates = &session.snapshot().candidates;
        let short_combinations = candidates
            .iter()
            .filter(|candidate| {
                candidate.code == "nihao"
                    && candidate.consumed_code_len == 5
                    && candidate.text.chars().count() == 2
            })
            .count();
        let partial_words = candidates
            .iter()
            .filter(|candidate| candidate.code == "ni" && candidate.consumed_code_len < 5)
            .count();

        assert!(
            short_combinations >= 6,
            "all six high-scoring short combinations should survive"
        );
        assert!(
            partial_words < 32,
            "short combinations should displace lower-scoring partial words"
        );
        assert_word_candidate_budget(candidates);
        assert!(candidates
            .get(1..)
            .unwrap_or_default()
            .windows(2)
            .all(|pair| candidate_order(&pair[0], &pair[1]).is_le()));
    }

    #[test]
    fn single_vowel_syllable_exact_candidates_share_the_global_pool() {
        for word_weight in [100, 1_000_000] {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("的", ["de"], 100),
                DictionaryEntry::from_syllables("得", ["de"], 90),
                DictionaryEntry::from_syllables("德国", ["de"], word_weight),
                DictionaryEntry::from_syllables("第二", ["di", "er"], 1_000_000),
            ]);
            let engine = Engine::with_dictionary(dictionary);
            let mut session = engine.new_session();
            type_code(&mut session, "de");

            let candidates = &session.snapshot().candidates;
            for text in ["的", "得", "德国"] {
                assert!(
                    candidates.iter().any(|candidate| candidate.text == text),
                    "missing {text}, word_weight={word_weight}"
                );
            }
            assert!(!candidates.iter().any(|candidate| candidate.text == "第二"));
        }
    }

    #[test]
    fn learned_multi_character_terms_remain_available_for_single_vowel_syllables() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("的", ["de"], 100),
            DictionaryEntry::from_syllables("第二", ["di", "er"], 1),
        ]);
        let engine =
            Engine::with_dictionary(dictionary).with_learning_sink(Arc::new(PreferenceSink {
                code: Some("dier"),
                texts: &["第二"],
                bonus_q16: 1_000_000,
            }));
        let mut session = engine.new_session();
        type_code(&mut session, "de");

        let learned = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "第二")
            .expect("the learned phrase should remain selectable");
        assert!(!learned.attributes.contains(&CandidateAttribute::User));
    }

    #[test]
    fn explicit_apostrophe_keeps_abbreviation_segmentation_available() {
        let engine =
            Engine::with_dictionary(MemoryDictionary::new([DictionaryEntry::from_syllables(
                "第二",
                ["di", "er"],
                100,
            )]));
        let mut session = engine.new_session();
        type_code(&mut session, "d'e");

        assert!(session
            .snapshot()
            .candidates
            .iter()
            .any(|candidate| candidate.text == "第二"));
    }

    #[test]
    fn legacy_lue_and_nue_spellings_reach_canonical_dictionary_entries() {
        let engine = Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::from_syllables("略", ["lve"], 100),
            DictionaryEntry::from_syllables("掠", ["lve"], 90),
            DictionaryEntry::from_syllables("虐", ["nve"], 100),
        ]));
        let mut lue = engine.new_session();
        type_code(&mut lue, "lue");
        assert_eq!(lue.snapshot().preedit, "lue");
        assert!(lue
            .snapshot()
            .candidates
            .iter()
            .any(|candidate| candidate.text == "略"));
        assert!(lue
            .snapshot()
            .candidates
            .iter()
            .any(|candidate| candidate.text == "掠"));

        let mut nue = engine.new_session();
        type_code(&mut nue, "nue");
        assert!(nue
            .snapshot()
            .candidates
            .iter()
            .any(|candidate| candidate.text == "虐"));
    }

    #[test]
    fn uv_aliases_match_across_query_and_dictionary_spellings() {
        let engine = Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::from_syllables("去女", ["qu", "nve"], 100),
            DictionaryEntry::from_syllables("剧女", ["ju", "nve"], 90),
        ]));

        for (input, expected) in [
            ("qvnue", "去女"),
            ("qunve", "去女"),
            ("jvnue", "剧女"),
            ("junve", "剧女"),
        ] {
            let mut session = engine.new_session();
            type_code(&mut session, input);
            assert!(
                session
                    .snapshot()
                    .candidates
                    .iter()
                    .any(|candidate| candidate.text == expected),
                "{input}"
            );
        }
    }

    #[test]
    fn erased_spellings_no_longer_take_exact_lookup_from_initials() {
        let engine = Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::from_literal_code("噷", "hm", 100),
            DictionaryEntry::from_literal_code("呣", "m", 100),
            DictionaryEntry::from_literal_code("嗯", "n", 100),
            DictionaryEntry::from_literal_code("嗯", "ng", 100),
            DictionaryEntry::from_syllables("马", ["ma"], 50),
            DictionaryEntry::from_syllables("你", ["ni"], 50),
        ]));

        for (input, erased_text, expected_text) in [
            ("hm", "噷", None),
            ("m", "呣", Some("马")),
            ("n", "嗯", Some("你")),
            ("ng", "嗯", None),
        ] {
            let mut session = engine.new_session();
            type_code(&mut session, input);
            let candidates = &session.snapshot().candidates;
            assert!(!candidates
                .iter()
                .any(|candidate| candidate.text == erased_text));
            if let Some(expected_text) = expected_text {
                assert!(
                    candidates
                        .iter()
                        .any(|candidate| candidate.text == expected_text),
                    "{input}"
                );
            }
        }
    }

    #[test]
    fn possible_multi_syllable_inputs_keep_phrases_with_reduced_length_bonus() {
        let dictionary =
            MemoryDictionary::new([DictionaryEntry::from_syllables("西安", ["xi", "an"], 100)]);
        let unadjusted = yivacy_model::exact_candidates_with_analysis(
            &dictionary,
            &yivacy_model::SegmentationAnalysis::new(&dictionary, "xian", 0),
            8,
            |_| {},
            None,
        )
        .unwrap()[0]
            .score_q16;
        let engine = Engine::with_dictionary(dictionary);
        let mut session = engine.new_session();
        type_code(&mut session, "xian");

        let phrase = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "西安")
            .expect("the multi-syllable phrase should remain available");
        assert_eq!(phrase.score_q16, unadjusted - 4_096);
    }

    #[test]
    fn enter_commits_the_top_full_code_candidate_ahead_of_partial_candidates() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("我们", ["wo", "men"], 100),
            DictionaryEntry::from_syllables("我", ["wo"], 90),
            DictionaryEntry::from_syllables("去", ["qu"], 80),
            DictionaryEntry::from_syllables("我们去", ["wo", "men", "qu"], 1_000),
        ]);
        let engine = Engine::with_dictionary(dictionary);
        let mut session = engine.new_session();
        type_code(&mut session, "womenqu");
        assert_eq!(session.snapshot().candidates[0].text, "我们去");
        assert_eq!(session.snapshot().candidates[0].consumed_code_len, 7);
        assert!(session
            .snapshot()
            .candidates
            .iter()
            .any(|candidate| candidate.consumed_code_len == 7));

        let result = session.handle(Action::Commit).unwrap();
        assert_eq!(result.committed.unwrap().text, "我们去");
        assert_eq!(result.snapshot.status, SnapshotStatus::Idle);
    }

    #[test]
    fn full_span_single_character_candidate_still_commits_on_enter() {
        let engine =
            engine_without_emoji(MemoryDictionary::new([DictionaryEntry::from_syllables(
                "你",
                ["ni"],
                100,
            )]));
        let mut session = engine.new_session();
        type_code(&mut session, "ni");

        assert_eq!(session.snapshot().candidates.len(), 1);
        assert_eq!(session.snapshot().candidates[0].text, "你");
        assert_eq!(
            session.snapshot().candidates[0].consumed_code_len,
            session.input_for_test().len() as u16
        );

        let committed = session.handle(Action::Commit).unwrap();
        assert_eq!(committed.committed.unwrap().text, "你");
        assert_eq!(committed.snapshot.status, SnapshotStatus::Idle);
    }

    #[test]
    fn cascade_keeps_partial_candidates_until_the_suffix_is_filled() {
        let sink = Arc::new(RecordingSink::default());
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("我们", ["wo", "men"], 100),
            DictionaryEntry::from_syllables("我", ["wo"], 90),
            DictionaryEntry::from_syllables("去", ["qu"], 80),
            DictionaryEntry::from_syllables("你", ["ni"], 70),
            DictionaryEntry::from_syllables("我们去你", ["wo", "men", "qu", "ni"], 1_000),
        ]);
        let engine = Engine::with_dictionary(dictionary).with_learning_sink(Arc::clone(&sink));
        let mut session = engine.new_session();
        type_code(&mut session, "womenquni");

        let candidates = &session.snapshot().candidates;
        assert_word_candidate_budget(candidates);
        assert!(candidates
            .iter()
            .filter(|candidate| !candidate
                .attributes
                .contains(&CandidateAttribute::Correction))
            .collect::<Vec<_>>()
            .windows(2)
            .all(|pair| candidate_order(pair[0], pair[1]).is_le()));
        assert!(candidates
            .iter()
            .any(|candidate| { candidate.text == "我们" && candidate.consumed_code_len == 5 }));
        assert!(candidates
            .iter()
            .any(|candidate| candidate.text == "我" && candidate.consumed_code_len == 2));

        let word_id = candidates
            .iter()
            .find(|candidate| candidate.text == "我们" && candidate.consumed_code_len == 5)
            .unwrap()
            .id;
        let word = session
            .commit_candidate(word_id)
            .expect("word selection should advance");
        assert_eq!(word.committed, None);
        assert_eq!(word.snapshot.preedit, "我们quni");
        assert_eq!(word.snapshot.cursor_utf16, 6);
        assert_eq!(word.snapshot.segments[0].start, 2);
        assert_eq!(word.snapshot.segments[0].end, 4);
        assert_eq!(word.snapshot.status, SnapshotStatus::CandidateVisible);
        assert!(sink.0.lock().unwrap().is_empty());

        let character_id = word
            .snapshot
            .candidates
            .iter()
            .find(|candidate| candidate.text == "去" && candidate.consumed_code_len == 2)
            .expect("the suffix should have a character choice")
            .id;
        let character = session
            .commit_candidate(character_id)
            .expect("character selection should advance");
        assert_eq!(character.committed, None);
        assert_eq!(character.snapshot.preedit, "我们去ni");
        assert_eq!(character.snapshot.cursor_utf16, 5);
        assert!(sink.0.lock().unwrap().is_empty());

        let sentence_id = character
            .snapshot
            .candidates
            .iter()
            .find(|candidate| candidate.text == "你" && candidate.consumed_code_len == 2)
            .expect("the remaining input should have a full-span result")
            .id;
        let committed = session
            .commit_candidate(sentence_id)
            .expect("full-span selection should finish the composition");
        assert_eq!(committed.committed.as_ref().unwrap().text, "我们去你");
        assert_eq!(committed.snapshot.status, SnapshotStatus::Idle);
        assert_eq!(committed.snapshot.preedit, "");
        let events = sink.0.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].code, "womenquni");
        assert_eq!(events[0].text, "我们去你");
    }

    #[test]
    fn backspace_at_residual_start_restores_the_latest_partial_selection() {
        let engine = Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::from_syllables("我们", ["wo", "men"], 100),
            DictionaryEntry::from_syllables("我", ["wo"], 90),
            DictionaryEntry::from_syllables("你", ["ni"], 80),
        ]));
        let mut session = engine.new_session();
        type_code(&mut session, "womenni");
        let word_id = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "我们" && candidate.consumed_code_len == 5)
            .unwrap()
            .id;
        session.commit_candidate(word_id).unwrap();
        assert_eq!(session.snapshot().preedit, "我们ni");

        session.handle(Action::MoveCursor { delta: -2 }).unwrap();
        assert_eq!(session.snapshot().cursor_utf16, 2);
        let restored = session.handle(Action::Backspace).unwrap();
        assert_eq!(restored.snapshot.preedit, "womenni");
        assert_eq!(restored.snapshot.cursor_utf16, 5);
        assert!(session.candidates_current());

        let word_id = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "我们" && candidate.consumed_code_len == 5)
            .unwrap()
            .id;
        session.commit_candidate(word_id).unwrap();
        let cancelled = session.handle(Action::Cancel).unwrap();
        assert_eq!(cancelled.snapshot.preedit, "");
        assert_eq!(cancelled.snapshot.status, SnapshotStatus::Idle);
        assert!(cancelled.snapshot.candidates.is_empty());
    }

    #[test]
    fn learning_sink_receives_only_successful_commit_events() {
        let sink = Arc::new(RecordingSink::default());
        let engine = dictionary_engine().with_learning_sink(Arc::clone(&sink));
        let mut session = engine.new_session();
        type_code(&mut session, "shu");
        assert!(sink.0.lock().expect("sink lock should work").is_empty());
        session.handle(Action::Commit).expect("commit should work");
        let events = sink.0.lock().expect("sink lock should work");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].code, "shu");
        assert_eq!(events[0].text, "书");
        assert!(!events[0].permanent);
    }

    #[test]
    fn default_and_explicit_full_commits_share_cleanup_and_learning() {
        for partial in [false, true] {
            let mut results = Vec::new();
            let mut events = Vec::new();
            for explicit in [false, true] {
                let sink = Arc::new(RecordingSink::default());
                let engine = Engine::with_dictionary(MemoryDictionary::new([
                    DictionaryEntry::from_syllables("你", ["ni"], 100),
                    DictionaryEntry::from_syllables("好", ["hao"], 100),
                    DictionaryEntry::from_syllables("你好", ["ni", "hao"], 200),
                ]))
                .with_learning_sink(Arc::clone(&sink));
                let mut session = engine.new_session();
                type_code(&mut session, "nihao");
                if partial {
                    let id = session
                        .snapshot()
                        .candidates
                        .iter()
                        .find(|candidate| {
                            candidate.text == "你" && candidate.consumed_code_len == 2
                        })
                        .unwrap()
                        .id;
                    assert!(session.commit_candidate(id).unwrap().committed.is_none());
                }
                let id = crate::candidates::default_commit_candidate(
                    &session.snapshot().candidates,
                    session.input_for_test().len(),
                )
                .unwrap()
                .id;
                let cancellation = Arc::new(AtomicBool::new(false));
                let _query = session
                    .prepare_candidate_query(Arc::clone(&cancellation))
                    .unwrap();
                let revision = session.revision_for_test();
                let next_id = session.candidate_learning_for_test().next_id();
                let result = if explicit {
                    session
                        .select_candidate_deferred_with_suffix_for_test(id, "😀")
                        .unwrap()
                } else {
                    session.commit_with_suffix_for_test("😀").unwrap()
                };
                assert_eq!(result.committed.as_ref().unwrap().text, "你好😀");
                assert!(session.input_for_test().is_empty());
                assert!(session.selected_text_for_test().is_empty());
                assert!(session.selected_code_for_test().is_empty());
                assert!(session.selection_history_len_for_test() == 0);
                assert!(session.candidate_learning_for_test().entries().is_empty());
                assert!(session.analysis_cache_for_test().is_none());
                assert!(session.candidates_current());
                assert_eq!(session.revision_for_test(), revision + 1);
                assert_eq!(session.candidate_learning_for_test().next_id(), next_id);
                assert!(cancellation.load(Ordering::Acquire));
                assert!(!session.has_refresh_cancellation_for_test());
                let recorded = sink.0.lock().unwrap();
                assert_eq!(recorded.len(), 1);
                assert_eq!(recorded[0].text, "你好");
                assert_eq!(recorded[0].code, "nihao");
                assert_eq!(recorded[0].permanent, partial);
                assert_eq!(
                    recorded[0].selection_signals.len(),
                    if partial { 2 } else { 1 }
                );
                results.push(result);
                events.push(recorded[0].clone());
            }
            assert_eq!(results[0], results[1]);
            assert_eq!(events[0], events[1]);
        }
    }

    #[test]
    fn selected_text_commits_after_the_remaining_code_is_deleted() {
        for delete_at_cursor in [false, true] {
            let sink = Arc::new(RecordingSink::default());
            let engine = Engine::with_dictionary(MemoryDictionary::new([
                DictionaryEntry::from_syllables("你", ["ni"], 100),
                DictionaryEntry::from_syllables("好", ["hao"], 100),
            ]))
            .with_learning_sink(Arc::clone(&sink));
            let mut session = engine.new_session();
            type_code(&mut session, "nihao");
            let selected = session
                .snapshot()
                .candidates
                .iter()
                .find(|candidate| candidate.text == "你" && candidate.consumed_code_len == 2)
                .unwrap()
                .clone();
            session.commit_candidate(selected.id).unwrap();
            if delete_at_cursor {
                session.handle(Action::MoveCursor { delta: -3 }).unwrap();
            }
            for _ in 0..3 {
                session
                    .handle(if delete_at_cursor {
                        Action::Delete
                    } else {
                        Action::Backspace
                    })
                    .unwrap();
            }
            assert!(session.input_for_test().is_empty());
            assert_eq!(session.snapshot().preedit, "你");
            assert!(session.snapshot().candidates.is_empty());
            assert_eq!(session.selection_history_len_for_test(), 1);
            let next_id = session.candidate_learning_for_test().next_id();
            let result = session.commit_with_suffix_for_test("，").unwrap();
            let commit = result.committed.unwrap();
            assert_eq!(commit.text, "你，");
            assert_eq!(commit.source, selected.source);
            assert_eq!(commit.candidate_id, selected.id);
            assert_eq!(session.candidate_learning_for_test().next_id(), next_id);
            assert_eq!(result.snapshot.status, SnapshotStatus::Idle);
            assert!(session.selection_history_len_for_test() == 0);
            let events = sink.0.lock().unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0].code, "ni");
            assert_eq!(events[0].text, "你");
            assert!(events[0].permanent);
            assert_eq!(events[0].selection_signals.len(), 1);
            assert_eq!(events[0].token_path.len(), 1);
            assert_eq!(events[0].token_path[0].text, "你");
        }
    }

    #[test]
    fn full_commit_suffix_overflow_preserves_state_and_pending_query() {
        for explicit in [false, true] {
            let sink = Arc::new(RecordingSink::default());
            let engine = dictionary_engine().with_learning_sink(Arc::clone(&sink));
            let mut session = engine.new_session();
            type_code(&mut session, "shu");
            let id = crate::candidates::default_commit_candidate(&session.snapshot().candidates, 3)
                .unwrap()
                .id;
            let cancellation = Arc::new(AtomicBool::new(false));
            let _query = session
                .prepare_candidate_query(Arc::clone(&cancellation))
                .unwrap();
            let snapshot = session.snapshot().clone();
            let input = session.input_for_test().clone();
            let paths = session.candidate_learning_for_test().entries().clone();
            let revision = session.revision_for_test();
            let next_id = session.candidate_learning_for_test().next_id();
            let suffix = "😀".repeat(512);
            let error = if explicit {
                session
                    .select_candidate_deferred_with_suffix_for_test(id, &suffix)
                    .unwrap_err()
            } else {
                session.commit_with_suffix_for_test(&suffix).unwrap_err()
            };
            assert_eq!(error.code(), ErrorCode::ResourceLimit);
            assert_eq!(*session.snapshot(), snapshot);
            assert_eq!(*session.input_for_test(), input);
            assert_eq!(session.candidate_learning_for_test().entries(), &paths);
            assert_eq!(session.revision_for_test(), revision);
            assert_eq!(session.candidate_learning_for_test().next_id(), next_id);
            assert!(session.candidates_current());
            assert!(!cancellation.load(Ordering::Acquire));
            assert!(session.refresh_cancellation_ptr_eq_for_test(&cancellation));
            assert!(sink.0.lock().unwrap().is_empty());
            session.commit_candidate(id).unwrap();
            assert_eq!(sink.0.lock().unwrap().len(), 1);
        }
    }

    #[test]
    fn literal_text_commits_do_not_learn_but_fallback_candidates_still_do() {
        let sink = Arc::new(RecordingSink::default());
        let engine = dictionary_engine().with_learning_sink(Arc::clone(&sink));
        let mut session = engine.new_session();

        let symbol = session
            .handle(Action::CommitText("，".to_owned()))
            .expect("literal symbol should commit");
        assert_eq!(symbol.committed.unwrap().text, "，");
        assert!(sink.0.lock().expect("sink lock should work").is_empty());

        type_code(&mut session, "shu");
        let literal_composition = session
            .handle(Action::CommitText("shu，".to_owned()))
            .expect("literal composition should commit");
        assert_eq!(literal_composition.committed.unwrap().text, "shu，");
        assert!(sink.0.lock().expect("sink lock should work").is_empty());

        type_code(&mut session, "xyz");
        let fallback = session
            .handle(Action::Commit)
            .expect("fallback candidate should commit");
        assert_eq!(
            fallback.committed.unwrap().source,
            CandidateSource::Fallback
        );
        let events = sink.0.lock().expect("sink lock should work");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].code, "xyz");
        assert_eq!(events[0].text, "xyz");
    }

    #[test]
    fn learning_event_combines_partial_selection_and_final_decoded_path() {
        let sink = Arc::new(RecordingSink::default());
        let engine = Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::from_syllables("中", ["zhong"], 100),
            DictionaryEntry::from_syllables("国", ["guo"], 100),
            DictionaryEntry::from_syllables("中国", ["zhong", "guo"], 100),
        ]))
        .with_learning_sink(Arc::clone(&sink));
        let mut session = engine.new_session();
        type_code(&mut session, "zhongguo");
        let first_word = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "中" && candidate.consumed_code_len == 5)
            .expect("the first word should be selectable")
            .id;
        session
            .commit_candidate(first_word)
            .expect("partial word selection should extend composition");
        let final_word = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "国")
            .expect("the suffix word should be available")
            .id;
        session
            .commit_candidate(final_word)
            .expect("the suffix word should commit");

        let events = sink.0.lock().expect("sink lock should work");
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].token_path,
            vec![
                LearningToken {
                    code: "zhong".to_owned(),
                    text: "中".to_owned(),
                    reading: vec!["zhong".to_owned()],
                },
                LearningToken {
                    code: "guo".to_owned(),
                    text: "国".to_owned(),
                    reading: vec!["guo".to_owned()],
                },
            ]
        );
        assert!(events[0].permanent);
    }

    #[test]
    fn reordered_short_word_candidate_keeps_its_decoded_learning_path() {
        let sink = Arc::new(RecordingSink::default());
        let engine = Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::from_syllables("你", ["ni"], 100),
            DictionaryEntry::from_syllables("好", ["hao"], 100),
            DictionaryEntry::from_syllables("泥好", ["ni", "hao"], 100_000),
        ]))
        .with_max_correction_edits(0)
        .with_learning_sink(Arc::clone(&sink));
        let mut session = engine.new_session();
        type_code(&mut session, "nihao");

        let candidates = &session.snapshot().candidates;
        let decoded_sentence = candidates
            .iter()
            .find(|candidate| candidate.text == "你好" && candidate.consumed_code_len == 5)
            .expect("decoded short word combination should be available");
        assert!(decoded_sentence.id > candidates[0].id);
        let selected_id = decoded_sentence.id;
        session
            .commit_candidate(selected_id)
            .expect("the reordered sentence should commit");

        let events = sink.0.lock().expect("sink lock should work");
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].text, "你好");
        assert_eq!(
            events[0].token_path,
            vec![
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
            ]
        );
    }

    struct FixedContextScore;

    impl ContextScoreSnapshot for FixedContextScore {
        fn score_q16(&self, previous_word: &str, next_word: &str) -> i32 {
            if previous_word == "你" && next_word == "好" {
                50_000
            } else {
                0
            }
        }
    }

    #[derive(Default)]
    struct EmptyRankingSnapshot {
        calls: AtomicUsize,
        index: yivacy_types::LearnedWordIndex,
    }

    impl EmptyRankingSnapshot {
        fn record_call(&self) {
            self.calls.fetch_add(1, Ordering::Relaxed);
        }
    }

    impl ContextScoreSnapshot for EmptyRankingSnapshot {
        fn has_ranking_data(&self) -> bool {
            false
        }

        fn score_q16(&self, _previous_word: &str, _next_word: &str) -> i32 {
            self.record_call();
            0
        }

        fn score_context_q16(&self, _history: &[String], _next_word: &str) -> i32 {
            self.record_call();
            0
        }

        fn word_preference_q16(&self, _word: &str) -> i32 {
            self.record_call();
            0
        }

        fn phrase_bonus_q16(&self, _code: &str, _text: &str) -> i32 {
            self.record_call();
            0
        }

        fn learned_word_index(&self) -> &yivacy_types::LearnedWordIndex {
            self.record_call();
            &self.index
        }
    }

    #[derive(Default)]
    struct EmptyRankingSink {
        snapshot: Arc<EmptyRankingSnapshot>,
        events: Mutex<Vec<LearningEvent>>,
    }

    impl LearningSink for EmptyRankingSink {
        fn record(&self, event: LearningEvent) -> bool {
            self.events
                .lock()
                .expect("sink lock should work")
                .push(event);
            true
        }

        fn context_score_snapshot(&self) -> Option<Arc<dyn ContextScoreSnapshot>> {
            Some(self.snapshot.clone())
        }
    }

    #[test]
    fn empty_user_snapshot_skips_scoring_without_changing_selected_context_or_learning_paths() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("甲", ["ni"], 100),
            DictionaryEntry::from_syllables("乙", ["hao"], 100),
            DictionaryEntry::from_syllables("丙", ["hao"], 150),
        ]);
        let baseline_engine =
            Engine::with_dictionary(dictionary.clone()).with_max_correction_edits(0);
        let sink = Arc::new(EmptyRankingSink::default());
        let optimized_engine = Engine::with_dictionary(dictionary)
            .with_max_correction_edits(0)
            .with_learning_sink(Arc::clone(&sink));
        let mut baseline = baseline_engine.new_session();
        let mut optimized = optimized_engine.new_session();
        type_code(&mut baseline, "nihao");
        type_code(&mut optimized, "nihao");
        assert_eq!(optimized.snapshot(), baseline.snapshot());

        let prefix_id = |session: &crate::session::Session| {
            session
                .snapshot()
                .candidates
                .iter()
                .find(|candidate| candidate.text == "甲" && candidate.consumed_code_len == 2)
                .expect("the leading word should be selectable")
                .id
        };
        baseline
            .commit_candidate(prefix_id(&baseline))
            .expect("baseline prefix should commit");
        optimized
            .commit_candidate(prefix_id(&optimized))
            .expect("optimized prefix should commit");
        assert_eq!(optimized.snapshot(), baseline.snapshot());

        let final_id = |session: &crate::session::Session| {
            session
                .snapshot()
                .candidates
                .iter()
                .find(|candidate| candidate.text == "乙")
                .expect("the suffix word should be available")
                .id
        };
        optimized
            .commit_candidate(final_id(&optimized))
            .expect("final word should commit");
        assert_eq!(sink.snapshot.calls.load(Ordering::Relaxed), 0);
        assert_eq!(
            sink.events.lock().expect("sink lock should work")[0].token_path,
            vec![
                LearningToken {
                    code: "ni".to_owned(),
                    text: "甲".to_owned(),
                    reading: vec!["ni".to_owned()],
                },
                LearningToken {
                    code: "hao".to_owned(),
                    text: "乙".to_owned(),
                    reading: vec!["hao".to_owned()],
                },
            ]
        );
    }

    #[test]
    fn learned_bigram_changes_the_first_ambiguous_sentence_candidate() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("你", ["ni"], 100),
            DictionaryEntry::from_syllables("我", ["ni"], 100),
            DictionaryEntry::from_syllables("好", ["hao"], 100),
            DictionaryEntry::from_syllables("们", ["hao"], 100),
        ]);
        let baseline = Engine::with_dictionary(dictionary.clone());
        let mut no_history = baseline.new_session();
        type_code(&mut no_history, "nihao");
        let baseline_first = no_history.snapshot().candidates[0].text.clone();

        let learned =
            baseline.with_learning_sink(Arc::new(SnapshotSink(Arc::new(FixedContextScore))));
        let mut with_history = learned.new_session();
        type_code(&mut with_history, "nihao");

        assert_eq!(baseline_first, "你们");
        assert_eq!(with_history.snapshot().candidates[0].text, "你好");

        let context_disabled = Engine::from_parameters(dictionary, {
            let mut parameters = EngineParameters::default();
            parameters.ranking.user_context_weight_percent = 0;
            parameters
        })
        .expect("engine should create")
        .with_learning_sink(Arc::new(SnapshotSink(Arc::new(FixedContextScore))));
        let mut without_context_weight = context_disabled.new_session();
        type_code(&mut without_context_weight, "nihao");
        assert_eq!(
            without_context_weight.snapshot().candidates[0].text,
            baseline_first
        );
    }

    #[test]
    fn corrected_sentences_follow_the_user_context_weight() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("你", ["ni"], 100),
            DictionaryEntry::from_syllables("我", ["ni"], 100),
            DictionaryEntry::from_syllables("好", ["hao"], 100),
            DictionaryEntry::from_syllables("们", ["hao"], 100),
        ]);
        for (weight, expected) in [(0, "你们"), (20, "你好")] {
            let engine = Engine::from_parameters(dictionary.clone(), {
                let mut parameters = EngineParameters::default();
                parameters.ranking.user_context_weight_percent = weight;
                parameters
            })
            .expect("engine should create")
            .with_learning_sink(Arc::new(SnapshotSink(Arc::new(FixedContextScore))));
            let mut session = engine.new_session();
            type_code(&mut session, "mihao");
            let corrected = session
                .snapshot()
                .candidates
                .iter()
                .find(|candidate| {
                    candidate
                        .attributes
                        .contains(&CandidateAttribute::Correction)
                })
                .expect("a corrected sentence should be available");
            assert_eq!(corrected.text, expected);
        }
    }

    #[test]
    fn learning_bonus_reorders_equal_code_candidates() {
        let sink = Arc::new(PreferenceSink {
            code: None,
            texts: &["书"],
            bonus_q16: 4_096,
        });
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("树", ["shu"], 20),
            DictionaryEntry::from_syllables("书", ["shu"], 20),
        ]);
        let engine = Engine::with_dictionary(dictionary).with_learning_sink(Arc::clone(&sink));
        let mut session = engine.new_session();
        type_code(&mut session, "shu");
        assert_eq!(session.snapshot().candidates[0].text, "书");
    }

    #[test]
    fn partial_prefix_candidates_cover_and_commit_the_typed_input() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("中", ["zhong"], 5_000),
            DictionaryEntry::from_syllables("重", ["zhong"], 8_000),
        ]);
        let engine = Engine::with_dictionary(dictionary);
        let mut session = engine.new_session();
        type_code(&mut session, "zho");
        assert_eq!(session.snapshot().candidates[0].text, "重");
        assert_eq!(
            session.snapshot().segments[0].kind,
            yivacy_types::SegmentKind::Partial
        );
        let result = session
            .handle(Action::Commit)
            .expect("a full-span prefix recall should commit on Enter");
        assert_eq!(result.committed.expect("commit result").text, "重");
        assert_eq!(result.snapshot.status, SnapshotStatus::Idle);
    }

    #[test]
    fn abbreviation_inputs_recall_and_commit_hello() {
        let dictionary = MemoryDictionary::new([DictionaryEntry::from_syllables(
            "你好",
            ["ni", "hao"],
            332_885,
        )]);
        let engine = Engine::with_dictionary(dictionary);
        for input in ["nh", "nhao"] {
            let mut session = engine.new_session();
            type_code(&mut session, input);
            assert_eq!(session.snapshot().candidates[0].text, "你好");
            assert_eq!(
                session.snapshot().candidates[0].attributes,
                vec![CandidateAttribute::Abbreviation]
            );
            let result = session
                .handle(Action::Commit)
                .expect("abbreviation candidate should commit");
            assert_eq!(result.committed.expect("commit result").text, "你好");
        }
    }

    #[test]
    fn canonical_shorthand_reading_is_available_when_committing() {
        let sink = Arc::new(RecordingSink::default());
        let engine =
            Engine::with_dictionary(MemoryDictionary::new([DictionaryEntry::from_syllables(
                "你好",
                ["ni", "hao"],
                332_885,
            )]))
            .with_learning_sink(Arc::clone(&sink));
        let mut session = engine.new_session();
        type_code(&mut session, "nh");
        let candidate_id = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "你好")
            .expect("the shorthand candidate should be available")
            .id;

        session
            .commit_candidate(candidate_id)
            .expect("the shorthand candidate should commit");
        let events = sink.0.lock().expect("sink should lock");
        assert_eq!(events.len(), 1);
        let reading = events[0]
            .token_path
            .iter()
            .flat_map(|token| token.reading.iter().map(String::as_str))
            .collect::<Vec<_>>();
        assert_eq!(reading, vec!["ni", "hao"]);
    }

    #[test]
    fn complete_pinyin_sentence_outranks_colliding_abbreviation() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("输入", ["shu", "ru"], 10_000),
            DictionaryEntry::from_syllables("法", ["fa"], 10_000),
            DictionaryEntry::from_literal_code("输入方案", "shurufangan", 1_000_000),
        ]);
        let engine = Engine::with_dictionary(dictionary).with_max_correction_edits(0);
        let mut session = engine.new_session();
        type_code(&mut session, "shurufa");

        let candidates = &session.snapshot().candidates;
        let sentence_rank = candidates
            .iter()
            .position(|candidate| candidate.text == "输入法")
            .expect("complete pinyin should decode the phrase");
        let abbreviation_rank = candidates
            .iter()
            .position(|candidate| candidate.text == "输入方案")
            .expect("the colliding shorthand candidate should remain available");
        assert!(sentence_rank < abbreviation_rank);
    }

    #[test]
    fn retroflex_digraph_abbreviations_recall_city() {
        let engine =
            Engine::with_dictionary(MemoryDictionary::new([DictionaryEntry::from_syllables(
                "城市",
                ["cheng", "shi"],
                100,
            )]));
        for input in ["chsh", "ch'sh"] {
            let mut session = engine.new_session();
            type_code(&mut session, input);
            let candidate = session
                .snapshot()
                .candidates
                .iter()
                .find(|candidate| candidate.text == "城市")
                .expect("two-letter retroflex initials should recall the word");
            assert_eq!(candidate.attributes, vec![CandidateAttribute::Abbreviation]);
        }
    }

    #[test]
    fn shorthand_collision_and_literal_prefix_keep_distinct_completion_scores() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_literal_code("働", "xx", 100),
            DictionaryEntry::from_syllables("学习", ["xue", "xi"], 1_000_000),
            DictionaryEntry::from_literal_code("精确码", "xyl", 100),
            DictionaryEntry::from_literal_code("前缀补全", "xylophone", 1_000_000),
        ]);
        let engine = Engine::with_dictionary(dictionary);

        let mut shorthand = engine.new_session();
        type_code(&mut shorthand, "xx");
        let literal = shorthand
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "働")
            .expect("the literal-code candidate should be available");
        let abbreviated = shorthand
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "学习")
            .expect("the complete shorthand candidate should be available");
        assert!(abbreviated
            .attributes
            .contains(&CandidateAttribute::Abbreviation));
        assert!(
            abbreviated.score_q16 > literal.score_q16,
            "a complete shorthand match must keep its own score"
        );

        let mut prefix = engine.new_session();
        type_code(&mut prefix, "xyl");
        let exact = prefix
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "精确码")
            .expect("the complete literal code should be available");
        let completion = prefix
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "前缀补全")
            .expect("the literal-code prefix completion should be available");
        assert_eq!(completion.code, "xylophone");
        assert!(completion.score_q16 < exact.score_q16);
    }

    #[test]
    fn mixed_initial_and_exact_paths_share_one_deduplicated_candidate_list() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables(
                "今天吃什么",
                ["jin", "tian", "chi", "shen", "me"],
                500_000,
            ),
            DictionaryEntry::from_syllables("当年也是", ["dang", "nian", "ye", "shi"], 300_000),
            DictionaryEntry::from_syllables("电脑艺术", ["dian", "nao", "yi", "shu"], 400_000),
            DictionaryEntry::from_literal_code("精确候选", "nhao", 1_000),
            DictionaryEntry::from_syllables("你好", ["ni", "hao"], 1_000),
        ]);
        let engine = Engine::with_dictionary(dictionary);

        for (input, expected) in [
            ("jtchishenme", vec!["今天吃什么"]),
            ("dnys", vec!["当年也是", "电脑艺术"]),
            ("nhao", vec!["精确候选", "你好"]),
            ("nihao", vec!["你好"]),
        ] {
            let mut session = engine.new_session();
            type_code(&mut session, input);
            let candidates = &session.snapshot().candidates;
            for text in expected {
                assert!(
                    candidates.iter().any(|candidate| candidate.text == text),
                    "{text} should be recalled for {input}"
                );
            }
            assert_word_candidate_budget(candidates);
            assert_eq!(
                candidates
                    .iter()
                    .map(|candidate| { (candidate.consumed_code_len, candidate.text.as_str(),) })
                    .collect::<BTreeSet<_>>()
                    .len(),
                candidates.len(),
                "candidate text should be deduplicated for {input}"
            );
            if input == "nhao" {
                assert!(candidates
                    .iter()
                    .any(|candidate| candidate.text == "精确候选"));
                assert!(candidates.iter().any(|candidate| candidate
                    .attributes
                    .contains(&CandidateAttribute::Abbreviation)));
            }
        }
    }

    #[test]
    fn exact_full_code_word_remains_available_with_longer_prefix_continuations() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("我去", ["wo", "qu"], 10),
            DictionaryEntry::from_syllables(
                "我却用它来寻找光明",
                [
                    "wo", "que", "yong", "ta", "lai", "xun", "zhao", "guang", "ming",
                ],
                1_000_000,
            ),
            DictionaryEntry::from_syllables(
                "我去上班了",
                ["wo", "qu", "shang", "ban", "le"],
                1_000_000,
            ),
        ]);
        let engine = Engine::with_dictionary(dictionary);
        let mut session = engine.new_session();
        type_code(&mut session, "woqu");

        let candidates = &session.snapshot().candidates;
        let exact = candidates
            .iter()
            .find(|candidate| candidate.text == "我去")
            .expect("the exact full-code word should remain available");
        assert_eq!(exact.consumed_code_len, 4);
        let prefix = candidates
            .iter()
            .find(|candidate| candidate.text == "我却用它来寻找光明")
            .expect("the longer prefix continuation should remain available");
        assert_eq!(prefix.consumed_code_len, 4);
        assert!(
            candidates
                .iter()
                .position(|candidate| candidate.text == "我去")
                .unwrap()
                < candidates
                    .iter()
                    .position(|candidate| candidate.text == "我却用它来寻找光明")
                    .unwrap()
        );
    }

    #[test]
    fn single_token_completion_competes_for_the_word_candidate_budget() {
        let mut entries = (0..32)
            .map(|index| {
                DictionaryEntry::from_syllables(
                    format!("完整词{index}"),
                    ["ni", "ha"],
                    10_000 - index,
                )
            })
            .collect::<Vec<_>>();
        entries.push(DictionaryEntry::from_syllables(
            "你好",
            ["ni", "hao"],
            1_000_000,
        ));
        let engine = Engine::with_dictionary(MemoryDictionary::new(entries));
        let mut session = engine.new_session();
        type_code(&mut session, "niha");

        let candidates = &session.snapshot().candidates;
        for index in 0..31 {
            let text = format!("完整词{index}");
            assert!(
                candidates.iter().any(|candidate| {
                    candidate.text == text
                        && candidate.code == "niha"
                        && candidate.consumed_code_len == 4
                }),
                "full-span direct word {text} should remain available"
            );
        }
        assert!(!candidates
            .iter()
            .any(|candidate| candidate.text == "完整词31"));
        assert_eq!(
            candidates
                .iter()
                .filter(|candidate| candidate.text.chars().count() > 1)
                .count(),
            yivacy_rules::DecoderParameters::DEFAULT.max_word_candidates
        );
        let best_direct_score = candidates
            .iter()
            .filter(|candidate| candidate.code == "niha" && candidate.consumed_code_len == 4)
            .map(|candidate| candidate.score_q16)
            .max()
            .expect("the direct candidates should remain available");
        let completion = candidates
            .iter()
            .find(|candidate| candidate.text == "你好")
            .expect("the completion should compete in the unified candidate pool");
        assert_eq!(completion.code, "nihao");
        assert_eq!(completion.consumed_code_len, 4);
        assert!(completion.score_q16 < best_direct_score);
    }

    #[test]
    fn low_ranked_leading_character_on_later_page_keeps_partial_selection_flow() {
        let mut entries = (0..40)
            .map(|index| {
                DictionaryEntry::from_syllables(
                    format!("完整词{index}"),
                    ["ni", "ha"],
                    10_000 - index,
                )
            })
            .collect::<Vec<_>>();
        entries.extend([
            DictionaryEntry::from_syllables("你", ["ni"], 1),
            DictionaryEntry::from_syllables("好", ["hao"], 100),
        ]);
        let engine =
            Engine::with_dictionary(MemoryDictionary::new(entries)).with_max_correction_edits(0);
        let mut session = engine.new_session();
        type_code(&mut session, "niha");

        let candidates = &session.snapshot().candidates;
        let leading_character = candidates
            .iter()
            .find(|candidate| candidate.text == "你" && candidate.consumed_code_len == 2)
            .expect("the low-ranked leading character should remain available");
        let leading_character_id = leading_character.id;
        let position = candidates
            .iter()
            .position(|candidate| candidate.id == leading_character_id)
            .unwrap();
        assert!(position >= yivacy_rules::DecoderParameters::DEFAULT.max_word_candidates);

        let selected = session
            .commit_candidate(leading_character_id)
            .expect("the later-page leading character should be selectable");
        assert!(selected.committed.is_none());
        assert_eq!(selected.snapshot.preedit, "你ha");
        type_code(&mut session, "o");
        let committed = session
            .handle(Action::Commit)
            .expect("the suffix should be submittable");
        assert_eq!(committed.committed.expect("commit result").text, "你好");
    }

    #[test]
    fn one_letter_input_keeps_single_characters_and_word_order() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("我", ["wo"], 10),
            DictionaryEntry::from_syllables("我们", ["wo", "men"], 100_000),
            DictionaryEntry::from_syllables("哇", ["wa"], 20),
            DictionaryEntry::from_syllables(
                "哇的一声哭出来",
                ["wa", "de", "yi", "sheng", "ku", "chu", "lai"],
                1_000_000,
            ),
        ]);
        let engine = engine_without_emoji(dictionary);
        let mut session = engine.new_session();
        type_code(&mut session, "w");

        let candidates = &session.snapshot().candidates;
        assert!(!candidates.is_empty());
        assert!(candidates.iter().any(|candidate| candidate.text == "我"));
        assert!(candidates.iter().any(|candidate| candidate.text == "哇"));
        assert_word_candidate_budget(candidates);
        assert!(candidates
            .windows(2)
            .all(|pair| candidate_order(&pair[0], &pair[1]).is_le()));
    }

    #[test]
    fn runtime_prefers_semantic_sentence_path_with_weak_dictionary_weights() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("今天", ["jin", "tian"], 6_600),
            DictionaryEntry::from_syllables("今天是", ["jin", "tian", "shi"], 1_306),
            DictionaryEntry::from_syllables("是", ["shi"], 8_440),
            DictionaryEntry::from_syllables("你", ["ni"], 6_968),
            DictionaryEntry::from_syllables("你的", ["ni", "de"], 1_400),
            DictionaryEntry::from_syllables("的", ["de"], 8_888),
            DictionaryEntry::from_syllables("进", ["jin"], 7_347),
            DictionaryEntry::from_syllables("天", ["tian"], 7_542),
        ]);
        let engine = Engine::with_dictionary(dictionary);
        let mut session = engine.new_session();
        type_code(&mut session, "jintianshinide");
        assert_eq!(session.snapshot().candidates[0].text, "今天是你的");
    }

    #[test]
    fn runtime_uses_beam_for_complete_multi_entry_input() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("词", ["ci"], 10),
            DictionaryEntry::from_syllables("界", ["jie"], 20),
        ]);
        let engine = Engine::with_dictionary(dictionary);
        let mut session = engine.new_session();
        type_code(&mut session, "cijie");
        assert_eq!(session.snapshot().candidates[0].text, "词界");
        assert_eq!(
            session.snapshot().candidates[0].source,
            CandidateSource::Dictionary
        );
        let result = session
            .handle(Action::Commit)
            .expect("beam candidate should commit");
        assert_eq!(result.committed.expect("commit event").text, "词界");
    }

    #[test]
    fn attached_octagram_model_reranks_multi_entry_paths() {
        use std::path::PathBuf;
        use std::sync::atomic::{AtomicU64, Ordering};

        static NEXT_GRAM: AtomicU64 = AtomicU64::new(1);

        struct TemporaryGrammar(PathBuf);

        impl Drop for TemporaryGrammar {
            fn drop(&mut self) {
                let _ = std::fs::remove_file(&self.0);
            }
        }

        fn grammar_for_甲乙() -> Vec<u8> {
            // Octagram encodes these two CJK characters as [b5, 32, 8e, 59].
            // A one-key Darts trie with offset 1 at each node stores a 30.0
            // collocation value for 甲乙.
            let key = [0xb5u8, 0x32, 0x8e, 0x59];
            let mut array = vec![1u32 << 10];
            let mut base = 0u32;
            for (index, byte) in key.iter().copied().enumerate() {
                let transition_base = if index == 0 { base ^ 1 } else { base };
                let target = transition_base ^ u32::from(byte);
                let next_base = target ^ 1;
                let required = usize::try_from(target.max(next_base)).unwrap();
                if array.len() <= required {
                    array.resize(required + 1, 0);
                }
                array[target as usize] =
                    (1 << 10) | u32::from(byte) | if index + 1 == key.len() { 1 << 8 } else { 0 };
                base = next_base;
            }
            let required = usize::try_from(base).unwrap();
            if array.len() <= required {
                array.resize(required + 1, 0);
            }
            array[required] = 300_000;

            let mut bytes = vec![0u8; 44];
            const FORMAT: &[u8] = b"Rime::Grammar/1.0";
            bytes[..FORMAT.len()].copy_from_slice(FORMAT);
            bytes[36..40].copy_from_slice(&(array.len() as u32).to_le_bytes());
            bytes[40..44].copy_from_slice(&4i32.to_le_bytes());
            for unit in array {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
            bytes
        }

        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("甲", ["a"], 100),
            DictionaryEntry::from_literal_code("乙", "b", 100),
            DictionaryEntry::from_literal_code("丙", "b", 150),
        ]);
        let mut baseline = Engine::with_dictionary(dictionary.clone()).new_session();
        type_code(&mut baseline, "ab");
        assert_eq!(baseline.snapshot().candidates[0].text, "甲丙");

        let path = std::env::temp_dir().join(format!(
            "yivacy-runtime-octagram-{}-{}.gram",
            std::process::id(),
            NEXT_GRAM.fetch_add(1, Ordering::Relaxed)
        ));
        let _temporary = TemporaryGrammar(path.clone());
        std::fs::write(&path, grammar_for_甲乙()).expect("grammar fixture should be written");
        let model = Arc::new(
            yivacy_model::OctagramModel::open(&path).expect("grammar fixture should validate"),
        );
        let mut ranked = Engine::with_dictionary(dictionary.clone())
            .with_octagram_model(Arc::clone(&model))
            .new_session();
        type_code(&mut ranked, "ab");

        assert_eq!(ranked.snapshot().candidates[0].text, "甲乙");
        assert_eq!(
            ranked.snapshot().candidates[0].attributes,
            vec![CandidateAttribute::Gram]
        );

        let mut whole_input = Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::from_syllables("甲", ["jia"], 100),
            DictionaryEntry::from_syllables("乙", ["yi"], 100),
            DictionaryEntry::from_syllables("已", ["yi"], 150),
            DictionaryEntry::from_syllables("假意", ["jia", "yi"], 1),
        ]))
        .with_octagram_model(Arc::clone(&model))
        .new_session();
        type_code(&mut whole_input, "jiayi");
        assert_eq!(whole_input.snapshot().candidates[0].text, "甲乙");
        assert_eq!(
            whole_input.snapshot().candidates[0].attributes,
            vec![CandidateAttribute::Gram]
        );
        assert!(whole_input
            .snapshot()
            .candidates
            .iter()
            .any(|candidate| candidate.text == "假意" && candidate.consumed_code_len == 5));

        let empty_sink = Arc::new(EmptyRankingSink::default());
        let mut ranked_with_empty_snapshot = Engine::with_dictionary(dictionary)
            .with_octagram_model(model)
            .with_learning_sink(Arc::clone(&empty_sink))
            .new_session();
        type_code(&mut ranked_with_empty_snapshot, "ab");
        assert_eq!(ranked_with_empty_snapshot.snapshot(), ranked.snapshot());
        assert_eq!(empty_sink.snapshot.calls.load(Ordering::Relaxed), 0);
    }

    #[derive(Default)]
    struct ContextHistoryRecorder {
        calls: Mutex<Vec<(Vec<String>, String)>>,
    }

    impl ContextScoreSnapshot for ContextHistoryRecorder {
        fn score_q16(&self, _previous_word: &str, _next_word: &str) -> i32 {
            0
        }

        fn score_context_q16(&self, history: &[String], next_word: &str) -> i32 {
            self.calls
                .lock()
                .expect("context call recorder should lock")
                .push((history.to_vec(), next_word.to_owned()));
            if history.last().is_some_and(|word| word == "你") {
                match next_word {
                    "好" => 160_000,
                    "好吧" => 240_000,
                    _ => 0,
                }
            } else {
                0
            }
        }
    }

    #[test]
    fn selected_word_context_scores_remaining_exact_and_prefix_rows_and_resets_after_commit() {
        let recorder = Arc::new(ContextHistoryRecorder::default());
        let engine = engine_without_emoji(MemoryDictionary::new(
            [
                DictionaryEntry::from_syllables("你", ["ni"], 9_000),
                DictionaryEntry::from_syllables("好", ["hao"], 9_000),
                DictionaryEntry::from_syllables("号", ["hao"], 9_000),
                DictionaryEntry::from_syllables("好吧", ["hao", "ba"], 9_000),
            ]
            .into_iter()
            .chain((0..20).map(|index| {
                DictionaryEntry::from_syllables(format!("补全{index}"), ["hao", "ba"], 20_000)
            })),
        ))
        .with_max_correction_edits(0)
        .with_learning_sink(Arc::new(SnapshotSink(Arc::clone(&recorder))));

        let mut partial = engine.new_session();
        type_code(&mut partial, "nihao");
        let original_candidates = partial
            .snapshot()
            .candidates
            .iter()
            .map(|candidate| {
                (
                    candidate.text.clone(),
                    candidate.score_q16,
                    candidate.consumed_code_len,
                )
            })
            .collect::<Vec<_>>();
        let selected_you = partial
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "你" && candidate.consumed_code_len == 2)
            .expect("the leading character should be selectable")
            .id;
        recorder
            .calls
            .lock()
            .expect("context call recorder should lock")
            .clear();
        partial
            .commit_candidate(selected_you)
            .expect("partial word selection should refresh the suffix");

        let remaining = &partial.snapshot().candidates;
        let exact_good = remaining
            .iter()
            .find(|candidate| candidate.text == "好")
            .expect("the exact suffix word should remain available");
        let exact_competitor = remaining
            .iter()
            .find(|candidate| candidate.text == "号")
            .expect("the homophonic exact suffix should remain available");
        assert!(exact_good.score_q16 > exact_competitor.score_q16);
        assert!(remaining.iter().any(|candidate| candidate.text == "好吧"));
        let calls = recorder
            .calls
            .lock()
            .expect("context call recorder should lock");
        assert!(calls
            .iter()
            .any(|(history, next)| history == &["你"] && next == "好"));
        assert!(calls
            .iter()
            .any(|(history, next)| history == &["你"] && next == "好吧"));
        drop(calls);

        partial.handle(Action::MoveCursor { delta: -3 }).unwrap();
        partial.handle(Action::Backspace).unwrap();
        assert_eq!(partial.snapshot().preedit, "nihao");
        assert_eq!(
            partial
                .snapshot()
                .candidates
                .iter()
                .map(|candidate| (
                    candidate.text.clone(),
                    candidate.score_q16,
                    candidate.consumed_code_len
                ))
                .collect::<Vec<_>>(),
            original_candidates
        );

        let mut whole = engine.new_session();
        type_code(&mut whole, "nihao");
        let committed = whole
            .handle(Action::Commit)
            .expect("whole composition should commit");
        assert_eq!(committed.committed.expect("commit result").text, "你好");
        recorder
            .calls
            .lock()
            .expect("context call recorder should lock")
            .clear();
        type_code(&mut whole, "hao");
        assert!(recorder
            .calls
            .lock()
            .expect("context call recorder should lock")
            .iter()
            .all(|(history, _)| history.is_empty()));
    }

    #[test]
    fn normal_nihao_survives_correction_score_cutoff_and_remains_default_commit() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("你", ["ni"], 10_000),
            DictionaryEntry::from_syllables("米", ["mi"], 9_000),
            DictionaryEntry::from_syllables("好", ["hao"], 10_000),
            DictionaryEntry::from_syllables("你好", ["ni", "hao"], 10_000),
        ]);

        let engine = Engine::with_dictionary(dictionary).with_max_correction_edits(1);
        let mut session = engine.new_session();
        type_code(&mut session, "nihao");
        let candidates = &session.snapshot().candidates;
        assert!(candidates.iter().any(|candidate| {
            candidate.text == "你好"
                && usize::from(candidate.consumed_code_len) == "nihao".len()
                && !candidate
                    .attributes
                    .contains(&CandidateAttribute::Correction)
        }));
        assert!(!candidates.iter().any(|candidate| {
            candidate.text == "米好"
                && candidate
                    .attributes
                    .contains(&CandidateAttribute::Correction)
        }));

        let committed = session
            .handle(Action::Commit)
            .expect("default commit should work");
        assert_eq!(committed.committed.expect("commit result").text, "你好");
    }

    struct LateWordPreference;

    impl ContextScoreSnapshot for LateWordPreference {
        fn score_q16(&self, _previous_word: &str, _next_word: &str) -> i32 {
            0
        }

        fn word_preference_q16(&self, word: &str) -> i32 {
            if word == "目标" {
                500_000
            } else {
                0
            }
        }
    }

    #[test]
    fn snapshot_preference_can_promote_an_edge_outside_static_top_32_into_the_beam() {
        let mut entries = (0..40)
            .map(|index| {
                DictionaryEntry::from_syllables(format!("候选{index}"), ["ni"], 10_000 - index)
            })
            .collect::<Vec<_>>();
        entries.extend([
            DictionaryEntry::from_syllables("目标", ["ni"], 1),
            DictionaryEntry::from_syllables("词", ["hao"], 9_000),
        ]);
        let dictionary = MemoryDictionary::new(entries);
        let static_rank = dictionary
            .lookup("ni", usize::MAX)
            .position(|entry| entry.text() == "目标")
            .expect("the target word should be in the dictionary");
        assert!(
            static_rank >= 32,
            "fixture target should begin outside top 32"
        );

        let baseline = Engine::with_dictionary(dictionary).with_max_correction_edits(0);
        let mut unboosted = baseline.new_session();
        type_code(&mut unboosted, "nihao");
        assert!(!unboosted
            .snapshot()
            .candidates
            .iter()
            .any(|candidate| candidate.text == "目标词"));

        let engine =
            baseline.with_learning_sink(Arc::new(SnapshotSink(Arc::new(LateWordPreference))));
        let mut boosted = engine.new_session();
        type_code(&mut boosted, "nihao");
        assert!(boosted
            .snapshot()
            .candidates
            .iter()
            .any(|candidate| { candidate.text == "目标词" }));
    }

    #[test]
    fn merged_direct_word_keeps_the_beams_word_level_learning_path() {
        let sink = Arc::new(RecordingSink::default());
        let engine = Engine::with_dictionary(MemoryDictionary::new([
            DictionaryEntry::from_syllables("你", ["ni"], 9_000),
            DictionaryEntry::from_syllables("好", ["hao"], 9_000),
            DictionaryEntry::from_syllables("你好", ["ni", "hao"], 1),
        ]))
        .with_max_correction_edits(0)
        .with_learning_sink(Arc::clone(&sink));
        let mut session = engine.new_session();
        type_code(&mut session, "nihao");

        let matching = session
            .snapshot()
            .candidates
            .iter()
            .filter(|candidate| candidate.text == "你好" && candidate.consumed_code_len == 5)
            .count();
        assert_eq!(matching, 1, "direct and beam rows should merge");
        session
            .handle(Action::Commit)
            .expect("merged direct candidate should commit");
        let events = sink.0.lock().expect("sink lock should work");
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].token_path,
            vec![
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
            ]
        );
    }

    #[test]
    fn insertion_deletion_and_cursor_never_split_utf8() {
        let mut input = InputBuffer::default();
        input
            .apply(&Action::Key(KeyStroke::text('你')))
            .expect("key should be accepted");
        input
            .apply(&Action::Key(KeyStroke::text('😀')))
            .expect("key should be accepted");
        assert_eq!(input.cursor_utf16(), 3);
        input.move_cursor(-1);
        input.backspace();
        assert_eq!(input.as_string(), "😀");
        input.delete();
        assert!(input.is_empty());
    }

    #[test]
    fn non_printable_and_host_shortcuts_are_not_consumed() {
        let mut input = InputBuffer::default();
        let ctrl_a = KeyStroke {
            unicode: Some('a'),
            modifiers: KeyModifiers(KeyModifiers::CONTROL),
            ..KeyStroke::default()
        };
        assert!(!input
            .apply(&Action::Key(ctrl_a))
            .expect("shortcut should be ignored"));
        assert!(!input
            .apply(&Action::Key(KeyStroke::default()))
            .expect("non-text key should be ignored"));
        assert!(input.is_empty());
    }

    #[test]
    fn full_pinyin_length_limit_is_enforced_before_mutation() {
        let mut input = InputBuffer::default();
        for _ in 0..64 {
            input
                .apply(&Action::Key(KeyStroke::text('a')))
                .expect("each of the first 64 characters should fit");
        }
        assert_eq!(input.as_string().chars().count(), 64);
        assert!(input.apply(&Action::Key(KeyStroke::text('a'))).is_err());
        assert_eq!(input.as_string().chars().count(), 64);
    }

    #[test]
    fn prefix_consumption_and_undo_preserve_the_raw_cursor() {
        let mut input = InputBuffer::default();
        for key in "womenni".chars() {
            input
                .apply(&Action::Key(KeyStroke::text(key)))
                .expect("key should be accepted");
        }
        input.move_cursor(-2);
        assert_eq!(input.consume_prefix(5).as_deref(), Some("women"));
        assert_eq!(input.as_string(), "ni");
        assert_eq!(input.cursor(), 0);
        input.prepend("women").expect("restored code should fit");
        assert_eq!(input.as_string(), "womenni");
        assert_eq!(input.cursor(), 5);
    }

    #[test]
    fn prepend_rejects_restoration_past_the_input_limit() {
        let mut input = InputBuffer::default();
        input
            .apply(&Action::InsertText("a".repeat(64)))
            .expect("the input limit should fit");

        assert_eq!(
            input.prepend("ni").unwrap_err().code(),
            ErrorCode::InputTooLong
        );
        assert_eq!(input.as_string().chars().count(), 64);
    }

    #[test]
    fn emoji_resource_overrides_code_groups_and_rejects_invalid_entries() {
        let builtin = r#"[
        {"codes":["kaixin","gaoxing"],"emoji":"😊","label":"开心"},
        {"codes":["kaixin"],"emoji":"😄","label":"大笑"},
        {"codes":["manyi"],"emoji":"🙂"}
    ]"#;
        let user = r#"[
        {"codes":["kaixin"],"emoji":"🥳","label":"用户词条"},
        {"codes":["kaixin"],"emoji":"🎉","label":"用户第二项"},
        {"codes":["xin"],"emoji":"✨"}
    ]"#;
        let table = EmojiTable::from_json(builtin, Some(user)).unwrap();
        assert_eq!(
            table
                .lookup("kaixin")
                .iter()
                .map(|value| value.emoji.as_str())
                .collect::<Vec<_>>(),
            ["🥳", "🎉"]
        );
        assert_eq!(
            table.lookup("kai'xin")[0].label.as_deref(),
            Some("用户词条")
        );
        assert_eq!(table.lookup("gaoxing")[0].emoji, "😊");
        assert_eq!(table.lookup("manyi")[0].emoji, "🙂");
        assert_eq!(table.lookup("xin")[0].emoji, "✨");
        assert_eq!(
            table.codes().map(|(code, _)| code).collect::<Vec<_>>(),
            ["gaoxing", "kaixin", "manyi", "xin"]
        );

        for invalid in [
            r#"[{"codes":["kaixin"],"emoji":"🙂"},{"codes":["kaixin"],"emoji":"🙂"}]"#,
            r#"[{"codes":["kaixin","kaixin"],"emoji":"🙂"}]"#,
            r#"[{"codes":["kai'xin","kaixin"],"emoji":"🙂"}]"#,
            r#"[{"codes":[],"emoji":"🙂"}]"#,
            r#"[{"codes":[""],"emoji":"🙂"}]"#,
            r#"[{"codes":["开心"],"emoji":"🙂"}]"#,
            r#"[{"codes":["kaixin"],"emoji":""}]"#,
            &format!(r#"[{{"codes":["kaixin"],"emoji":"{}"}}]"#, "🙂".repeat(257)),
            r#"[{"words":["kaixin"],"emoji":"🙂"}]"#,
        ] {
            assert_eq!(
                EmojiTable::from_json(invalid, None).unwrap_err().code(),
                ErrorCode::Parse
            );
        }
    }

    #[test]
    fn builtin_emoji_table_keeps_representative_codes_labels_and_unique_pairs() {
        let table = EmojiTable::builtin();
        for (code, emoji, label) in [
            ("kaixin", "😊", Some("开心")),
            ("dianzan", "👍", Some("拇指向上")),
            ("chengxuyuan", "🧑‍💻", Some("程序员")),
            ("zhongguo", "🇨🇳", Some("中国")),
            ("jinghao", "#️⃣", Some("井号")),
            ("shi", "🔟", Some("十")),
            ("zhang", "📈", Some("涨")),
            ("koko", "🈁", Some("ココ")),
            ("xianggang", "🇭🇰", Some("中国香港特别行政区")),
            (
                "sugelan",
                "\u{1f3f4}\u{e0067}\u{e0062}\u{e0073}\u{e0063}\u{e0074}\u{e007f}",
                Some("苏格兰"),
            ),
        ] {
            let value = table
                .lookup(code)
                .iter()
                .find(|value| value.emoji == emoji)
                .unwrap_or_else(|| panic!("missing Emoji {emoji} for code {code}"));
            assert_eq!(value.label.as_deref(), label, "{code}");
        }

        // Descriptive codes must not duplicate the short code that now owns the glyph.
        for obsolete in [
            "anjianjinghao",
            "anjianxinghao",
            "xianggangqi",
            "xianggangguoqi",
            "qushixiangshangdetubiao",
        ] {
            assert!(table.lookup(obsolete).is_empty(), "{obsolete}");
        }

        // A code may map to several Emoji, never to the same one twice.
        let mut pairs = BTreeSet::new();
        let mut toned = BTreeSet::new();
        for (code, values) in table.codes() {
            for value in values {
                assert!(
                    pairs.insert((code, value.emoji.as_str())),
                    "duplicate entry {code} {}",
                    value.emoji
                );
                if value
                    .emoji
                    .chars()
                    .any(|character| matches!(u32::from(character), 0x1f3fb..=0x1f3ff))
                {
                    toned.insert(value.emoji.as_str());
                }
            }
        }
        assert_eq!(toned, BTreeSet::from(["🧑🏻", "🧑🏿"]));
    }

    #[test]
    fn opencc_uses_one_complete_candidate_conversion_and_reuses_embedded_dictionary() {
        let converter = CandidateTextConverter::new();
        for (input, profile, expected) in [
            ("头发", OpenCcProfile::Unchanged, "头发"),
            ("头发", OpenCcProfile::S2t, "頭髮"),
            ("喜悦", OpenCcProfile::S2t, "喜悅"),
            ("喜悦", OpenCcProfile::S2hk, "喜悦"),
            ("软件", OpenCcProfile::S2twp, "軟體"),
            ("軟體", OpenCcProfile::Tw2sp, "软件"),
            ("頭髮", OpenCcProfile::T2s, "头发"),
        ] {
            let text = converter.convert(input, profile);
            assert_eq!(text, expected, "{profile:?}");
        }
        for profile in OpenCcProfile::ALL {
            assert!(
                !converter.convert("汉字", profile).is_empty(),
                "{profile:?}"
            );
        }
    }

    #[test]
    fn emoji_lookup_requires_an_exact_flattened_code_and_leaves_ordinary_candidates_unchanged() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("开心", ["kai", "xin"], 10_000),
            DictionaryEntry::from_syllables("开新", ["kai", "xin"], 9_000),
            DictionaryEntry::from_syllables("开", ["kai"], 8_000),
            DictionaryEntry::from_syllables("心", ["xin"], 8_000),
        ]);
        let table = r#"[{"codes":["kaixin"],"emoji":"😊","label":"开心"}]"#;
        let config = ExtensionConfig {
            opencc_profile: OpenCcProfile::S2t,
            ..ExtensionConfig::default()
        };
        for (input, expected_emoji) in [
            ("kaixin", true),
            ("kai'xin", true),
            ("kx", false),
            ("kaix", false),
            ("kaixn", false),
        ] {
            let mut session =
                engine_with_emoji_json(dictionary.clone(), table, config).new_session();
            type_code(&mut session, input);
            let generated = emoji_candidate(&session);
            assert_eq!(
                generated.is_some(),
                expected_emoji,
                "unexpected Emoji for {input}"
            );

            let normal = Engine::with_dictionary(dictionary.clone()).with_extension_config(
                ExtensionConfig {
                    emoji_enabled: false,
                    ..config
                },
            );
            let mut normal = normal.new_session();
            type_code(&mut normal, input);
            let ordinary = |session: &crate::session::Session| {
                session
                    .snapshot()
                    .candidates
                    .iter()
                    .filter(|candidate| candidate.source != CandidateSource::Generated)
                    .map(|candidate| {
                        (
                            candidate.text.clone(),
                            candidate.source,
                            candidate.consumed_code_len,
                            candidate.score_q16,
                            candidate.attributes.clone(),
                            candidate.annotation.clone(),
                        )
                    })
                    .collect::<Vec<_>>()
            };
            assert_eq!(
                ordinary(&session),
                ordinary(&normal),
                "ordinary candidates changed for {input}"
            );
            if let Some(generated) = generated {
                assert_eq!(generated.text, "😊");
                assert_eq!(generated.score_q16, 0);
                assert_eq!(
                    usize::from(generated.consumed_code_len),
                    input.chars().count()
                );
                let metadata = session.candidate_metadata(generated.id).unwrap();
                assert_eq!(metadata.canonical_text, "😊");
                assert_eq!(metadata.learning_policy, LearningPolicy::Skip);
                let actual_position = session
                    .snapshot()
                    .candidates
                    .iter()
                    .position(|candidate| candidate.id == generated.id)
                    .unwrap();
                assert_eq!(actual_position, ordinary(&normal).len().min(2));
            }
            for candidate in &session.snapshot().candidates {
                assert!(session
                    .candidate_learning_for_test()
                    .entries()
                    .contains_key(&candidate.id));
            }
        }
    }

    #[test]
    fn learned_prefix_bound_matches_unbounded_custom_snapshot() {
        struct PreferredCompletion(bool);

        impl ContextScoreSnapshot for PreferredCompletion {
            fn score_q16(&self, _previous_word: &str, _next_word: &str) -> i32 {
                0
            }

            fn phrase_bonus_q16(&self, code: &str, text: &str) -> i32 {
                if code == "zhangza" && text == "学习词" {
                    500_000
                } else {
                    0
                }
            }

            fn prefix_user_score_upper_bound_q16(
                &self,
                _history: &[String],
                prefix: &str,
                _weight_percent: u8,
            ) -> Option<i32> {
                self.0.then(|| {
                    if "zhangza".starts_with(prefix) {
                        500_000
                    } else {
                        0
                    }
                })
            }
        }

        let entries = ["张", "章", "掌", "长", "丈", "障", "涨", "仗"]
            .into_iter()
            .map(|text| DictionaryEntry::from_syllables(text, ["zhang"], 100_000))
            .chain((0..256).map(|index| {
                DictionaryEntry::from_literal_code(format!("低频{index}"), "zhangra", 1)
            }))
            .chain((0..24).map(|index| {
                DictionaryEntry::from_literal_code(format!("高频{index}"), "zhangda", 100_000)
            }))
            .chain([DictionaryEntry::from_literal_code(
                "学习词",
                "zhangza",
                2_000,
            )]);
        let engine = Engine::with_dictionary(MemoryDictionary::new(entries));
        let mut bounded = engine
            .clone()
            .with_learning_sink(Arc::new(SnapshotSink(Arc::new(PreferredCompletion(true)))))
            .new_session();
        let mut exhaustive = engine
            .with_learning_sink(Arc::new(SnapshotSink(Arc::new(PreferredCompletion(false)))))
            .new_session();
        type_code(&mut bounded, "zhang");
        type_code(&mut exhaustive, "zhang");
        assert_eq!(bounded.snapshot(), exhaustive.snapshot());
        assert!(bounded
            .snapshot()
            .candidates
            .iter()
            .any(|row| row.text == "学习词"));
    }

    #[test]
    fn bounded_prefix_matches_context_search_after_display_deduplication() {
        let dictionary = MemoryDictionary::new(
            ["發", "发", "張", "掌", "甲", "乙", "丙", "丁", "戊", "己"]
                .into_iter()
                .enumerate()
                .map(|(index, text)| {
                    DictionaryEntry::from_syllables(text, ["zhang"], 100_000 - index as i32)
                })
                .chain((0..192).map(|index| {
                    DictionaryEntry::from_literal_code(
                        format!("补全{index}"),
                        if index < 20 { "zhangda" } else { "zhangde" },
                        if index < 20 { 2_000 } else { 1 },
                    )
                }))
                .chain([DictionaryEntry::from_syllables("展", ["zhan"], 200)]),
        );
        let config = ExtensionConfig {
            emoji_enabled: true,
            opencc_profile: OpenCcProfile::T2s,
        };
        let engine =
            engine_with_emoji_json(dictionary, r#"[{"codes":["zhang"],"emoji":"张"}]"#, config);
        let reference = engine
            .clone()
            .with_learning_sink(Arc::new(SnapshotSink(Arc::new(FixedContextScore))));
        let mut indexed = engine.new_session();
        let mut exhaustive = reference.new_session();
        for letter in "zhang".chars() {
            let action = Action::InsertText(letter.to_string());
            indexed.handle(action.clone()).unwrap();
            exhaustive.handle(action).unwrap();
            assert_eq!(indexed.snapshot(), exhaustive.snapshot(), "after {letter}");
        }
        let candidates = &indexed.snapshot().candidates;
        assert_eq!(
            candidates
                .iter()
                .filter(|candidate| candidate.text == "发" && candidate.consumed_code_len == 5)
                .count(),
            1
        );
        assert!(candidates.iter().any(|candidate| {
            candidate.source == CandidateSource::Generated && candidate.text == "张"
        }));
        assert_eq!(
            indexed.handle(Action::Commit).unwrap(),
            exhaustive.handle(Action::Commit).unwrap(),
        );
    }

    #[test]
    fn emoji_lookup_is_independent_of_dictionary_opencc_collisions() {
        let table = r#"[{"codes":["kaixin"],"emoji":"😊"}]"#;
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("開心", ["kai", "xin"], 100_000),
            DictionaryEntry::from_syllables("开心", ["kai", "xin"], 1_000),
        ]);
        let config = ExtensionConfig {
            emoji_enabled: true,
            opencc_profile: OpenCcProfile::S2t,
        };
        let collision = engine_with_emoji_json(dictionary, table, config);
        let mut session = collision.new_session();
        type_code(&mut session, "kaixin");
        let generated =
            emoji_candidate(&session).expect("code lookup should survive display collision");
        assert_eq!(generated.text, "😊");
        assert_eq!(
            session
                .candidate_metadata(generated.id)
                .unwrap()
                .canonical_text,
            "😊"
        );

        assert_eq!(
            session
                .snapshot()
                .candidates
                .iter()
                .filter(|candidate| {
                    candidate.text == "開心" && candidate.consumed_code_len == 6
                })
                .count(),
            1
        );
    }

    #[test]
    fn emoji_candidates_are_independent_of_dictionary_rows_and_keep_source_order() {
        let table = r#"[
        {"codes":["kaixin"],"emoji":"😊","label":"开心"},
        {"codes":["kaixin"],"emoji":"😄","label":"大笑"}
    ]"#;
        let sink = Arc::new(RecordingSink::default());
        let resources = Arc::new(ExtensionResources::new(
            EmojiTable::from_json(table, None).unwrap(),
            ModeRegistry::new(),
        ));
        let engine =
            Engine::with_dictionary(MemoryDictionary::new(std::iter::empty::<DictionaryEntry>()))
                .with_extension_resources(resources, ExtensionConfig::default())
                .with_learning_sink(Arc::clone(&sink));

        let mut default_commit = engine.new_session();
        type_code(&mut default_commit, "kaixin");
        let candidates = &default_commit.snapshot().candidates;
        assert_eq!(candidates.len(), 3);
        assert_eq!(candidates[0].source, CandidateSource::Fallback);
        assert_eq!(candidates[0].text, "kaixin");
        assert_eq!(candidates[1].source, CandidateSource::Generated);
        assert_eq!(candidates[1].text, "😊");
        assert_eq!(candidates[2].source, CandidateSource::Generated);
        assert_eq!(candidates[2].text, "😄");
        assert_eq!(candidates[1].score_q16, 0);
        assert_eq!(candidates[2].score_q16, 0);
        for candidate in &candidates[1..] {
            let metadata = default_commit.candidate_metadata(candidate.id).unwrap();
            assert_eq!(metadata.canonical_text, candidate.text);
            assert!(metadata.token_path.is_empty());
            assert_eq!(metadata.learning_policy, LearningPolicy::Skip);
        }
        assert_eq!(
            default_commit
                .handle(Action::Commit)
                .unwrap()
                .committed
                .unwrap()
                .text,
            "kaixin"
        );
        assert!(sink
            .0
            .lock()
            .unwrap()
            .iter()
            .all(|event| event.text == "kaixin"));
        sink.0.lock().unwrap().clear();

        let mut explicit = engine.new_session();
        type_code(&mut explicit, "kaixin");
        let emoji_id = explicit.snapshot().candidates[2].id;
        assert_eq!(
            explicit
                .commit_candidate(emoji_id)
                .unwrap()
                .committed
                .unwrap()
                .text,
            "😄"
        );
        assert!(sink.0.lock().unwrap().is_empty());

        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("开心", ["kai", "xin"], 10_000),
            DictionaryEntry::from_syllables("开新", ["kai", "xin"], 9_000),
            DictionaryEntry::from_syllables("开", ["kai"], 8_000),
            DictionaryEntry::from_syllables("心", ["xin"], 8_000),
        ]);
        let mut ordinary = configured_engine(
            dictionary.clone(),
            ExtensionConfig {
                emoji_enabled: false,
                ..ExtensionConfig::default()
            },
        )
        .new_session();
        type_code(&mut ordinary, "kaixin");
        let insertion = ordinary.snapshot().candidates.len().min(2);

        let mut with_emojis =
            engine_with_emoji_json(dictionary, table, ExtensionConfig::default()).new_session();
        type_code(&mut with_emojis, "kaixin");
        assert_eq!(with_emojis.snapshot().candidates[insertion].text, "😊");
        assert_eq!(with_emojis.snapshot().candidates[insertion + 1].text, "😄");
        assert_eq!(
            with_emojis.snapshot().candidates[insertion..insertion + 2]
                .iter()
                .map(|candidate| candidate.source)
                .collect::<Vec<_>>(),
            [CandidateSource::Generated, CandidateSource::Generated]
        );
    }

    #[test]
    fn existing_emoji_output_is_replaced_once_by_a_generated_skip_candidate_after_final_ids() {
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("😊", ["ni"], 10_000),
            DictionaryEntry::from_syllables("泥", ["ni"], 8_000),
        ]);
        let table = r#"[{"codes":["ni"],"emoji":"😊","label":"联想"}]"#;
        let engine = engine_with_emoji_json(dictionary.clone(), table, ExtensionConfig::default());
        let mut session = engine.new_session();
        type_code(&mut session, "ni");
        let visible_emoji = session
            .snapshot()
            .candidates
            .iter()
            .filter(|candidate| candidate.text == "😊")
            .collect::<Vec<_>>();
        assert_eq!(visible_emoji.len(), 1);
        assert_eq!(visible_emoji[0].source, CandidateSource::Generated);
        let generated_index = session
            .snapshot()
            .candidates
            .iter()
            .position(|candidate| candidate.id == visible_emoji[0].id)
            .unwrap();
        let ordinary = configured_engine(
            dictionary,
            ExtensionConfig {
                emoji_enabled: false,
                ..ExtensionConfig::default()
            },
        );
        let mut ordinary = ordinary.new_session();
        type_code(&mut ordinary, "ni");
        assert_eq!(
            session.snapshot().candidates.len(),
            ordinary.snapshot().candidates.len()
        );
        assert_eq!(
            generated_index,
            ordinary
                .snapshot()
                .candidates
                .len()
                .saturating_sub(1)
                .min(2)
        );
        let unique_ids = session
            .snapshot()
            .candidates
            .iter()
            .map(|candidate| candidate.id)
            .collect::<BTreeSet<_>>();
        assert_eq!(unique_ids.len(), session.snapshot().candidates.len());
        for candidate in &session.snapshot().candidates {
            assert!(session
                .candidate_learning_for_test()
                .entries()
                .contains_key(&candidate.id));
        }
        assert_eq!(
            session
                .candidate_metadata(visible_emoji[0].id)
                .unwrap()
                .learning_policy,
            LearningPolicy::Skip
        );
    }

    #[test]
    fn multi_scalar_emoji_is_kept_as_one_generated_candidate_and_commits_whole() {
        let table = r#"[{"codes":["kaixin"],"emoji":"👩‍💻"}]"#;
        let engine = engine_with_emoji_json(
            MemoryDictionary::new([DictionaryEntry::from_syllables(
                "开心",
                ["kai", "xin"],
                10_000,
            )]),
            table,
            ExtensionConfig::default(),
        );
        let mut session = engine.new_session();
        type_code(&mut session, "kaixin");
        let emoji = emoji_candidate(&session).unwrap();
        assert_eq!(emoji.text, "👩‍💻");
        assert_eq!(emoji.text.chars().count(), 3);
        assert_eq!(
            session
                .commit_candidate(emoji.id)
                .unwrap()
                .committed
                .unwrap()
                .text,
            "👩‍💻"
        );
    }

    #[test]
    fn emoji_lookup_uses_only_the_current_input_code() {
        let sink = Arc::new(RecordingSink::default());
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("开心", ["kai", "xin"], 10_000),
            DictionaryEntry::from_syllables("我很开心呀", ["wo", "hen", "kai", "xin", "ya"], 9_000),
            DictionaryEntry::from_syllables("我", ["wo"], 8_000),
            DictionaryEntry::from_syllables("很", ["hen"], 8_000),
            DictionaryEntry::from_syllables("呀", ["ya"], 8_000),
        ]);
        let engine = Engine::with_dictionary(dictionary).with_learning_sink(Arc::clone(&sink));
        let mut sentence = engine.new_session();
        type_code(&mut sentence, "wohenkaixinya");
        assert!(emoji_candidate(&sentence).is_none());

        let mut partial = engine.new_session();
        type_code(&mut partial, "wokaixin");
        let prefix_id = partial
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "我" && candidate.consumed_code_len == 2)
            .unwrap()
            .id;
        partial.commit_candidate(prefix_id).unwrap();
        let emoji_id = emoji_candidate(&partial).unwrap().id;
        let commit = partial.commit_candidate(emoji_id).unwrap();
        assert_eq!(commit.committed.unwrap().text, "我😊");
        assert!(sink.0.lock().unwrap().is_empty());
    }

    #[test]
    fn emoji_entry_at_the_character_limit_can_follow_a_partial_selection() {
        let emoji = "🙂".repeat(256);
        let table = format!(r#"[{{"codes":["kaixin"],"emoji":"{emoji}"}}]"#);
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("我", ["wo"], 10_000),
            DictionaryEntry::from_syllables("开心", ["kai", "xin"], 10_000),
        ]);
        let mut session =
            engine_with_emoji_json(dictionary, &table, ExtensionConfig::default()).new_session();
        type_code(&mut session, "wokaixin");
        let prefix_id = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "我" && candidate.consumed_code_len == 2)
            .unwrap()
            .id;
        session.commit_candidate(prefix_id).unwrap();
        let id = emoji_candidate(&session).unwrap().id;
        let committed = session.commit_candidate(id).unwrap().committed.unwrap();
        assert_eq!(committed.text, format!("我{emoji}"));
    }

    #[test]
    fn correction_candidates_do_not_match_a_canonical_emoji_code() {
        let dictionary =
            MemoryDictionary::new([DictionaryEntry::from_syllables("是", ["shi"], 100)]);
        let table = r#"[{"codes":["shi"],"emoji":"✨"}]"#;
        let mut session =
            engine_with_emoji_json(dictionary, table, ExtensionConfig::default()).new_session();
        type_code(&mut session, "sji");
        assert!(session.snapshot().candidates.iter().any(|candidate| {
            candidate.text == "是"
                && candidate
                    .attributes
                    .contains(&CandidateAttribute::Correction)
        }));
        assert!(emoji_candidate(&session).is_none());
    }

    #[test]
    fn emoji_default_commit_skips_generated_candidates_but_explicit_id_commits_them_without_learning(
    ) {
        let sink = Arc::new(RecordingSink::default());
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("开心", ["kai", "xin"], 10_000),
            DictionaryEntry::from_syllables("开新", ["kai", "xin"], 9_000),
            DictionaryEntry::from_syllables("开", ["kai"], 8_000),
            DictionaryEntry::from_syllables("心", ["xin"], 8_000),
        ]);
        let engine = Engine::with_dictionary(dictionary).with_learning_sink(Arc::clone(&sink));
        let mut implicit = engine.new_session();
        type_code(&mut implicit, "kaixin");
        assert_eq!(
            crate::candidates::default_commit_candidate(&implicit.snapshot().candidates, 6)
                .unwrap()
                .source,
            CandidateSource::Dictionary
        );
        assert_eq!(
            implicit
                .handle(Action::Commit)
                .unwrap()
                .committed
                .unwrap()
                .text,
            "开心"
        );
        sink.0.lock().unwrap().clear();

        let mut explicit = engine.new_session();
        type_code(&mut explicit, "kaixin");
        let emoji_id = emoji_candidate(&explicit).unwrap().id;
        assert_eq!(
            explicit
                .candidate_metadata(emoji_id)
                .unwrap()
                .canonical_text,
            "😊"
        );
        assert_eq!(
            explicit
                .commit_candidate(emoji_id)
                .unwrap()
                .committed
                .unwrap()
                .text,
            "😊"
        );
        assert!(sink.0.lock().unwrap().is_empty());
    }

    #[test]
    fn canonical_text_and_token_paths_survive_opencc_rendering_and_output_collisions() {
        let sink = Arc::new(RecordingSink::default());
        let engine = configured_engine(
            MemoryDictionary::new([
                DictionaryEntry::from_syllables("开心", ["kai", "xin"], 10_000),
                DictionaryEntry::from_syllables("开新", ["kai", "xin"], 9_000),
            ]),
            ExtensionConfig {
                emoji_enabled: false,
                opencc_profile: OpenCcProfile::S2t,
            },
        )
        .with_learning_sink(Arc::clone(&sink));
        let mut session = engine.new_session();
        type_code(&mut session, "kaixin");
        let candidate = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "開心")
            .unwrap();
        let metadata = session
            .candidate_learning_for_test()
            .entries()
            .get(&candidate.id)
            .unwrap();
        assert_eq!(metadata.canonical_text, "开心");
        assert_eq!(metadata.token_path[0].text, "开心");
        session.commit_candidate(candidate.id).unwrap();
        let event = sink.0.lock().unwrap().pop().unwrap();
        assert_eq!(event.text, "开心");
        assert_eq!(event.token_path[0].text, "开心");

        let collision = configured_engine(
            MemoryDictionary::new([
                DictionaryEntry::from_syllables("台", ["shu"], 10_000),
                DictionaryEntry::from_syllables("臺", ["shu"], 9_000),
            ]),
            ExtensionConfig {
                emoji_enabled: false,
                opencc_profile: OpenCcProfile::S2t,
            },
        );
        let mut session = collision.new_session();
        type_code(&mut session, "shu");
        let rendered = session
            .snapshot()
            .candidates
            .iter()
            .filter(|candidate| candidate.text == "臺")
            .collect::<Vec<_>>();
        assert_eq!(rendered.len(), 1);
        let metadata = session
            .candidate_learning_for_test()
            .entries()
            .get(&rendered[0].id)
            .unwrap();
        assert_eq!(metadata.canonical_text, "台");
        assert_eq!(metadata.token_path[0].text, "台");
    }

    #[test]
    fn partial_selection_keeps_confirmed_opencc_glyphs_and_skip_policy_propagates() {
        let sink = Arc::new(RecordingSink::default());
        let dictionary = MemoryDictionary::new([
            DictionaryEntry::from_syllables("头", ["tou"], 10_000),
            DictionaryEntry::from_syllables("发", ["fa"], 10_000),
            DictionaryEntry::from_syllables("好", ["hao"], 10_000),
            DictionaryEntry::from_syllables("头发好", ["tou", "fa", "hao"], 9_000),
        ]);
        let mut session = configured_engine(
            dictionary.clone(),
            ExtensionConfig {
                emoji_enabled: false,
                opencc_profile: OpenCcProfile::S2t,
            },
        )
        .with_learning_sink(Arc::clone(&sink))
        .new_session();
        type_code(&mut session, "toufahao");
        let head_id = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "頭" && candidate.consumed_code_len == 3)
            .unwrap()
            .id;
        session.commit_candidate(head_id).unwrap();
        assert!(session.snapshot().preedit.starts_with("頭"));
        let hair_id = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "發" && candidate.consumed_code_len == 2)
            .unwrap()
            .id;
        session.commit_candidate(hair_id).unwrap();
        assert!(session.snapshot().preedit.starts_with("頭發"));
        let result = session.handle(Action::Commit).unwrap();
        assert_eq!(result.committed.unwrap().text, "頭發好");
        let event = sink.0.lock().unwrap().pop().unwrap();
        assert_eq!(event.text, "头发好");
        assert_eq!(
            event
                .token_path
                .iter()
                .map(|token| token.text.as_str())
                .collect::<Vec<_>>(),
            ["头", "发", "好"]
        );

        let sink = Arc::new(RecordingSink::default());
        let mut session = Engine::with_dictionary(dictionary)
            .with_learning_sink(Arc::clone(&sink))
            .new_session();
        type_code(&mut session, "toufahao");
        let head_id = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "头" && candidate.consumed_code_len == 3)
            .unwrap()
            .id;
        session
            .candidate_learning_mut_for_test()
            .metadata_mut_for_test(head_id)
            .unwrap()
            .learning_policy = LearningPolicy::Skip;
        session.commit_candidate(head_id).unwrap();
        let hair_id = session
            .snapshot()
            .candidates
            .iter()
            .find(|candidate| candidate.text == "发" && candidate.consumed_code_len == 2)
            .unwrap()
            .id;
        session.commit_candidate(hair_id).unwrap();
        session.handle(Action::Commit).unwrap();
        assert!(sink.0.lock().unwrap().is_empty());
    }

    #[test]
    fn mode_provider_is_registered_in_test_resources_and_owns_generated_commit_semantics() {
        let sink = Arc::new(RecordingSink::default());
        let mut session = mode_test_engine()
            .with_learning_sink(Arc::clone(&sink))
            .new_session();
        type_code(&mut session, "time");
        assert!(session.can_enter_extension_mode_for_test());
        assert_eq!(
            session.teardown_policy(),
            crate::TeardownPolicy::CommitPreedit
        );
        session.enter_extension_mode_for_test().unwrap();
        assert_eq!(session.snapshot().preedit, "time\\");
        assert!(session.snapshot().candidates.is_empty());
        assert!(session.candidate_learning_for_test().entries().is_empty());
        assert!(session.analysis_cache_for_test().is_none());
        assert!(!session.candidates_current());
        let pending_commit = session.handle(Action::Commit).unwrap();
        assert!(pending_commit.committed.is_none());
        assert_eq!(pending_commit.snapshot.preedit, "time\\");
        assert!(!session.candidates_current());
        assert_eq!(
            session.teardown_policy(),
            crate::TeardownPolicy::CancelComposition
        );
        let mode = session
            .engine_for_test()
            .resolve_mode(&session.snapshot().preedit)
            .unwrap();
        assert_eq!(mode.command, "time");
        assert!(mode.query.is_empty());

        session.refresh_candidates().unwrap();
        assert_eq!(session.snapshot().candidates[0].text, "provider:");
        assert_eq!(
            session.snapshot().candidates[0].source,
            CandidateSource::Generated
        );
        let candidate_id = session.snapshot().candidates[0].id;
        assert_eq!(
            session.candidate_learning_for_test().entries()[&candidate_id].learning_policy,
            LearningPolicy::Skip
        );
        let commit = session.handle(Action::Commit).unwrap().committed.unwrap();
        assert_eq!(commit.text, "provider:");
        assert!(sink.0.lock().unwrap().is_empty());
    }

    #[test]
    fn extension_query_edits_stay_after_the_command_and_backspace_exits_cleanly() {
        let mut session = mode_test_engine().new_session();
        type_code(&mut session, "time");
        session.enter_extension_mode_for_test().unwrap();
        session.handle(Action::Key(KeyStroke::text('🙂'))).unwrap();
        assert_eq!(session.snapshot().preedit, "time\\🙂");
        let candidate = &session.snapshot().candidates[0];
        assert_eq!(candidate.text, "provider:🙂");
        assert_eq!(
            usize::from(candidate.consumed_code_len),
            "time\\🙂".chars().count()
        );

        session.handle(Action::MoveCursor { delta: -1 }).unwrap();
        let before = session.snapshot().preedit.clone();
        let revision = session.revision_for_test();
        session.handle(Action::Backspace).unwrap();
        assert_eq!(session.snapshot().preedit, before);
        assert_eq!(session.revision_for_test(), revision);
        session.handle(Action::MoveCursor { delta: 1 }).unwrap();
        session.handle(Action::Backspace).unwrap();
        assert_eq!(session.snapshot().preedit, "time\\");
        session.handle(Action::Backspace).unwrap();
        assert_eq!(session.snapshot().preedit, "time");
        assert!(session.snapshot().candidates.is_empty());
        assert!(session.candidate_learning_for_test().entries().is_empty());
        assert!(session.analysis_cache_for_test().is_none());
        assert!(!session.candidates_current());
        assert_eq!(
            session.teardown_policy(),
            crate::TeardownPolicy::CommitPreedit
        );
    }

    #[test]
    fn direct_and_background_extension_candidate_builds_match_and_empty_results_keep_input() {
        let raw = "time\\go";
        let mut synchronous = mode_test_engine().new_session();
        let sync_snapshot = synchronous
            .handle(Action::InsertText(raw.to_owned()))
            .unwrap()
            .snapshot;
        assert_eq!(sync_snapshot.candidates[0].text, "provider:go");

        let mut asynchronous = mode_test_engine().new_session();
        asynchronous
            .edit(Action::InsertText(raw.to_owned()))
            .unwrap();
        let query = asynchronous
            .prepare_candidate_query(Arc::new(AtomicBool::new(false)))
            .unwrap();
        let result = query.run().unwrap().unwrap();
        let async_snapshot = asynchronous
            .apply_candidate_query(result)
            .unwrap()
            .unwrap()
            .snapshot;
        assert_eq!(async_snapshot, sync_snapshot);
        assert_eq!(
            asynchronous.candidate_learning_for_test().entries(),
            synchronous.candidate_learning_for_test().entries()
        );
        assert_candidate_state_matches(&synchronous, &asynchronous);

        let mut no_results = mode_test_engine().new_session();
        let result = no_results
            .handle(Action::InsertText("time\\none".to_owned()))
            .unwrap();
        assert!(result.snapshot.candidates.is_empty());
        assert!(result.committed.is_none());
        let result = no_results.handle(Action::Commit).unwrap();
        assert!(result.committed.is_none());
        assert_eq!(result.snapshot.preedit, "time\\none");
        let before = no_results.snapshot().clone();
        let next_id = no_results.candidate_learning_for_test().next_id();
        let query = no_results
            .prepare_candidate_query(Arc::new(AtomicBool::new(false)))
            .unwrap();
        let result = query.run().unwrap().unwrap();
        let applied = no_results.apply_candidate_query(result).unwrap().unwrap();
        assert_eq!(applied.snapshot, before);
        assert!(applied.committed.is_none());
        assert_eq!(no_results.candidate_learning_for_test().next_id(), next_id);
    }

    #[test]
    fn deferred_edit_accepts_cursor_moves_and_keeps_extension_boundaries() {
        let mut session = mode_test_engine().new_session();
        type_code(&mut session, "time");
        session.edit(Action::MoveCursor { delta: -1 }).unwrap();
        assert_eq!(session.snapshot().cursor_utf16, 3);
        session.edit(Action::MoveCursor { delta: 1 }).unwrap();
        assert_eq!(session.snapshot().cursor_utf16, 4);

        session.enter_extension_mode_for_test().unwrap();
        session.edit(Action::MoveCursor { delta: -99 }).unwrap();
        assert_eq!(
            session.snapshot().cursor_utf16,
            "time\\".encode_utf16().count() as u32
        );
        session.edit(Action::Backspace).unwrap();
        assert_eq!(session.snapshot().preedit, "time");
        assert!(session.snapshot().candidates.is_empty());
        assert!(session.candidate_learning_for_test().entries().is_empty());
        assert!(session.analysis_cache_for_test().is_none());
        assert!(!session.candidates_current());
    }

    #[test]
    fn stale_extension_provider_results_cannot_replace_newer_query_metadata_or_ids() {
        let mut session = mode_test_engine().new_session();
        type_code(&mut session, "time");
        session.enter_extension_mode_for_test().unwrap();
        session.edit(Action::Key(KeyStroke::text('a'))).unwrap();
        let expected_next_id = session.candidate_learning_for_test().next_id();
        let query = session
            .prepare_candidate_query(Arc::new(AtomicBool::new(false)))
            .unwrap();
        let stale = query.run().unwrap().unwrap();

        session.edit(Action::Key(KeyStroke::text('b'))).unwrap();
        assert!(session.apply_candidate_query(stale).unwrap().is_none());
        assert!(session.snapshot().candidates.is_empty());
        session.refresh_candidates().unwrap();
        assert_eq!(session.snapshot().candidates[0].id, expected_next_id);
        assert_eq!(session.snapshot().candidates[0].text, "provider:ab");
        assert_eq!(
            session
                .candidate_metadata(expected_next_id)
                .unwrap()
                .canonical_text,
            "provider:ab"
        );
    }

    #[test]
    fn time_mode_provider_formats_all_candidates_filters_queries_and_honors_cancellation() {
        let provider = crate::TimeModeProvider::new(|| super::SAMPLE_DATE_TIME);
        let uncancelled = AtomicBool::new(false);

        let all = provider.query("", &uncancelled).unwrap();
        let texts: Vec<&str> = all.iter().map(|item| item.text.as_str()).collect();
        assert_eq!(
            texts,
            vec![
                "2026-11-14 09:56:22",
                "2026-11-14",
                "09:56:22",
                "09:56",
                "2026年11月14日",
                "2026年11月14日 星期六",
                "2026年11月14日 09时56分22秒",
                "星期六",
                "2026/11/14",
                "20261114",
                "2026-11-14T09:56:22+08:00",
                "1794621382",
            ]
        );
        assert_eq!(all[0].annotation.as_deref(), Some("日期时间"));

        let date_only = provider.query("da", &uncancelled).unwrap();
        assert_eq!(
            date_only
                .iter()
                .map(|item| item.text.as_str())
                .collect::<Vec<_>>(),
            vec!["2026-11-14", "2026年11月14日", "2026/11/14"]
        );

        let zh = provider.query("ZH", &uncancelled).unwrap();
        assert_eq!(
            zh.iter().map(|item| item.text.as_str()).collect::<Vec<_>>(),
            vec![
                "2026年11月14日",
                "2026年11月14日 星期六",
                "2026年11月14日 09时56分22秒",
            ]
        );

        let ts = provider.query("ts", &uncancelled).unwrap();
        assert_eq!(ts.len(), 1);
        assert_eq!(ts[0].text, "1794621382");

        assert!(provider.query("unknown", &uncancelled).unwrap().is_empty());

        let cancelled = AtomicBool::new(true);
        assert!(provider.query("", &cancelled).unwrap().is_empty());

        let negative_offset = crate::TimeModeProvider::new(|| crate::LocalDateTime {
            year: 2026,
            month: 1,
            day: 2,
            weekday: 5,
            hour: 3,
            minute: 4,
            second: 5,
            utc_offset_minutes: -330,
            unix_seconds: 1_767_323_045,
        });
        let iso = negative_offset.query("iso", &uncancelled).unwrap();
        assert_eq!(iso[0].text, "2026-01-02T03:04:05-05:30");
    }

    #[test]
    fn time_mode_extension_candidates_follow_opencc_profile_and_deduplicate() {
        let mut registry = ModeRegistry::new();
        registry
            .register(
                "time",
                Arc::new(crate::TimeModeProvider::new(|| super::SAMPLE_DATE_TIME)),
            )
            .unwrap();
        let resources = ExtensionResources::new(EmojiTable::default(), registry);
        let engine = Engine::with_dictionary(MemoryDictionary::new([])).with_extension_resources(
            Arc::new(resources),
            ExtensionConfig {
                emoji_enabled: true,
                opencc_profile: OpenCcProfile::S2t,
            },
        );
        let mut session = engine.new_session();
        let result = session
            .handle(Action::InsertText("time\\".to_owned()))
            .unwrap();
        let candidates = &result.snapshot.candidates;
        assert_eq!(candidates[0].text, "2026-11-14 09:56:22");
        assert_eq!(candidates[0].annotation.as_deref(), Some("日期時間"));
        assert!(candidates
            .iter()
            .any(|candidate| candidate.text == "2026年11月14日 09時56分22秒"));
        assert!(candidates
            .iter()
            .any(|candidate| candidate.annotation.as_deref() == Some("時間戳")));

        struct CollidingProvider;
        impl ModeProvider for CollidingProvider {
            fn query(
                &self,
                _query: &str,
                _cancelled: &AtomicBool,
            ) -> Result<Vec<ModeCandidate>, crate::YivacyError> {
                Ok(vec![
                    ModeCandidate {
                        text: "头发".to_owned(),
                        annotation: Some("时间".to_owned()),
                    },
                    ModeCandidate {
                        text: "頭髮".to_owned(),
                        annotation: Some("时间".to_owned()),
                    },
                ])
            }
        }
        let mut dedup_registry = ModeRegistry::new();
        dedup_registry
            .register("time", Arc::new(CollidingProvider))
            .unwrap();
        let dedup_engine = Engine::with_dictionary(MemoryDictionary::new([]))
            .with_extension_resources(
                Arc::new(ExtensionResources::new(
                    EmojiTable::default(),
                    dedup_registry,
                )),
                ExtensionConfig {
                    emoji_enabled: true,
                    opencc_profile: OpenCcProfile::S2t,
                },
            );
        let mut dedup_session = dedup_engine.new_session();
        let dedup_result = dedup_session
            .handle(Action::InsertText("time\\".to_owned()))
            .unwrap();
        assert_eq!(dedup_result.snapshot.candidates.len(), 1);
        assert_eq!(dedup_result.snapshot.candidates[0].text, "頭髮");
        assert_eq!(
            dedup_result.snapshot.candidates[0].annotation.as_deref(),
            Some("時間")
        );
    }

    #[test]
    fn num_mode_provider_converts_uppercase_numerals_ambiguities_colloquials_and_currency() {
        let provider = crate::NumModeProvider;
        let cancelled = AtomicBool::new(false);
        let texts = |query: &str| -> Vec<String> {
            provider
                .query(query, &cancelled)
                .unwrap()
                .into_iter()
                .map(|candidate| candidate.text)
                .collect()
        };

        assert_eq!(texts("yiqiansanbaisishiwan"), vec!["壹仟叁佰肆拾万"]);
        assert_eq!(texts("ling"), vec!["零"]);
        assert_eq!(texts("yibailingwu"), vec!["壹佰零伍"]);
        assert_eq!(texts("yiqianlingershi"), vec!["壹仟零贰拾"]);
        assert_eq!(texts("yiqianlingshiwu"), vec!["壹仟零壹拾伍"]);
        assert_eq!(texts("yiwanlingwu"), vec!["壹万零伍"]);
        assert_eq!(texts("yiwanlingshiwu"), vec!["壹万零壹拾伍"]);
        assert_eq!(texts("yiwansanqianerbai"), vec!["壹万叁仟贰佰"]);
        // Grammar failures fall back to the longest valid prefix instead of emptying candidates.
        assert_eq!(texts("yibailingershi"), vec!["壹佰零贰"]);

        // Leading `shi` emits both financial `壹拾...` and literal `拾...`.
        assert_eq!(texts("shi"), vec!["壹拾", "拾"]);
        assert_eq!(texts("shiwu"), vec!["壹拾伍", "拾伍"]);
        assert_eq!(texts("shiwan"), vec!["壹拾万", "拾万"]);
        assert_eq!(texts("yishiwu"), vec!["壹拾伍"]);

        // Ambiguous `yi` (`1` vs `亿`).
        assert_eq!(texts("yiyi"), vec!["壹亿"]);
        assert_eq!(texts("yiwanyi"), vec!["壹万壹仟", "壹万亿"]);
        assert_eq!(texts("shiyi"), vec!["壹拾壹", "拾壹", "壹拾亿", "拾亿"]);
        assert_eq!(texts("yibaiyi"), vec!["壹佰壹拾", "壹佰亿"]);
        assert_eq!(texts("yiyierqianwubaiwan"), vec!["壹亿贰仟伍佰万"]);
        assert_eq!(texts("yiyilingwubaiwan"), vec!["壹亿零伍佰万"]);
        assert_eq!(texts("yiyiwubaiwan"), vec!["壹亿伍仟万"]);

        // Colloquial trailing-unit omission (`liangwanwu`, `yibaiwu`, `yiqianwu`, `yiyiwu`).
        assert_eq!(texts("yibaiwu"), vec!["壹佰伍拾"]);
        assert_eq!(texts("yiqianwu"), vec!["壹仟伍佰"]);
        assert_eq!(texts("liangwanwu"), vec!["贰万伍仟"]);
        assert_eq!(texts("yiyiwu"), vec!["壹亿伍仟万"]);
        assert_eq!(texts("yibaiwuwan"), vec!["壹佰伍拾万"]);

        // Decimals, negative numbers, serial digits, and apostrophe boundaries.
        assert_eq!(texts("sandianyiwu"), vec!["叁点壹伍"]);
        assert_eq!(texts("lingdianwu"), vec!["零点伍"]);
        assert_eq!(texts("sandianwuyi"), vec!["叁点伍壹", "叁点伍亿"]);
        assert_eq!(texts("fuyibai"), vec!["负壹佰"]);
        assert_eq!(texts("fulingdianwu"), vec!["负零点伍"]);
        assert_eq!(texts("erlingerliu"), vec!["贰零贰陆"]);
        assert_eq!(texts("shi'er"), vec!["壹拾贰", "拾贰"]);

        // Currency forms.
        assert_eq!(texts("yibaiyuan"), vec!["壹佰元", "壹佰元整"]);
        assert_eq!(texts("yibaiyuanzheng"), vec!["壹佰元整"]);
        assert_eq!(
            texts("shiyuan"),
            vec!["壹拾元", "拾元", "壹拾元整", "拾元整"]
        );
        assert_eq!(texts("yibaiwuyuan"), vec!["壹佰伍拾元", "壹佰伍拾元整"]);
        assert_eq!(texts("yibaiyuanwujiao"), vec!["壹佰元伍角"]);
        assert_eq!(texts("yibaiyuanlingwufen"), vec!["壹佰元零伍分"]);
        assert_eq!(texts("yibaiyuanwujiaoliu"), vec!["壹佰元伍角陆分"]);
        assert_eq!(
            texts("yibaiershiyuansanjiaowufen"),
            vec!["壹佰贰拾元叁角伍分"]
        );
        assert_eq!(texts("wujiaoliu"), vec!["伍角陆分"]);
        assert_eq!(texts("sandianwuyuan"), vec!["叁元伍角"]);

        // Empty queries and invalid queries with no valid prefix show default 0-9 numerals.
        let default_digits = vec!["零", "壹", "贰", "叁", "肆", "伍", "陆", "柒", "捌", "玖"];
        assert_eq!(texts(""), default_digits);
        assert_eq!(texts("'"), default_digits);
        assert_eq!(texts("abc"), default_digits);
        assert_eq!(texts("fu"), default_digits);

        // Trailing incomplete syllables infer matching completions (with structural ahead of serial).
        assert_eq!(texts("y"), vec!["壹"]);
        assert_eq!(texts("s"), vec!["叁", "壹拾", "拾", "肆"]);
        assert_eq!(texts("yib"), vec!["壹佰", "壹捌"]);
        assert_eq!(texts("yiq"), vec!["壹仟", "壹柒"]);
        assert_eq!(texts("yiqi"), vec!["壹柒", "壹仟"]);
        assert_eq!(texts("yiqia"), vec!["壹仟"]);
        assert_eq!(texts("shi'"), vec!["壹拾", "拾"]);
        assert_eq!(texts("shi'e"), vec!["壹拾贰", "拾贰"]);
        assert_eq!(texts("fuy"), vec!["负壹"]);

        // Intermediate incomplete syntax & invalid suffixes keep the longest valid prefix.
        assert_eq!(texts("yidian"), vec!["壹"]);
        assert_eq!(texts("yidianw"), vec!["壹点伍"]);
        assert_eq!(texts("yiyuanling"), vec!["壹元", "壹元整"]);
        assert_eq!(texts("yiyuanlingw"), vec!["壹元", "壹元整"]);
        assert_eq!(texts("yiyuanlingwuf"), vec!["壹元零伍分"]);
        assert_eq!(texts("yix"), vec!["壹"]);
        assert_eq!(texts("yibx"), vec!["壹"]);
        assert_eq!(texts("yibax"), vec!["壹捌"]);

        let pre_cancelled = AtomicBool::new(true);
        assert!(provider
            .query("yiqiansanbaisishiwan", &pre_cancelled)
            .unwrap()
            .is_empty());
        assert!(provider.query("", &pre_cancelled).unwrap().is_empty());
    }

    #[test]
    fn num_mode_key_routing_and_opencc_work_end_to_end() {
        let mut registry = ModeRegistry::new();
        registry
            .register("num", Arc::new(crate::NumModeProvider))
            .unwrap();
        let resources = ExtensionResources::new(EmojiTable::default(), registry);
        let engine = Engine::with_dictionary(MemoryDictionary::new([])).with_extension_resources(
            Arc::new(resources),
            ExtensionConfig {
                emoji_enabled: true,
                opencc_profile: OpenCcProfile::S2t,
            },
        );
        let candidate_texts = |session: &crate::session::Session| -> Vec<String> {
            session
                .snapshot()
                .candidates
                .iter()
                .map(|candidate| candidate.text.clone())
                .collect()
        };
        let mut session = engine.new_session();
        type_code(&mut session, "num");
        assert!(session.can_enter_extension_mode_for_test());
        session.enter_extension_mode_for_test().unwrap();
        assert_eq!(session.snapshot().preedit, "num\\");
        session.refresh_candidates().unwrap();
        assert_eq!(
            candidate_texts(&session),
            vec!["零", "壹", "貳", "叄", "肆", "伍", "陸", "柒", "捌", "玖"]
        );

        // Incomplete prefix keeps inferred candidates visible while composing.
        type_code(&mut session, "yiq");
        session.refresh_candidates().unwrap();
        assert_eq!(session.snapshot().preedit, "num\\yiq");
        assert_eq!(candidate_texts(&session), vec!["壹仟", "壹柒"]);

        type_code(&mut session, "iansanbaisishiwan");
        session.refresh_candidates().unwrap();
        let candidates = &session.snapshot().candidates;
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].text, "壹仟叄佰肆拾萬");
        assert_eq!(candidates[0].annotation.as_deref(), Some("大寫"));

        let commit = session.handle(Action::Commit).unwrap().committed.unwrap();
        assert_eq!(commit.text, "壹仟叄佰肆拾萬");
    }
}
