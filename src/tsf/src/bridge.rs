//! Platform-neutral TSF key policy and engine-view adaptation.
//!
//! The Windows COM adapter owns `ITfContext` and edit-session lifetimes. This
//! module owns only the deterministic key policy and the projection of one
//! immutable backend view onto the candidate-window wire value, so the same
//! `TsfKeyEvent` contract can be exercised without a host application.
//!
//! The policy answers two questions for every host key: does the bridge claim
//! it, and what happens to a live composition when it does not. A key the
//! profile cannot accept never leaves a composition behind: the pending
//! pre-edit is inserted verbatim and the key continues to the host.
//!
//! This module compiles against `yivacy-ipc` only: the TSF bridge must not link
//! algorithm crates, otherwise an algorithm change would force a bridge rebuild
//! and a TSF host restart.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use yivacy_ipc::engine::{KeyModifiers, KeyStrokeView, SessionView};
use yivacy_ipc::{
    CandidateNav, CandidateSnapshot, CandidateViewport, ProtocolErrorCode, ScreenRect,
    CANDIDATE_PROTOCOL_VERSION,
};

/// Quiet interval before the newest composition revision is ranked.
pub(crate) const CANDIDATE_REFRESH_DEBOUNCE_MS: u32 = 150;

/// Revision-bound trailing-edge debounce state for candidate refreshes.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct CandidateDebounce {
    revision: Option<u64>,
    deadline: Option<Instant>,
}

impl CandidateDebounce {
    pub(crate) fn schedule(&mut self, revision: u64, now: Instant) {
        self.revision = Some(revision);
        self.deadline = Some(
            now + Duration::from_millis(u64::from(CANDIDATE_REFRESH_DEBOUNCE_MS)),
        );
    }

    pub(crate) fn cancel(&mut self) {
        self.revision = None;
        self.deadline = None;
    }

    pub(crate) fn pending(&self) -> bool {
        self.revision.is_some() && self.deadline.is_some()
    }

    pub(crate) fn due_deadline(&self, revision: u64, now: Instant) -> Option<Instant> {
        let (Some(current), Some(deadline)) = (self.revision, self.deadline) else {
            return None;
        };
        (current == revision && deadline <= now).then_some(deadline)
    }

    pub(crate) fn matches(&self, revision: u64, deadline: Instant) -> bool {
        self.revision == Some(revision) && self.deadline == Some(deadline)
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
        revision: u64,
        viewport: Option<&'a CandidateViewport>,
    ) -> Option<&'a CandidateViewport> {
        viewport.filter(|viewport| {
            !self.pending()
                && viewport.revision == revision
                && viewport.navigation_id == self.navigation_id
        })
    }

    pub(crate) fn key_state(
        &self,
        view: &SessionView,
        revision: u64,
        viewport: Option<&CandidateViewport>,
    ) -> CompositionState {
        if self.pending() {
            return CompositionState {
                composing: view.composing,
                page_ordinals: 9,
                selected_ordinal: 0,
                candidates_selectable: view.candidates_selectable,
            };
        }
        let viewport = self.current_viewport(revision, viewport);
        CompositionState {
            composing: view.composing,
            page_ordinals: viewport.map_or(view.candidates.len() as u16, |viewport| {
                viewport.visible_ids.len() as u16
            }),
            selected_ordinal: viewport
                .and_then(|viewport| {
                    viewport.selected_id.and_then(|selected| {
                        viewport.visible_ids.iter().position(|id| *id == selected)
                    })
                })
                .map_or(0, |index| (index + 1) as u16),
            candidates_selectable: view.candidates_selectable,
        }
    }

    pub(crate) fn candidate_id(
        &self,
        view: &SessionView,
        revision: u64,
        viewport: Option<&CandidateViewport>,
        ordinal: u16,
    ) -> Option<u32> {
        if self.pending() {
            return None;
        }
        let index = usize::from(ordinal).checked_sub(1)?;
        match self.current_viewport(revision, viewport) {
            Some(viewport) => viewport.visible_ids.get(index).copied(),
            None => view.candidates.get(index).map(|candidate| candidate.id),
        }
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

/// One key event normalized by the TSF adapter before policy evaluation.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct TsfKeyEvent {
    pub virtual_key: u16,
    pub unicode: Option<char>,
    pub modifiers: KeyModifiers,
    /// CapsLock toggle state: while it is on, a letter key types English text
    /// instead of starting a code composition.
    #[serde(default)]
    pub caps_lock: bool,
    pub timestamp_ms: u64,
}

