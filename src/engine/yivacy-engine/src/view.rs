//! Projection from internal session state onto the engine wire contract.
//!
//! The bridge consumes `SessionView` directly: it never re-derives UTF-16
//! lengths, candidate ordinals, or visibility from internal structures.

use yivacy_ipc::engine::{EngineAction, KeyStrokeView, SessionView};
use yivacy_types::{
    Action, Candidate, ErrorCode, KeyStroke, Modifiers, Snapshot, SnapshotStatus, YivacyError,
};

/// Immutable view of one internal snapshot.
pub fn session_view(snapshot: &Snapshot) -> SessionView {
    SessionView {
        revision: snapshot.revision,
        composing: !snapshot.preedit.is_empty(),
        preedit_utf16: snapshot.preedit.encode_utf16().collect(),
        cursor_utf16: snapshot.cursor_utf16,
        commit_utf16: snapshot
            .committed
            .as_ref()
            .map(|commit| commit.text.encode_utf16().collect()),
        end_composition: matches!(snapshot.status, SnapshotStatus::Idle),
        page_index: snapshot.page_index,
        page_count: snapshot.page_count,
        selected_candidate_id: snapshot.selected_candidate_id,
        candidates: snapshot
            .candidates
            .iter()
            .enumerate()
            .map(|(index, candidate)| candidate_item(candidate, index))
            .collect(),
    }
}

fn candidate_item(candidate: &Candidate, index: usize) -> yivacy_ipc::CandidateItem {
    yivacy_ipc::CandidateItem {
        id: candidate.id,
        ordinal: u16::try_from(index + 1).unwrap_or(u16::MAX),
        text: candidate.text.clone(),
        annotation: candidate.annotation.clone(),
    }
}

/// View returned when a context has no session (freshly attached or detached).
pub fn idle_view() -> SessionView {
    SessionView {
        revision: 0,
        composing: false,
        preedit_utf16: Vec::new(),
        cursor_utf16: 0,
        commit_utf16: None,
        end_composition: true,
        page_index: 0,
        page_count: 0,
        selected_candidate_id: None,
        candidates: Vec::new(),
    }
}

/// Maps one wire action onto the internal action model.
pub fn action(action: EngineAction) -> Result<Action, YivacyError> {
    let mapped = match action {
        EngineAction::Key(stroke) => Action::Key(key_stroke(stroke)),
        EngineAction::Backspace => Action::Backspace,
        EngineAction::Delete => Action::Delete,
        EngineAction::Cancel => Action::Cancel,
        EngineAction::Commit => Action::Commit,
        EngineAction::Page { delta } => Action::Page { delta },
        EngineAction::SelectCandidate { ordinal } => Action::SelectCandidate { ordinal },
        // Candidate-id commits go through `Session::commit_candidate` so the
        // visible-page check stays in one place.
        EngineAction::CommitCandidateId { .. } => {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
    };
    Ok(mapped)
}

/// Returns the candidate id of a candidate-id commit action, if any.
pub const fn candidate_id(action: EngineAction) -> Option<u32> {
    match action {
        EngineAction::CommitCandidateId { candidate_id } => Some(candidate_id),
        _ => None,
    }
}

fn key_stroke(stroke: KeyStrokeView) -> KeyStroke {
    KeyStroke {
        virtual_key: stroke.virtual_key,
        unicode: stroke.unicode,
        modifiers: Modifiers(stroke.modifiers.0),
        timestamp_ms: stroke.timestamp_ms,
    }
}

#[cfg(test)]
mod tests {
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
        assert_eq!(view.page_count, 1);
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
            action(EngineAction::Page { delta: -1 }).expect("page maps"),
            Action::Page { delta: -1 }
        );
        assert_eq!(
            action(EngineAction::SelectCandidate { ordinal: 2 }).expect("selection maps"),
            Action::SelectCandidate { ordinal: 2 }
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
}
