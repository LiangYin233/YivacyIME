use super::InputBuffer;
use yivacy_types::{Action, KeyStroke, Modifiers};

#[test]
fn insertion_deletion_and_cursor_never_split_utf8() {
    let mut input = InputBuffer::new();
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
    let mut input = InputBuffer::new();
    let ctrl_a = KeyStroke {
        unicode: Some('a'),
        modifiers: Modifiers(Modifiers::CONTROL),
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
    let mut input = InputBuffer::new();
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
    let mut input = InputBuffer::new();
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
    let mut input = InputBuffer::new();
    input
        .apply(&Action::InsertText("a".repeat(64)))
        .expect("the input limit should fit");

    assert_eq!(
        input.prepend("ni").unwrap_err().code(),
        yivacy_types::ErrorCode::InputTooLong
    );
    assert_eq!(input.as_string().chars().count(), 64);
}