impl TsfKeyEvent {
    pub const fn text(unicode: char) -> Self {
        Self {
            virtual_key: 0,
            unicode: Some(unicode),
            modifiers: KeyModifiers(0),
            caps_lock: false,
            timestamp_ms: 0,
        }
    }
}

/// Actions which the bridge can route into one backend session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TsfAction {
    Key(KeyStrokeView),
    Backspace,
    Delete,
    Commit,
    Cancel,
    /// Forward one navigation key to the candidate window, which owns the page
    /// breaks and the highlight.
    Navigate {
        nav: CandidateNav,
    },
    /// Commit the candidate the shown page numbers `ordinal`.
    ///
    /// The adapter resolves the ordinal against the viewport the window
    /// reported, so the session still rejects an id that is gone.
    CommitCandidate {
        ordinal: u16,
    },
}

/// Cached facts about one document context that a key decision needs.
///
/// Every field is read from state the bridge already holds, so a decision never
/// needs an engine round trip.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CompositionState {
    /// True while the backend session holds an uncommitted code buffer.
    pub composing: bool,
    /// Highest ordinal the shown candidate page exposes.
    pub page_ordinals: u16,
    /// Ordinal the highlight is on, or zero while the page's first candidate is
    /// only implicitly current.
    pub selected_ordinal: u16,
    /// False while the displayed rows are retained from the prior input.
    pub candidates_selectable: bool,
}

/// What the bridge does with one host key event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyRoute {
    /// The host owns the key and any live composition is left alone.
    PassThrough,
    /// The bridge claims the key and routes `action` into the session.
    Action(TsfAction),
    /// Consume a submit key whose candidate result is still pending.
    Drop,
    /// Toggle the Chinese/English input mode and consume the key.
    ToggleMode,
    /// The profile cannot accept the key. The bridge ends the live composition
    /// (the pending pre-edit is inserted verbatim) and leaves the key to the
    /// host, which types the character it produced.
    EndComposition,
}

/// Current text-input mode projected by the Windows language bar.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum InputMode {
    #[default]
    Chinese,
    English,
}

/// Routes a key according to the selected input mode.
///
/// English mode deliberately leaves every key to the host application. This
/// keeps the TSF layer from creating a composition or consuming editing keys
/// while the indicator says `英`.
pub fn route_for_mode(mode: InputMode, event: TsfKeyEvent, state: CompositionState) -> KeyRoute {
    if matches!(
        event.virtual_key,
        virtual_key::SHIFT | virtual_key::LEFT_SHIFT | virtual_key::RIGHT_SHIFT
    ) {
        return KeyRoute::ToggleMode;
    }
    match mode {
        InputMode::Chinese => route_for_key(event, state),
        InputMode::English => KeyRoute::PassThrough,
    }
}

