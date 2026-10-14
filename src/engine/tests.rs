use yivacy_dict::{DictionaryEntry, MemoryDictionary};

use super::{
    Action, ConfigInputMode, ConfigKeyMapping, ConfigKeyModifiers, ConfigKeyOutput,
    ConfigKeyPattern, Engine, EngineSession, KeyDisposition, KeyEffect, KeyEventPhase,
    KeyInputEvent, KeyRoutingContext, KeyStroke, PhysicalKeyStroke,
};

#[test]
fn core_can_drive_a_session_without_ipc_or_filesystem_setup() {
    let engine = Engine::with_dictionary(MemoryDictionary::new([DictionaryEntry::new(
        "书", "shu", 100,
    )]));
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    for key in ['s', 'h', 'u'] {
        session
            .handle(Action::Key(KeyStroke::text(key)))
            .expect("key should be accepted");
    }
    assert_eq!(session.snapshot().preedit, "shu");
    assert_eq!(session.snapshot().candidates[0].text, "书");
}

#[test]
fn core_session_applies_actions_in_arrival_order() {
    let engine = Engine::default();
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    session
        .handle(Action::Key(KeyStroke::text('a')))
        .expect("first key should be accepted");
    session
        .handle(Action::Key(KeyStroke::text('b')))
        .expect("the next key applies to the current session");
    assert_eq!(session.snapshot().preedit, "ab");
}

#[test]
fn standalone_shift_toggles_mode_on_release() {
    let mut session = routed_session(Vec::new());
    let context = routing_context();
    let down = session
        .route_key_event(key_event(KeyEventPhase::Down, 0x10, None, 0), &context)
        .unwrap();
    assert_eq!(down.disposition, KeyDisposition::PassThrough);
    assert_eq!(down.effect, None);

    let up = session
        .route_key_event(key_event(KeyEventPhase::Up, 0x10, None, 0), &context)
        .unwrap();
    assert_eq!(up.disposition, KeyDisposition::PassThrough);
    assert_eq!(up.effect, Some(KeyEffect::ToggleInputMode));
    assert!(up.snapshot.is_none());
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
    let mut session = routed_session(Vec::new());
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

fn routed_session(mappings: Vec<ConfigKeyMapping>) -> EngineSession {
    let engine = Engine::with_dictionary(MemoryDictionary::new([DictionaryEntry::new(
        "是", "shi", 100,
    )]));
    EngineSession::new(engine.new_session("pinyin").unwrap(), mappings)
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
            timestamp_ms: 1,
        },
    }
}
