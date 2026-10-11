use yivacy_dict::{DictionaryEntry, MemoryDictionary};

use super::{Action, Engine, KeyStroke};

#[test]
fn core_can_drive_a_session_without_ipc_or_filesystem_setup() {
    let engine = Engine::with_dictionary(MemoryDictionary::new([DictionaryEntry::new(
        "书", "shu", 100,
    )]));
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    for key in ['s', 'h', 'u'] {
        let revision = session.snapshot().revision;
        session
            .handle(revision, Action::Key(KeyStroke::text(key)))
            .expect("key should be accepted");
    }
    assert_eq!(session.snapshot().preedit, "shu");
    assert_eq!(session.snapshot().candidates[0].text, "书");
}

#[test]
fn core_session_revision_rejects_stale_actions() {
    let engine = Engine::default();
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    session
        .handle(0, Action::Key(KeyStroke::text('a')))
        .expect("first key should be accepted");
    let error = session
        .handle(0, Action::Key(KeyStroke::text('b')))
        .expect_err("stale revision should be rejected");
    assert_eq!(error.code(), super::ErrorCode::StaleSnapshot);
}
