use yivacy_dict::{DictionaryEntry, MemoryDictionary};

use super::{Action, Engine, KeyStroke};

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