/// Routes one host key event.
///
/// The built-in pinyin profile fixes what this policy accepts: a lowercase
/// letter typed with CapsLock off starts and extends a composition, the number
/// keys `1`-`9` put the candidate they number on screen, the arrow keys move the
/// candidate highlight, and every other key that types text ends the composition
/// rather than extending it.
///
/// An open composition keeps taking letters whatever CapsLock says, so caps mode
/// never pushes pending input on screen: it only decides whether a letter starts
/// a composition at all.
///
/// This is a pure function over cached state: it never touches the backend, the
/// document, or the candidate window, which is what lets `OnTestKeyDown` answer
/// without an inter-process round trip.
pub fn route_for_key(event: TsfKeyEvent, state: CompositionState) -> KeyRoute {
    if event.modifiers.has_host_shortcut() {
        return KeyRoute::PassThrough;
    }
    match event.virtual_key {
        virtual_key::BACKSPACE => claim(TsfAction::Backspace, state.composing),
        virtual_key::DELETE => claim(TsfAction::Delete, state.composing),
        virtual_key::ESCAPE => claim(TsfAction::Cancel, state.composing),
        virtual_key::ENTER => enter_route(state),
        // PageUp/PageDown and the arrow pairs are navigation, and the window owns
        // the page breaks; the bridge forwards the raw direction and lets the
        // window decide whether the highlight moves or the page turns.
        virtual_key::PAGE_UP => move_selection(state, -1, PageStep::Page),
        virtual_key::PAGE_DOWN => move_selection(state, 1, PageStep::Page),
        virtual_key::UP | virtual_key::LEFT => move_selection(state, -1, PageStep::Row),
        virtual_key::DOWN | virtual_key::RIGHT => move_selection(state, 1, PageStep::Row),
        // The Shift key ends the composition instead of extending it, so the
        // symbol it produces (`!`, `@`, `+`) reaches the host with no candidate
        // number key left to claim it.
        virtual_key::SHIFT | virtual_key::LEFT_SHIFT | virtual_key::RIGHT_SHIFT => {
            end_or_pass(state.composing)
        }
        _ => route_text_key(event, state),
    }
}

/// Which navigation unit one key moves by.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PageStep {
    Row,
    Page,
}

/// Editing keys act on the composition, so they are claimed only while it lives.
const fn claim(action: TsfAction, composing: bool) -> KeyRoute {
    if composing {
        KeyRoute::Action(action)
    } else {
        KeyRoute::PassThrough
    }
}

/// A key that ends a live composition and belongs to the host otherwise.
const fn end_or_pass(composing: bool) -> KeyRoute {
    if composing {
        KeyRoute::EndComposition
    } else {
        KeyRoute::PassThrough
    }
}

/// Enter commits the row the window reports as highlighted, or the first row
/// when nothing is highlighted. The window resolves the ordinal to a candidate
/// id; a plain commit is the fallback while no page is shown.
fn enter_route(state: CompositionState) -> KeyRoute {
    if !state.composing {
        return KeyRoute::PassThrough;
    }
    if !state.candidates_selectable {
        return KeyRoute::Drop;
    }
    if state.page_ordinals == 0 {
        return KeyRoute::Action(TsfAction::Commit);
    }
    KeyRoute::Action(TsfAction::CommitCandidate {
        ordinal: state.selected_ordinal.max(1),
    })
}

/// Forwards one navigation key to the window.
///
/// The window owns the page breaks, so the bridge never clamps or turns a page:
/// it only reports the direction while a page is on screen.
fn move_selection(state: CompositionState, delta: i8, step: PageStep) -> KeyRoute {
    if !state.composing || state.page_ordinals == 0 {
        // Nothing to pick: the arrow keeps its host meaning.
        return KeyRoute::PassThrough;
    }
    let nav = match step {
        PageStep::Row => CandidateNav::Move { delta },
        PageStep::Page => CandidateNav::Page { delta },
    };
    KeyRoute::Action(TsfAction::Navigate { nav })
}

/// Routes one key that may type text.
fn route_text_key(event: TsfKeyEvent, state: CompositionState) -> KeyRoute {
    match typed_key(event) {
        None => KeyRoute::PassThrough,
        Some(TypedKey::Char(character)) if ('1'..='9').contains(&character) => {
            if !state.composing {
                // Without a composition a digit belongs to the host.
                return KeyRoute::PassThrough;
            }
            if event.modifiers.0 & KeyModifiers::SHIFT != 0 {
                // A shifted digit types a symbol, so it cannot number a
                // candidate.
                return KeyRoute::EndComposition;
            }
            let ordinal = character as u16 - '0' as u16;
            if ordinal <= state.page_ordinals {
                if state.candidates_selectable {
                    KeyRoute::Action(TsfAction::CommitCandidate { ordinal })
                } else {
                    KeyRoute::Drop
                }
            } else {
                // A number the page does not number is plain text: it cannot
                // pick a candidate, so it ends the composition.
                KeyRoute::EndComposition
            }
        }
        Some(TypedKey::Char(character)) if character.is_ascii_alphabetic() => {
            if !state.composing && !starts_composition(event, character) {
                // CapsLock on, or Shift held, makes the letter English text, so
                // the host types it and no composition starts.
                return KeyRoute::PassThrough;
            }
            KeyRoute::Action(TsfAction::Key(KeyStrokeView {
                virtual_key: event.virtual_key,
                unicode: Some(character.to_ascii_lowercase()),
                modifiers: event.modifiers,
                timestamp_ms: event.timestamp_ms,
            }))
        }
        Some(_) => end_or_pass(state.composing),
    }
}

