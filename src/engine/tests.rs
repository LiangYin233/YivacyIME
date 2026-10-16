use std::sync::atomic::{AtomicU64, Ordering};
use yivacy_dict::{DictionaryEntry, MemoryDictionary};

use super::{
    default_runtime_config, Action, CandidateSource, ConfigInputMode, ConfigKeyMapping,
    ConfigKeyMappingTrigger, ConfigKeyModifiers, ConfigKeyOutput, ConfigKeyPattern, Engine,
    EngineSession, KeyCandidateViewport, KeyDisposition, KeyEffect, KeyEventPhase, KeyInputEvent,
    KeyRoutingContext, KeyStroke, LearningEvent, LearningSinkAdapter, LearningStore, LearningToken,
    PhysicalKeyStroke, UserDictionaryLayer,
};

static NEXT_LEARNING_FILE: AtomicU64 = AtomicU64::new(1);

#[test]
fn persisted_user_bigram_ranking_follows_commit_order() {
    let db_path = std::env::temp_dir().join(format!(
        "yivacy-engine-context-{}-{}.db",
        std::process::id(),
        NEXT_LEARNING_FILE.fetch_add(1, Ordering::Relaxed)
    ));
    let store = LearningStore::open(&db_path).expect("user learning store should open");
    let train = |token_path: Vec<LearningToken>| LearningEvent {
        code: "nihao".to_owned(),
        text: token_path
            .iter()
            .map(|token| token.text.as_str())
            .collect::<String>(),
        source: CandidateSource::Dictionary,
        token_path,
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
    let db_path = std::env::temp_dir().join(format!(
        "yivacy-engine-permanent-{}-{}.db",
        std::process::id(),
        NEXT_LEARNING_FILE.fetch_add(1, Ordering::Relaxed)
    ));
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
    let mappings = default_runtime_config().unwrap().key_mappings;
    let mut session = routed_session(mappings);
    let context = routing_context();
    let down = session
        .route_key_event(key_event(KeyEventPhase::Down, 0x10, None, 1), &context)
        .unwrap();
    assert_eq!(down.disposition, KeyDisposition::PassThrough);
    assert_eq!(down.effect, None);

    let up = session
        .route_key_event(key_event(KeyEventPhase::Up, 0x10, None, 0), &context)
        .unwrap();
    assert_eq!(up.disposition, KeyDisposition::Consume);
    assert_eq!(up.effect, Some(KeyEffect::ToggleInputMode));
    assert!(up.snapshot.is_none());
}

#[test]
fn configured_tap_mapping_runs_on_release_for_any_key() {
    let mapping = ConfigKeyMapping {
        key: ConfigKeyPattern {
            virtual_key: 0x70,
            scan_code: None,
            extended: None,
            unicode: None,
            modifiers: ConfigKeyModifiers(0),
            input_mode: Some(ConfigInputMode::Chinese),
        },
        trigger: ConfigKeyMappingTrigger::Tap,
        output: ConfigKeyOutput::ToggleInputMode,
    };
    let mut session = routed_session(vec![mapping]);
    let context = routing_context();

    let down = session
        .route_key_event(key_event(KeyEventPhase::Down, 0x70, None, 0), &context)
        .unwrap();
    assert_eq!(down.disposition, KeyDisposition::PassThrough);
    assert_eq!(down.effect, None);

    let up = session
        .route_key_event(key_event(KeyEventPhase::Up, 0x70, None, 0), &context)
        .unwrap();
    assert_eq!(up.disposition, KeyDisposition::Consume);
    assert_eq!(up.effect, Some(KeyEffect::ToggleInputMode));
}

#[test]
fn shifted_symbol_mapping_commits_and_does_not_toggle_mode() {
    let mapping = ConfigKeyMapping {
        key: ConfigKeyPattern {
            virtual_key: 0xbc,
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
        .route_key_event(key_event(KeyEventPhase::Down, 0x10, None, 1), &context)
        .unwrap();
    let symbol = session
        .route_key_event(key_event(KeyEventPhase::Down, 0xbc, Some(','), 1), &context)
        .unwrap();
    assert_eq!(symbol.disposition, KeyDisposition::Consume);
    assert_eq!(symbol.snapshot.unwrap().committed.unwrap().text, "是《");

    let symbol_up = session
        .route_key_event(key_event(KeyEventPhase::Up, 0xbc, Some(','), 1), &context)
        .unwrap();
    assert_eq!(symbol_up.disposition, KeyDisposition::Consume);
    let shift_up = session
        .route_key_event(key_event(KeyEventPhase::Up, 0x10, None, 0), &context)
        .unwrap();
    assert_eq!(shift_up.effect, None);
}

#[test]
fn standalone_symbol_does_not_enter_frequency_learning() {
    let db_path = std::env::temp_dir().join(format!(
        "yivacy-engine-symbol-{}-{}.db",
        std::process::id(),
        NEXT_LEARNING_FILE.fetch_add(1, Ordering::Relaxed)
    ));
    let learning = LearningSinkAdapter::new(
        LearningStore::open(&db_path).expect("learning store should open"),
    );
    let mapping = ConfigKeyMapping {
        key: ConfigKeyPattern {
            virtual_key: 0xbc,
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
        .route_key_event(key_event(KeyEventPhase::Down, 0xbc, Some(','), 0), &context)
        .expect("standalone symbol should route");
    assert_eq!(symbol.snapshot.unwrap().committed.unwrap().text, "，");
    assert_eq!(learning.stats().unwrap().accepted, 0);

    for character in "shi".chars() {
        session
            .handle(Action::Key(KeyStroke::text(character)))
            .expect("composition key should be accepted");
    }
    let committed = session
        .route_key_event(key_event(KeyEventPhase::Down, 0xbc, Some(','), 0), &context)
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
fn punctuation_commits_the_remaining_composition_after_partial_selection() {
    let mapping = ConfigKeyMapping {
        key: ConfigKeyPattern {
            virtual_key: 0xbc,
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
        .route_key_event(key_event(KeyEventPhase::Down, 0xbc, Some(','), 0), &context)
        .unwrap();
    let committed = decision.snapshot.unwrap().committed.unwrap();
    assert_eq!(committed.text, "你好吗，");
}

#[test]
fn consumed_key_down_pairs_its_key_up_disposition() {
    let mut session = routed_session(Vec::new());
    let context = routing_context();
    let down = session
        .route_key_event(key_event(KeyEventPhase::Down, 0x41, Some('a'), 0), &context)
        .unwrap();
    assert_eq!(down.disposition, KeyDisposition::Consume);

    let up = session
        .route_key_event(key_event(KeyEventPhase::Up, 0x41, Some('a'), 0), &context)
        .unwrap();
    assert_eq!(up.disposition, KeyDisposition::Consume);
    assert!(up.snapshot.is_none());
}

#[test]
fn shift_chord_does_not_toggle_mode_when_shift_is_released() {
    let mappings = default_runtime_config().unwrap().key_mappings;
    let mut session = routed_session(mappings);
    let context = routing_context();
    session
        .route_key_event(key_event(KeyEventPhase::Down, 0x10, None, 1), &context)
        .unwrap();
    session
        .route_key_event(key_event(KeyEventPhase::Down, 0x41, Some('A'), 1), &context)
        .unwrap();
    session
        .route_key_event(key_event(KeyEventPhase::Up, 0x41, Some('A'), 1), &context)
        .unwrap();
    let shift_up = session
        .route_key_event(key_event(KeyEventPhase::Up, 0x10, None, 0), &context)
        .unwrap();
    assert_eq!(shift_up.effect, None);
}

#[test]
fn shift_held_with_control_does_not_toggle_mode_on_release() {
    let mappings = default_runtime_config().unwrap().key_mappings;
    let mut session = routed_session(mappings);
    let context = routing_context();
    session
        .route_key_event(key_event(KeyEventPhase::Down, 0x11, None, 2), &context)
        .unwrap();
    session
        .route_key_event(key_event(KeyEventPhase::Down, 0x10, None, 3), &context)
        .unwrap();

    let shift_up = session
        .route_key_event(key_event(KeyEventPhase::Up, 0x10, None, 2), &context)
        .unwrap();
    assert_eq!(shift_up.disposition, KeyDisposition::PassThrough);
    assert_eq!(shift_up.effect, None);

    session
        .route_key_event(key_event(KeyEventPhase::Up, 0x11, None, 0), &context)
        .unwrap();
}

#[test]
fn shift_without_a_configured_mapping_does_not_toggle_mode() {
    let mut session = routed_session(Vec::new());
    let context = routing_context();
    session
        .route_key_event(key_event(KeyEventPhase::Down, 0x10, None, 1), &context)
        .unwrap();
    let shift_up = session
        .route_key_event(key_event(KeyEventPhase::Up, 0x10, None, 0), &context)
        .unwrap();
    assert_eq!(shift_up.effect, None);
}

fn routed_session(mappings: Vec<ConfigKeyMapping>) -> EngineSession {
    let engine = Engine::with_dictionary(MemoryDictionary::new([DictionaryEntry::from_syllables(
        "是",
        ["shi"],
        100,
    )]));
    EngineSession::new(engine.new_session().unwrap(), mappings)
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
    let mapping = |virtual_key, output| ConfigKeyMapping {
        key: ConfigKeyPattern {
            virtual_key,
            scan_code: None,
            extended: None,
            unicode: None,
            modifiers: ConfigKeyModifiers(0),
            input_mode: Some(ConfigInputMode::Chinese),
        },
        trigger: ConfigKeyMappingTrigger::Down,
        output,
    };
    vec![
        mapping(0x25, ConfigKeyOutput::MoveCursor { delta: -1 }),
        mapping(0x27, ConfigKeyOutput::MoveCursor { delta: 1 }),
        mapping(
            0x26,
            ConfigKeyOutput::Navigate {
                nav: super::ConfigCandidateNav::Move { delta: -1 },
            },
        ),
        mapping(
            0x28,
            ConfigKeyOutput::Navigate {
                nav: super::ConfigCandidateNav::Move { delta: 1 },
            },
        ),
    ]
}

#[test]
fn enter_commit_is_selected_by_key_mapping_configuration() {
    for modifiers in [0, 1] {
        let mappings = default_runtime_config().unwrap().key_mappings;
        let mut session = routed_session(mappings);
        for character in ['s', 'h', 'i'] {
            session
                .handle(Action::Key(KeyStroke::text(character)))
                .unwrap();
        }

        let decision = session
            .route_key_event(
                key_event(KeyEventPhase::Down, 0x0d, Some('\r'), modifiers),
                &routing_context(),
            )
            .unwrap();
        assert_eq!(decision.disposition, KeyDisposition::Consume);
        assert_eq!(decision.snapshot.unwrap().committed.unwrap().text, "是");
    }
}

#[test]
fn configured_enter_without_composition_passes_through() {
    let mappings = default_runtime_config().unwrap().key_mappings;
    let mut session = routed_session(mappings);
    let decision = session
        .route_key_event(
            key_event(KeyEventPhase::Down, 0x0d, Some('\r'), 0),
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
            key_event(KeyEventPhase::Down, 0x0d, Some('\r'), 0),
            &routing_context(),
        )
        .unwrap();
    assert_eq!(decision.disposition, KeyDisposition::PassThrough);
    assert!(decision.snapshot.is_none());
    assert_eq!(session.snapshot().preedit, "shi");
}

#[test]
fn configured_space_commits_the_active_candidate() {
    let mappings = default_runtime_config().unwrap().key_mappings;
    let mut session = routed_session(mappings);
    for character in ['s', 'h', 'i'] {
        session
            .handle(Action::Key(KeyStroke::text(character)))
            .unwrap();
    }

    let decision = session
        .route_key_event(
            key_event(KeyEventPhase::Down, 0x20, Some(' '), 0),
            &routing_context(),
        )
        .unwrap();
    assert_eq!(decision.disposition, KeyDisposition::Consume);
    assert_eq!(decision.snapshot.unwrap().committed.unwrap().text, "是");
}

#[test]
fn configured_space_without_composition_passes_through() {
    let mappings = default_runtime_config().unwrap().key_mappings;
    let mut session = routed_session(mappings);
    let decision = session
        .route_key_event(
            key_event(KeyEventPhase::Down, 0x20, Some(' '), 0),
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
        .route_key_event(key_event(KeyEventPhase::Down, 0x25, None, 0), &context)
        .unwrap();
    assert_eq!(left.disposition, KeyDisposition::Consume);
    assert_eq!(left.snapshot.unwrap().cursor_utf16, 2);
    assert_eq!(session.snapshot().cursor_utf16, 2);
    let left_up = session
        .route_key_event(key_event(KeyEventPhase::Up, 0x25, None, 0), &context)
        .unwrap();
    assert_eq!(left_up.disposition, KeyDisposition::Consume);

    let right = session
        .route_key_event(key_event(KeyEventPhase::Down, 0x27, None, 0), &context)
        .unwrap();
    assert_eq!(right.disposition, KeyDisposition::Consume);
    assert_eq!(right.snapshot.unwrap().cursor_utf16, 3);

    for _ in 0..4 {
        session
            .route_key_event(key_event(KeyEventPhase::Down, 0x25, None, 0), &context)
            .unwrap();
    }
    assert_eq!(session.snapshot().cursor_utf16, 0);

    for (virtual_key, delta) in [(0x26, -1), (0x28, 1)] {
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
fn mapped_arrow_keys_pass_through_outside_chinese_composition_and_with_modifiers() {
    let mut session = routed_session(arrow_key_mappings());
    let context = routing_context();
    for virtual_key in [0x25, 0x27, 0x26, 0x28] {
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
        .route_key_event(key_event(KeyEventPhase::Down, 0x25, None, 1), &context)
        .unwrap();
    assert_eq!(shifted_left.disposition, KeyDisposition::PassThrough);

    let mut english = context;
    english.input_mode = ConfigInputMode::English;
    let right_in_english = session
        .route_key_event(key_event(KeyEventPhase::Down, 0x27, None, 0), &english)
        .unwrap();
    assert_eq!(right_in_english.disposition, KeyDisposition::PassThrough);
}
