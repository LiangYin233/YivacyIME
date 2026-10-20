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
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use yivacy_ipc::engine::{KeyEventPhase, KeyModifiers, SessionView};
use yivacy_ipc::{CandidateSnapshot, CandidateViewport, ScreenRect};

/// Coalesces refresh targets while retaining ownership of a running worker.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct CandidateRefresh {
    next_id: u64,
    pending: Option<u64>,
    running: Option<u64>,
}

impl CandidateRefresh {
    pub(crate) fn schedule(&mut self) {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.pending = Some(self.next_id);
    }

    pub(crate) fn cancel(&mut self) {
        self.pending = None;
    }

    pub(crate) fn pending(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn start(&mut self) -> Option<u64> {
        if self.running.is_some() {
            return None;
        }
        let id = self.pending?;
        self.running = Some(id);
        Some(id)
    }

    pub(crate) fn complete(&mut self, id: u64) -> bool {
        if self.running != Some(id) {
            return false;
        }
        self.running = None;
        true
    }

    pub(crate) fn running(&self) -> Option<u64> {
        self.running
    }

    pub(crate) fn matches(&self, id: u64) -> bool {
        self.pending == Some(id)
    }
}

/// Orders host keys behind a navigation report without waiting on the key thread.
#[derive(Default)]
pub(crate) struct CandidateNavigation {
    pub(crate) navigation_id: u32,
    waiting_since: Option<Instant>,
    keys: VecDeque<TsfKeyEvent>,
}

impl CandidateNavigation {
    pub(crate) fn current_viewport<'a>(
        &self,
        viewport: Option<&'a CandidateViewport>,
    ) -> Option<&'a CandidateViewport> {
        viewport.filter(|viewport| !self.pending() && viewport.navigation_id == self.navigation_id)
    }

    pub(crate) fn begin(&mut self, navigation_id: u32) {
        self.navigation_id = navigation_id;
        self.waiting_since = Some(Instant::now());
    }

    pub(crate) fn acknowledge(&mut self, navigation_id: u32) -> bool {
        if navigation_id != self.navigation_id {
            return false;
        }
        self.waiting_since = None;
        true
    }

    pub(crate) fn pending(&self) -> bool {
        self.waiting_since.is_some()
    }

    pub(crate) fn expired(&self) -> bool {
        self.waiting_since
            .is_some_and(|since| since.elapsed() >= Duration::from_millis(500))
    }

    pub(crate) fn push(&mut self, event: TsfKeyEvent) -> bool {
        if self.keys.len() == 64 {
            return false;
        }
        self.keys.push_back(event);
        true
    }

    pub(crate) fn has_queued_key_down(&self, event: TsfKeyEvent) -> bool {
        event.phase == KeyEventPhase::Up
            && self.keys.iter().any(|queued| {
                queued.phase == KeyEventPhase::Down
                    && queued.virtual_key == event.virtual_key
                    && queued.scan_code == event.scan_code
                    && queued.extended == event.extended
            })
    }

    pub(crate) fn has_queued_shifted_key_down(&self) -> bool {
        self.keys.iter().any(|queued| {
            queued.phase == KeyEventPhase::Down && queued.modifiers.0 & KeyModifiers::SHIFT != 0
        })
    }

    pub(crate) fn take_ready_keys(&mut self) -> Vec<TsfKeyEvent> {
        if self.pending() {
            Vec::new()
        } else {
            self.keys.drain(..).collect()
        }
    }

    pub(crate) fn reset_view(&mut self) {
        self.navigation_id = 0;
        self.waiting_since = None;
    }

    pub(crate) fn clear(&mut self) {
        self.reset_view();
        self.keys.clear();
    }

    /// Preserve typed text when the UI or owning context disappears mid-navigation.
    pub(crate) fn append_fallback_text(&mut self, text: &mut Vec<u16>) {
        for event in self.keys.drain(..) {
            if event.phase == KeyEventPhase::Up {
                continue;
            }
            if event.virtual_key == virtual_key::BACKSPACE {
                if text
                    .pop()
                    .is_some_and(|unit| (0xdc00..=0xdfff).contains(&unit))
                {
                    text.pop();
                }
            } else if let Some(ch) = event
                .unicode
                .or_else(|| ascii_from_virtual_key(event.virtual_key))
            {
                // Digits and Enter were consumed as selection commands.
                if !ch.is_control() && !('1'..='9').contains(&ch) {
                    text.extend(ch.encode_utf16(&mut [0; 2]).iter().copied());
                }
            }
        }
    }
}

/// Tracks the candidate surface independently from whether a backend
/// composition is active. Content updates and document-focus events each own
/// their visibility decision, just as the TSF candidate surface does.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct CandidateVisibility {
    visible: bool,
}

impl CandidateVisibility {
    pub(crate) fn is_visible(&self) -> bool {
        self.visible
    }

    /// A content refresh shows the surface only while its composition is live.
    pub(crate) fn on_view_update(&mut self, composing: bool) -> bool {
        self.visible = composing;
        self.visible
    }

    /// Leaving the owning document hides the surface; returning does not restore it.
    pub(crate) fn on_document_focus(&mut self, matches_candidate_document: bool) -> bool {
        if !matches_candidate_document {
            self.hide();
        }
        self.visible
    }

    /// Losing the text service's foreground focus ends the live surface.
    pub(crate) fn on_service_focus_lost(&mut self) -> bool {
        self.hide()
    }

    pub(crate) fn hide(&mut self) -> bool {
        self.visible = false;
        self.visible
    }

    /// A host termination leaves a still-live backend composition visible.
    pub(crate) fn on_composition_terminated(&mut self, composing: bool) -> bool {
        if !composing {
            self.visible = false;
        }
        self.visible
    }
}

/// Virtual-key values used by the bridge. They intentionally match Win32 VK_* values.
pub mod virtual_key {
    pub const BACKSPACE: u16 = 0x08;
    pub const ENTER: u16 = 0x0d;
    pub const SHIFT: u16 = 0x10;
    pub const ESCAPE: u16 = 0x1b;
    pub const PAGE_UP: u16 = 0x21;
    pub const PAGE_DOWN: u16 = 0x22;
    pub const LEFT: u16 = 0x25;
    pub const UP: u16 = 0x26;
    pub const RIGHT: u16 = 0x27;
    pub const DOWN: u16 = 0x28;
    pub const DELETE: u16 = 0x2e;
    pub const LEFT_SHIFT: u16 = 0xa0;
    pub const RIGHT_SHIFT: u16 = 0xa1;
}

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

/// Current text-input mode projected by the Windows language bar.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum InputMode {
    #[default]
    Chinese,
    English,
}

/// Returns the ASCII character a virtual key types when the mapping is
/// one-to-one. Letters are reported lowercased for full-Pinyin input.
pub fn ascii_from_virtual_key(virtual_key: u16) -> Option<char> {
    if (b'A' as u16..=b'Z' as u16).contains(&virtual_key) {
        char::from_u32(u32::from(virtual_key + 32))
    } else if (b'0' as u16..=b'9' as u16).contains(&virtual_key) {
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
    if !(b'A' as u16..=b'Z' as u16).contains(&virtual_key) {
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
        candidates_selectable: false,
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
        candidates_selectable: false,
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
