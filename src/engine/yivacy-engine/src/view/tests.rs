use super::*;
use yivacy_dict::{DictionaryEntry, MemoryDictionary};
use yivacy_ipc::engine::{error_code, KeyModifiers};
use yivacy_runtime::Engine;

fn test_engine() -> Engine {
    Engine::with_dictionary(MemoryDictionary::new([
        DictionaryEntry::new("书", "shu", 100),
        DictionaryEntry::new("树", "shu", 80),
    ]))
}

#[test]
fn internal_error_codes_match_the_wire_mirror() {
    assert_eq!(
        ErrorCode::StaleSnapshot.as_u32(),
        error_code::STALE_REVISION
    );
    assert_eq!(
        ErrorCode::NoComposition.as_u32(),
        error_code::NO_COMPOSITION
    );
    assert_eq!(
        ErrorCode::UnsupportedProfile.as_u32(),
        error_code::UNSUPPORTED_PROFILE
    );
    assert_eq!(
        ErrorCode::CandidateOutOfRange.as_u32(),
        error_code::CANDIDATE_OUT_OF_RANGE
    );
    assert_eq!(ErrorCode::InvalidInput.as_u32(), error_code::INVALID_INPUT);
    assert_eq!(
        ErrorCode::InvalidHandle.as_u32(),
        error_code::UNKNOWN_CONTEXT
    );
    assert_eq!(
        ErrorCode::AbiMismatch.as_u32(),
        error_code::PROTOCOL_MISMATCH
    );
    assert_eq!(
        ErrorCode::ResourceLimit.as_u32(),
        error_code::RESOURCE_LIMIT
    );
    assert_eq!(ErrorCode::Internal.as_u32(), error_code::INTERNAL);
}

#[test]
fn modifier_bits_match_the_internal_model() {
    assert_eq!(KeyModifiers::SHIFT, Modifiers::SHIFT);
    assert_eq!(KeyModifiers::CONTROL, Modifiers::CONTROL);
    assert_eq!(KeyModifiers::ALT, Modifiers::ALT);
    assert_eq!(KeyModifiers::SUPER, Modifiers::SUPER);
    assert!(KeyModifiers(Modifiers::CONTROL).has_host_shortcut());
}

#[test]
fn composed_session_projects_preedit_candidates_and_cursor() {
    let engine = test_engine();
    let mut session = engine.new_session("pinyin").expect("profile exists");
    for ch in ['s', 'h', 'u'] {
        let revision = session.snapshot().revision;
        session
            .handle(revision, Action::Key(KeyStroke::text(ch)))
            .expect("key should be accepted");
    }
    let view = session_view(session.snapshot());
    assert!(view.validate().is_ok());
    assert!(view.composing);
    assert_eq!(view.preedit_utf16, "shu".encode_utf16().collect::<Vec<_>>());
    assert_eq!(view.cursor_utf16, 3);
    assert_eq!(view.revision, 3);
    assert!(!view.end_composition);
    assert!(!view.candidates.is_empty());
    assert_eq!(view.candidates[0].ordinal, 1);
}

#[test]
fn commit_projects_utf16_and_ends_the_composition() {
    let engine = test_engine();
    let mut session = engine.new_session("pinyin").expect("profile exists");
    for ch in ['s', 'h', 'u'] {
        let revision = session.snapshot().revision;
        session
            .handle(revision, Action::Key(KeyStroke::text(ch)))
            .expect("key should be accepted");
    }
    let revision = session.snapshot().revision;
    let result = session
        .handle(revision, Action::Commit)
        .expect("commit should be accepted");
    let view = session_view(&result.snapshot);
    assert!(view.validate().is_ok());
    assert!(!view.composing);
    assert!(view.end_composition);
    assert_eq!(
        view.commit_utf16,
        Some("书".encode_utf16().collect::<Vec<_>>())
    );
    assert!(view.candidates.is_empty());
}

#[test]
fn emoji_preedit_uses_utf16_code_units() {
    let engine = test_engine();
    let mut session = engine.new_session("pinyin").expect("profile exists");
    session
        .handle(0, Action::Key(KeyStroke::text('😀')))
        .expect("emoji should be accepted");
    let view = session_view(session.snapshot());
    assert_eq!(view.preedit_utf16, vec![0xd83d, 0xde00]);
    assert_eq!(view.cursor_utf16, 2);
    assert!(view.validate().is_ok());
}

#[test]
fn idle_view_is_valid_and_closes_compositions() {
    let view = idle_view();
    assert!(view.validate().is_ok());
    assert!(view.end_composition);
    assert!(!view.composing);
}

#[test]
fn wire_actions_map_onto_internal_actions() {
    assert_eq!(
        action(EngineAction::Cancel).expect("cancel maps"),
        Action::Cancel
    );
    let stroke = KeyStrokeView::text('a');
    match action(EngineAction::Key(stroke)).expect("key maps") {
        Action::Key(mapped) => {
            assert_eq!(mapped.unicode, Some('a'));
            assert_eq!(mapped.modifiers, Modifiers(0));
        }
        other => panic!("unexpected action {other:?}"),
    }
    assert!(action(EngineAction::CommitCandidateId { candidate_id: 4 }).is_err());
    assert_eq!(
        candidate_id(EngineAction::CommitCandidateId { candidate_id: 4 }),
        Some(4)
    );
    assert_eq!(candidate_id(EngineAction::Commit), None);
}
