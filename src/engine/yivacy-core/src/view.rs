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
        timestamp_ms: stroke.timestamp_ms,
    }
}

#[cfg(test)]
mod tests;
