//! Projection from internal session state onto the engine wire contract.
//!
//! The bridge consumes `SessionView` directly: it never re-derives UTF-16
//! lengths, candidate ordinals, or visibility from internal structures.

use yivacy_engine::{
    Action, Candidate, CandidateKind as EngineCandidateKind, ErrorCode, KeyStroke, Modifiers,
    Snapshot, SnapshotStatus, YivacyError,
};
use yivacy_ipc::engine::{EditAction, EngineAction, KeyStrokeView, SessionView};

/// Immutable view of one internal snapshot.
pub fn session_view(snapshot: &Snapshot, candidates_selectable: bool) -> SessionView {
    SessionView {
        composing: !snapshot.preedit.is_empty(),
        preedit_utf16: snapshot.preedit.encode_utf16().collect(),
        cursor_utf16: snapshot.cursor_utf16,
        commit_utf16: snapshot
            .committed
            .as_ref()
            .map(|commit| commit.text.encode_utf16().collect()),
        end_composition: matches!(snapshot.status, SnapshotStatus::Idle),
        candidates_selectable,
        candidates: snapshot
            .candidates
            .iter()
            .enumerate()
            .map(|(index, candidate)| candidate_item(candidate, index))
            .collect(),
    }
}

/// Maps a deferred-ranking edit onto the internal action model.
pub fn edit_action(action: EditAction) -> Action {
    match action {
        EditAction::Key(stroke) => Action::Key(key_stroke(stroke)),
        EditAction::Backspace => Action::Backspace,
        EditAction::Delete => Action::Delete,
    }
}

fn candidate_item(candidate: &Candidate, index: usize) -> yivacy_ipc::CandidateItem {
    yivacy_ipc::CandidateItem {
        id: candidate.id,
        ordinal: u16::try_from(index + 1).unwrap_or(u16::MAX),
        kind: match candidate.kind {
            EngineCandidateKind::Sentence => yivacy_ipc::CandidateKind::Sentence,
            EngineCandidateKind::Word => yivacy_ipc::CandidateKind::Word,
            EngineCandidateKind::Character => yivacy_ipc::CandidateKind::Character,
        },
        text: candidate.text.clone(),
        annotation: display_annotation(candidate.annotation.as_deref()),
    }
}

/// Hides the engine-internal abbreviation label from the candidate window.
fn display_annotation(annotation: Option<&str>) -> Option<String> {
    let labels: Vec<&str> = annotation?
        .split(" · ")
        .filter(|label| *label != "abbrev")
        .collect();
    (!labels.is_empty()).then(|| labels.join(" · "))
}

/// Maps one wire action onto the internal action model.
pub fn action(action: EngineAction) -> Result<Action, YivacyError> {
    let mapped = match action {
        EngineAction::Key(stroke) => Action::Key(key_stroke(stroke)),
        EngineAction::Backspace => Action::Backspace,
        EngineAction::Delete => Action::Delete,
        EngineAction::Cancel => Action::Cancel,
        EngineAction::Commit => Action::Commit,
        // Candidate-id commits go through `Session::commit_candidate` so the
        // candidate-list check stays in one place.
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
    }
}