/// Returns true when a letter may start a code composition.
///
/// The code alphabet only takes a lowercase letter typed with CapsLock off and
/// Shift released; with either one the key types English text, which belongs to
/// the host. A live composition never consults this: it keeps taking letters, so
/// caps mode cannot push pending input on screen.
fn starts_composition(event: TsfKeyEvent, character: char) -> bool {
    character.is_ascii_lowercase()
        && !event.caps_lock
        && event.modifiers.0 & KeyModifiers::SHIFT == 0
}

/// How one key event produces text.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TypedKey {
    /// A character this crate can name from the event itself.
    Char(char),
    /// A key the host layout resolves to text this crate cannot name without
    /// translating the layout, such as an OEM punctuation key.
    Unnamed,
}

/// Classifies the text one key event produces.
fn typed_key(event: TsfKeyEvent) -> Option<TypedKey> {
    if let Some(unicode) = event.unicode {
        return Some(TypedKey::Char(unicode));
    }
    if let Some(unicode) = ascii_from_virtual_key(event.virtual_key) {
        return Some(TypedKey::Char(unicode));
    }
    is_text_key(event.virtual_key).then_some(TypedKey::Unnamed)
}

/// Returns the ASCII character a virtual key types when the mapping is
/// one-to-one. Letters are reported lowercased: the profile normalizes case.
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

/// Returns true when the layout resolves this virtual key to text.
///
/// Only the key ranges that type text are listed, so every other key - a
/// modifier, an arrow, a function key, CapsLock itself - is handed to the host
/// untouched and stays outside the composition lifetime.
const fn is_text_key(virtual_key: u16) -> bool {
    matches!(
        virtual_key,
        // space, digits 0-9, letters A-Z
        0x20 | 0x30..=0x39 | 0x41..=0x5a
        // numpad digits and operators: the adapter names no character for these
        // keys, so they are host text that ends a composition like `0` does
        | 0x60..=0x6f
        // OEM punctuation: ; = , - . / ` [ \ ] '
        | 0xba..=0xc0 | 0xdb..=0xde
        // the extra key of ISO layouts
        | 0xe2
    )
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
/// A key the profile cannot accept must never discard what the user typed, so
/// the bridge writes the pre-edit into the document and ends the composition in
/// one edit session, exactly as the backend-loss path does. The revision is not
/// backend state: this update carries none.
pub fn literal_commit_view(preedit_utf16: Vec<u16>, cursor_utf16: u32) -> SessionView {
    SessionView {
        revision: 0,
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
pub fn ended_view(revision: u64) -> SessionView {
    SessionView {
        revision,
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
/// The window receives the current page and the revision needed for stale-action
/// checks; the anchor comes from the TSF text extent. `visible` initially tracks
/// the live composition rather than the page, so an empty candidate page still
/// shows the surface. TSF focus callbacks may later override visibility without
/// changing the cached view.
pub fn candidate_snapshot(
    view: &SessionView,
    revision: u64,
    anchor: ScreenRect,
) -> Result<CandidateSnapshot, ProtocolErrorCode> {
    let snapshot = CandidateSnapshot {
        protocol_version: CANDIDATE_PROTOCOL_VERSION,
        revision,
        visible: view.composing,
        selectable: view.candidates_selectable,
        anchor,
        candidates: view.candidates.clone(),
    };
    snapshot.validate()?;
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(bridge);
}
