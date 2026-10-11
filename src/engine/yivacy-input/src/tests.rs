use super::InputBuffer;
use yivacy_profile::InputProfile;
use yivacy_types::{Action, KeyStroke, Modifiers};

#[test]
fn insertion_deletion_and_cursor_never_split_utf8() {
    let profile = InputProfile::pinyin();
    let mut input = InputBuffer::new();
    input
        .apply(&profile, &Action::Key(KeyStroke::text('你')))
        .expect("key should be accepted");
    input
        .apply(&profile, &Action::Key(KeyStroke::text('😀')))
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
    let profile = InputProfile::pinyin();
    let mut input = InputBuffer::new();
    let ctrl_a = KeyStroke {
        unicode: Some('a'),
        modifiers: Modifiers(Modifiers::CONTROL),
        ..KeyStroke::default()
    };
    assert!(!input
        .apply(&profile, &Action::Key(ctrl_a))
        .expect("shortcut should be ignored"));
    assert!(!input
        .apply(&profile, &Action::Key(KeyStroke::default()))
        .expect("non-text key should be ignored"));
    assert!(input.is_empty());
}

#[test]
fn profile_length_limit_is_enforced_before_mutation() {
    let mut profile = InputProfile::pinyin();
    profile.max_code_length = 1;
    let mut input = InputBuffer::new();
    input
        .apply(&profile, &Action::Key(KeyStroke::text('a')))
        .expect("first key should fit");
    assert!(input
        .apply(&profile, &Action::Key(KeyStroke::text('b')))
        .is_err());
    assert_eq!(input.as_string(), "a");
}
