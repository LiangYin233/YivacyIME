//! Platform-neutral TSF event and engine-view adaptation.
//!
//! The Windows COM adapter owns `ITfContext` and edit-session lifetimes. This
//! module owns only normalized event values and the projection of one immutable
//! backend view onto the candidate-window wire value, so the same
//! `TsfKeyEvent` contract can be exercised without a host application.
//!
//! This module compiles against `yivacy-ipc` only: the TSF bridge must not link
//! algorithm crates, otherwise an algorithm change would force a bridge rebuild
//! and a TSF host restart.

use serde::{Deserialize, Serialize};
use yivacy_ipc::engine::key_codes::{VK_0, VK_9, VK_A, VK_Z};
pub use yivacy_ipc::engine::InputMode;
use yivacy_ipc::engine::{CandidateUpdateKind, KeyEventPhase, KeyModifiers, SessionView};
use yivacy_ipc::{CandidateSnapshot, ScreenRect};

/// One key event normalized by the TSF adapter before engine evaluation.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct TsfKeyEvent {
    #[serde(default)]
    pub phase: KeyEventPhase,
    pub virtual_key: u16,
    pub scan_code: u16,
    pub extended: bool,
    pub repeat: bool,
    pub unicode: Option<char>,
    pub modifiers: KeyModifiers,
    /// CapsLock toggle state: while it is on, a letter key types English text
    /// instead of starting a code composition.
    #[serde(default)]
    pub caps_lock: bool,
}

impl TsfKeyEvent {
    pub const fn text(unicode: char) -> Self {
        Self {
            phase: KeyEventPhase::Down,
            virtual_key: 0,
            scan_code: 0,
            extended: false,
            repeat: false,
            unicode: Some(unicode),
            modifiers: KeyModifiers(0),
            caps_lock: false,
        }
    }
}

/// Returns the ASCII character a virtual key types when the mapping is
/// one-to-one. Letters are reported lowercased for full-Pinyin input.
pub fn ascii_from_virtual_key(virtual_key: u16) -> Option<char> {
    if (VK_A..=VK_Z).contains(&virtual_key) {
        char::from_u32(u32::from(virtual_key + 32))
    } else if (VK_0..=VK_9).contains(&virtual_key) {
        char::from_u32(u32::from(virtual_key))
    } else {
        None
    }
}

/// Returns the letter a letter key types under the uppercase state.
///
/// The adapter reports the scalar the key actually produces, which is what the
/// start-of-composition decision reads. `capital` is the CapsLock toggle state,
/// so a letter key types an uppercase letter exactly when `shift != capital`.
pub fn letter_from_virtual_key(virtual_key: u16, shift: bool, capital: bool) -> Option<char> {
    if !(VK_A..=VK_Z).contains(&virtual_key) {
        return None;
    }
    let lowercase = char::from_u32(u32::from(virtual_key) + 32)?;
    Some(if shift != capital {
        lowercase.to_ascii_uppercase()
    } else {
        lowercase
    })
}

/// Returns true when the bridge must end live compositions and forget its
/// backend sessions.
///
/// Sessions do not survive a connection: the backend drops them when the
/// connection closes, and a restarted backend has none. A cached generation that
/// no longer matches, or a backend that is not connected, therefore means every
/// cached view is unusable.
pub const fn connection_changed(
    cached_generation: u64,
    current_generation: u64,
    connected: bool,
) -> bool {
    !connected || cached_generation != current_generation
}

/// The update that ends a composition by inserting its pending pre-edit
/// verbatim.
///
/// A key outside the input alphabet must never discard what the user typed, so
/// the bridge writes the pre-edit into the document and ends the composition in
/// one edit session, exactly as the backend-loss path does.
pub fn literal_commit_view(preedit_utf16: Vec<u16>, cursor_utf16: u32) -> SessionView {
    SessionView {
        composing: false,
        cursor_utf16: cursor_utf16.min(preedit_utf16.len() as u32),
        commit_utf16: Some(preedit_utf16.clone()),
        preedit_utf16,
        end_composition: true,
        teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
        candidates_selectable: false,
        candidate_update: CandidateUpdateKind::Replace,
        candidates: Vec::new(),
    }
}

/// The view the bridge publishes when a composition ends outside a backend
/// update.
///
/// The window layer hides the candidate surface from `visible`, so every path
/// that ends a composition publishes this: a window whose session is over must
/// not stay on screen with candidates nobody can still commit.
pub fn ended_view() -> SessionView {
    SessionView {
        composing: false,
        preedit_utf16: Vec::new(),
        cursor_utf16: 0,
        commit_utf16: None,
        end_composition: true,
        teardown_policy: yivacy_ipc::engine::TeardownPolicy::CommitPreedit,
        candidates_selectable: false,
        candidate_update: CandidateUpdateKind::Replace,
        candidates: Vec::new(),
    }
}

/// Adapts one immutable backend view to the candidate-window wire value.
///
/// The window receives the current page; the anchor comes from the TSF text extent. `visible` initially tracks
/// the live composition rather than the page. The window waits for a nonempty,
/// measured page before showing. TSF focus callbacks may later override visibility without
/// changing the cached view.
pub fn candidate_snapshot(view: &SessionView, anchor: ScreenRect) -> CandidateSnapshot {
    CandidateSnapshot {
        revision: 0,
        selected_id: None,
        visible: view.composing,
        selectable: view.candidates_selectable,
        anchor,
        candidates: view.candidates.clone(),
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(bridge);
}
