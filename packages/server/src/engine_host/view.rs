//! Projection from internal session state onto the engine wire contract.
//!
//! The bridge consumes `SessionView` directly: it never re-derives UTF-16
//! lengths or visibility from internal structures.

use yivacy_engine::{
    Action, Candidate, CandidateAttribute, ConfigInputMode, KeyEventPhase as EngineKeyEventPhase,
    KeyStroke, Modifiers, PhysicalKeyStroke, Snapshot, SnapshotStatus,
};
use yivacy_ipc::engine::{
    CandidateUpdateKind, EditAction, InputMode as IpcInputMode, KeyEventPhase as IpcKeyEventPhase,
    KeyStrokeView, SessionView,
};

/// Immutable view of one internal snapshot.
pub fn session_view(
    snapshot: &Snapshot,
    candidates_selectable: bool,
    teardown_policy: yivacy_engine::TeardownPolicy,
) -> SessionView {
    let mut view = retained_session_view(snapshot, candidates_selectable, teardown_policy);
    view.candidate_update = CandidateUpdateKind::Replace;
    view.candidates = snapshot.candidates.iter().map(candidate_item).collect();
    view
}

/// A composition edit that retains the already-published candidate contents.
pub fn retained_session_view(
    snapshot: &Snapshot,
    candidates_selectable: bool,
    teardown_policy: yivacy_engine::TeardownPolicy,
) -> SessionView {
    SessionView {
        composing: !snapshot.preedit.is_empty(),
        preedit_utf16: snapshot.preedit.encode_utf16().collect(),
        cursor_utf16: snapshot.cursor_utf16,
        commit_utf16: snapshot
            .committed
            .as_ref()
            .map(|commit| commit.text.encode_utf16().collect()),
        end_composition: matches!(snapshot.status, SnapshotStatus::Idle),
        teardown_policy,
        candidates_selectable,
        candidate_update: CandidateUpdateKind::Keep,
        candidates: Vec::new(),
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

fn candidate_item(candidate: &Candidate) -> yivacy_ipc::CandidateItem {
    yivacy_ipc::CandidateItem {
        id: candidate.id,
        text: candidate.text.clone(),
        annotation: display_annotation(candidate),
    }
}

/// Formats engine properties at the display boundary.
fn display_annotation(candidate: &Candidate) -> Option<String> {
    let mut labels: Vec<&str> = candidate
        .attributes
        .iter()
        .filter_map(|attribute| match attribute {
            CandidateAttribute::Abbreviation => None,
            CandidateAttribute::Correction => Some("纠错"),
            CandidateAttribute::Gram => Some("gram"),
            CandidateAttribute::User => Some("user"),
        })
        .collect();
    if let Some(annotation) = candidate.annotation.as_deref() {
        labels.push(annotation);
    }
    (!labels.is_empty()).then(|| labels.join(" · "))
}

pub(super) fn key_stroke(stroke: KeyStrokeView) -> KeyStroke {
    KeyStroke {
        virtual_key: stroke.virtual_key,
        unicode: stroke.unicode,
        modifiers: Modifiers(stroke.modifiers.0),
    }
}

pub(super) fn to_engine_physical_key_stroke(stroke: KeyStrokeView) -> PhysicalKeyStroke {
    PhysicalKeyStroke {
        virtual_key: stroke.virtual_key,
        scan_code: stroke.scan_code,
        extended: stroke.extended,
        repeat: stroke.repeat,
        caps_lock: stroke.caps_lock,
        unicode: stroke.unicode,
        modifiers: stroke.modifiers.0,
    }
}

pub(super) fn to_engine_input_mode(mode: IpcInputMode) -> ConfigInputMode {
    match mode {
        IpcInputMode::Chinese => ConfigInputMode::Chinese,
        IpcInputMode::English => ConfigInputMode::English,
    }
}

pub(super) fn to_engine_key_event_phase(phase: IpcKeyEventPhase) -> EngineKeyEventPhase {
    match phase {
        IpcKeyEventPhase::Down => EngineKeyEventPhase::Down,
        IpcKeyEventPhase::Up => EngineKeyEventPhase::Up,
    }
}
