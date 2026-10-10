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
use yivacy_ipc::engine::{KeyModifiers, KeyStrokeView, SessionView};
use yivacy_ipc::{CandidateSnapshot, ProtocolErrorCode, ScreenRect, CANDIDATE_PROTOCOL_VERSION};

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
    Page {
        delta: i8,
    },
    /// Move the candidate highlight to `ordinal` without committing it.
    ///
    /// The arrow keys pick a candidate; `1`-`9` and Enter then put the picked
    /// candidate on screen.
    SelectCandidate {
        ordinal: u16,
    },
    /// Commit the candidate the shown page numbers `ordinal`.
    ///
    /// The adapter resolves the ordinal against the page it sent and commits
    /// that candidate id, so the session still rejects an id that has left the
    /// visible page.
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
}

/// What the bridge does with one host key event.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyRoute {
    /// The host owns the key and any live composition is left alone.
    PassThrough,
    /// The bridge claims the key and routes `action` into the session.
    Action(TsfAction),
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
        virtual_key::ENTER => claim(TsfAction::Commit, state.composing),
        virtual_key::PAGE_UP => claim(TsfAction::Page { delta: -1 }, state.composing),
        virtual_key::PAGE_DOWN => claim(TsfAction::Page { delta: 1 }, state.composing),
        // Either arrow pair moves the highlight, which is how a candidate is
        // picked from the keyboard before Enter or a number key commits it.
        virtual_key::UP | virtual_key::LEFT => move_selection(state, -1),
        virtual_key::DOWN | virtual_key::RIGHT => move_selection(state, 1),
        // The Shift key ends the composition instead of extending it, so the
        // symbol it produces (`!`, `@`, `+`) reaches the host with no candidate
        // number key left to claim it.
        virtual_key::SHIFT | virtual_key::LEFT_SHIFT | virtual_key::RIGHT_SHIFT => {
            end_or_pass(state.composing)
        }
        _ => route_text_key(event, state),
    }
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

/// Moves the candidate highlight one row and clamps it to the page.
fn move_selection(state: CompositionState, delta: i16) -> KeyRoute {
    if !state.composing || state.page_ordinals == 0 {
        // Nothing to pick: the arrow keeps its host meaning.
        return KeyRoute::PassThrough;
    }
    // No row is highlighted yet, so the page's first candidate is the one the
    // highlight starts from - the same candidate Enter commits while nothing is
    // highlighted. "Next" therefore moves off it and "previous" lands on it.
    let current = i32::from(state.selected_ordinal.max(1));
    let target = (current + i32::from(delta)).clamp(1, i32::from(state.page_ordinals));
    KeyRoute::Action(TsfAction::SelectCandidate {
        ordinal: target as u16,
    })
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
                KeyRoute::Action(TsfAction::CommitCandidate { ordinal })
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
        page_index: 0,
        page_count: 0,
        selected_candidate_id: None,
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
        page_index: 0,
        page_count: 0,
        selected_candidate_id: None,
        candidates: Vec::new(),
    }
}

/// Adapts one immutable backend view to the candidate-window wire value.
///
/// The window receives the current page and the revision needed for stale-action
/// checks; the anchor comes from the TSF text extent. `visible` tracks the live
/// composition rather than the page: a composing session with no candidate rows
/// still shows the surface, so an empty page never makes the window vanish.
pub fn candidate_snapshot(
    view: &SessionView,
    context_id: &str,
    anchor: ScreenRect,
) -> Result<CandidateSnapshot, ProtocolErrorCode> {
    let snapshot = CandidateSnapshot {
        protocol_version: CANDIDATE_PROTOCOL_VERSION,
        context_id: context_id.to_owned(),
        revision: view.revision,
        visible: view.composing,
        page_index: view.page_index,
        page_count: view.page_count,
        selected_candidate_id: view.selected_candidate_id,
        anchor,
        candidates: view.candidates.clone(),
    };
    snapshot.validate()?;
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::{
        ascii_from_virtual_key, candidate_snapshot, connection_changed, ended_view,
        letter_from_virtual_key, literal_commit_view, route_for_key, route_for_mode, virtual_key,
        CompositionState, InputMode, KeyRoute, TsfAction, TsfKeyEvent,
    };
    use yivacy_ipc::engine::{KeyModifiers, KeyStrokeView, SessionView};
    use yivacy_ipc::{CandidateItem, ScreenRect};

    const IDLE: CompositionState = CompositionState {
        composing: false,
        page_ordinals: 0,
        selected_ordinal: 0,
    };

    fn composing(page_ordinals: u16) -> CompositionState {
        CompositionState {
            composing: true,
            page_ordinals,
            selected_ordinal: 0,
        }
    }

    fn highlighted(page_ordinals: u16, selected_ordinal: u16) -> CompositionState {
        CompositionState {
            composing: true,
            page_ordinals,
            selected_ordinal,
        }
    }

    fn key(code: u16) -> TsfKeyEvent {
        TsfKeyEvent {
            virtual_key: code,
            ..TsfKeyEvent::default()
        }
    }

    fn shifted(code: u16) -> TsfKeyEvent {
        TsfKeyEvent {
            virtual_key: code,
            modifiers: KeyModifiers(KeyModifiers::SHIFT),
            ..TsfKeyEvent::default()
        }
    }

    fn caps_locked(character: char) -> TsfKeyEvent {
        TsfKeyEvent {
            unicode: Some(character),
            caps_lock: true,
            ..TsfKeyEvent::default()
        }
    }

    /// CapsLock on and Shift held, which types a lowercase letter.
    fn caps_locked_shifted(character: char) -> TsfKeyEvent {
        TsfKeyEvent {
            unicode: Some(character),
            modifiers: KeyModifiers(KeyModifiers::SHIFT),
            caps_lock: true,
            ..TsfKeyEvent::default()
        }
    }

    fn view(composing: bool, candidates: Vec<CandidateItem>) -> SessionView {
        SessionView {
            revision: 7,
            composing,
            preedit_utf16: if composing {
                "shu".encode_utf16().collect()
            } else {
                Vec::new()
            },
            cursor_utf16: if composing { 3 } else { 0 },
            commit_utf16: None,
            end_composition: !composing,
            page_index: 0,
            page_count: u16::from(!candidates.is_empty()),
            selected_candidate_id: None,
            candidates,
        }
    }

    fn candidate(id: u32, ordinal: u16, text: &str) -> CandidateItem {
        CandidateItem {
            id,
            ordinal,
            text: text.to_owned(),
            annotation: None,
        }
    }

    #[test]
    fn host_shortcuts_and_control_keys_are_never_claimed() {
        for state in [IDLE, composing(9)] {
            assert_eq!(
                route_for_key(TsfKeyEvent::text('s'), state),
                KeyRoute::Action(TsfAction::Key(KeyStrokeView::text('s')))
            );
            for modifier in [
                KeyModifiers::CONTROL,
                KeyModifiers::ALT,
                KeyModifiers::SUPER,
            ] {
                assert_eq!(
                    route_for_key(
                        TsfKeyEvent {
                            unicode: Some('a'),
                            modifiers: KeyModifiers(modifier),
                            ..TsfKeyEvent::default()
                        },
                        state
                    ),
                    KeyRoute::PassThrough
                );
            }
            // An unassigned function key types no text at all.
            assert_eq!(route_for_key(key(0x70), state), KeyRoute::PassThrough);
        }
    }

    #[test]
    fn input_mode_switch_controls_key_consumption() {
        assert!(matches!(
            route_for_mode(InputMode::Chinese, TsfKeyEvent::text('a'), IDLE),
            KeyRoute::Action(TsfAction::Key(_))
        ));
        assert_eq!(
            route_for_mode(InputMode::English, TsfKeyEvent::text('a'), IDLE),
            KeyRoute::PassThrough
        );
        assert_eq!(
            route_for_mode(
                InputMode::English,
                key(virtual_key::BACKSPACE),
                composing(9)
            ),
            KeyRoute::PassThrough
        );
        assert_eq!(
            route_for_mode(InputMode::Chinese, key(virtual_key::SHIFT), composing(9)),
            KeyRoute::ToggleMode
        );
        assert_eq!(
            route_for_mode(InputMode::English, key(virtual_key::SHIFT), IDLE),
            KeyRoute::ToggleMode
        );
    }

    #[test]
    fn editing_keys_are_claimed_only_while_composing() {
        for (code, action) in [
            (virtual_key::BACKSPACE, TsfAction::Backspace),
            (virtual_key::DELETE, TsfAction::Delete),
            (virtual_key::ESCAPE, TsfAction::Cancel),
            (virtual_key::ENTER, TsfAction::Commit),
            (virtual_key::PAGE_UP, TsfAction::Page { delta: -1 }),
            (virtual_key::PAGE_DOWN, TsfAction::Page { delta: 1 }),
        ] {
            assert_eq!(route_for_key(key(code), IDLE), KeyRoute::PassThrough);
            assert_eq!(
                route_for_key(key(code), composing(9)),
                KeyRoute::Action(action)
            );
        }
    }

    #[test]
    fn number_keys_put_the_candidate_they_number_on_screen() {
        assert_eq!(
            route_for_key(key(b'3' as u16), composing(9)),
            KeyRoute::Action(TsfAction::CommitCandidate { ordinal: 3 })
        );
        // A digit the page does not number cannot pick a candidate.
        assert_eq!(
            route_for_key(key(b'3' as u16), composing(2)),
            KeyRoute::EndComposition
        );
        // Without a composition a digit belongs to the host.
        assert_eq!(route_for_key(key(b'3' as u16), IDLE), KeyRoute::PassThrough);
        // Shift turns the digit into a symbol, which ends the composition.
        assert_eq!(
            route_for_key(shifted(b'3' as u16), composing(9)),
            KeyRoute::EndComposition
        );
    }

    #[test]
    fn arrows_move_the_candidate_highlight() {
        // Nothing highlighted yet: the first candidate is implicitly current.
        assert_eq!(
            route_for_key(key(virtual_key::DOWN), composing(9)),
            KeyRoute::Action(TsfAction::SelectCandidate { ordinal: 2 })
        );
        assert_eq!(
            route_for_key(key(virtual_key::RIGHT), composing(9)),
            KeyRoute::Action(TsfAction::SelectCandidate { ordinal: 2 })
        );
        assert_eq!(
            route_for_key(key(virtual_key::UP), composing(9)),
            KeyRoute::Action(TsfAction::SelectCandidate { ordinal: 1 })
        );
        assert_eq!(
            route_for_key(key(virtual_key::LEFT), composing(9)),
            KeyRoute::Action(TsfAction::SelectCandidate { ordinal: 1 })
        );
        // A highlighted row moves by one and stays on the page.
        assert_eq!(
            route_for_key(key(virtual_key::DOWN), highlighted(9, 3)),
            KeyRoute::Action(TsfAction::SelectCandidate { ordinal: 4 })
        );
        assert_eq!(
            route_for_key(key(virtual_key::UP), highlighted(9, 3)),
            KeyRoute::Action(TsfAction::SelectCandidate { ordinal: 2 })
        );
        assert_eq!(
            route_for_key(key(virtual_key::DOWN), highlighted(9, 9)),
            KeyRoute::Action(TsfAction::SelectCandidate { ordinal: 9 })
        );
        assert_eq!(
            route_for_key(key(virtual_key::UP), highlighted(9, 1)),
            KeyRoute::Action(TsfAction::SelectCandidate { ordinal: 1 })
        );
        // Without a page to pick from the arrow keeps its host meaning.
        assert_eq!(
            route_for_key(key(virtual_key::DOWN), IDLE),
            KeyRoute::PassThrough
        );
        assert_eq!(
            route_for_key(key(virtual_key::DOWN), composing(0)),
            KeyRoute::PassThrough
        );
    }

    #[test]
    fn shift_ends_the_composition() {
        for code in [
            virtual_key::SHIFT,
            virtual_key::LEFT_SHIFT,
            virtual_key::RIGHT_SHIFT,
        ] {
            assert_eq!(
                route_for_key(key(code), composing(9)),
                KeyRoute::EndComposition
            );
            assert_eq!(route_for_key(key(code), IDLE), KeyRoute::PassThrough);
        }
    }

    #[test]
    fn text_keys_outside_the_code_alphabet_end_the_composition() {
        // `0`, an OEM punctuation key, an apostrophe, and the space bar all type
        // text the pinyin code alphabet does not contain.
        for event in [
            key(b'0' as u16),
            key(0xbb),
            key(0xde),
            key(0x20),
            TsfKeyEvent::text('😀'),
        ] {
            assert_eq!(
                route_for_key(event, composing(9)),
                KeyRoute::EndComposition,
                "{event:?} must end the composition"
            );
            assert_eq!(
                route_for_key(event, IDLE),
                KeyRoute::PassThrough,
                "{event:?} belongs to the host while nothing is composing"
            );
        }
    }

    #[test]
    fn a_letter_only_starts_a_composition_when_the_code_alphabet_takes_it() {
        assert_eq!(
            route_for_key(TsfKeyEvent::text('a'), IDLE),
            KeyRoute::Action(TsfAction::Key(KeyStrokeView::text('a')))
        );
        // CapsLock on, or Shift held, types English text: the host gets the
        // letter and no composition starts. CapsLock decides on its own, so a
        // shifted letter under CapsLock is host text as well.
        for event in [
            TsfKeyEvent::text('A'),
            caps_locked('A'),
            caps_locked('a'),
            caps_locked_shifted('a'),
        ] {
            assert_eq!(
                route_for_key(event, IDLE),
                KeyRoute::PassThrough,
                "{event:?}"
            );
        }
    }

    #[test]
    fn a_literal_commit_inserts_the_pending_preedit_verbatim() {
        let preedit: Vec<u16> = "shu".encode_utf16().collect();
        let view = literal_commit_view(preedit.clone(), 3);
        assert!(view.validate().is_ok());
        assert_eq!(view.commit_utf16, Some(preedit.clone()));
        assert_eq!(view.preedit_utf16, preedit);
        assert!(view.end_composition);
        assert!(!view.composing);
        assert_eq!(view.cursor_utf16, 3);
        // The document write is the same pre-edit, so ending a composition never
        // loses what the user typed, and the surface hides with it.
        let snapshot = candidate_snapshot(&view, "ctx-1", ScreenRect::default())
            .expect("a literal commit publishes");
        assert!(!snapshot.visible);

        // A cursor past the pre-edit cannot produce an invalid update.
        let clamped = literal_commit_view("shu".encode_utf16().collect(), 99);
        assert_eq!(clamped.cursor_utf16, 3);
        assert!(clamped.validate().is_ok());
    }

    #[test]
    fn caps_mode_never_pushes_a_live_composition_on_screen() {
        // A letter in caps mode keeps feeding the open code buffer instead of
        // ending the composition.
        for event in [caps_locked('A'), caps_locked('a')] {
            assert_eq!(
                route_for_key(event, composing(9)),
                KeyRoute::Action(TsfAction::Key(KeyStrokeView::text('a'))),
                "{event:?}"
            );
        }
        // CapsLock itself types no text, so the composition stays untouched.
        assert_eq!(
            route_for_key(key(0x14), composing(9)),
            KeyRoute::PassThrough
        );
    }

    #[test]
    fn letter_case_follows_the_uppercase_state() {
        assert_eq!(letter_from_virtual_key(0x41, false, false), Some('a'));
        assert_eq!(letter_from_virtual_key(0x41, true, false), Some('A'));
        assert_eq!(letter_from_virtual_key(0x41, false, true), Some('A'));
        assert_eq!(letter_from_virtual_key(0x41, true, true), Some('a'));
        assert_eq!(letter_from_virtual_key(b'1' as u16, true, true), None);
        assert_eq!(ascii_from_virtual_key(0x41), Some('a'));
        assert_eq!(ascii_from_virtual_key(b'7' as u16), Some('7'));
        assert_eq!(ascii_from_virtual_key(0xbb), None);
    }

    #[test]
    fn keys_that_type_no_text_stay_outside_the_composition() {
        // Tab, Home, End, Insert, and function keys keep their host meaning.
        for code in [0x09, 0x23, 0x24, 0x2d, 0x70] {
            assert_eq!(
                route_for_key(key(code), composing(9)),
                KeyRoute::PassThrough
            );
        }
    }

    #[test]
    fn an_ended_view_hides_the_candidate_surface() {
        let view = ended_view(4);
        assert!(view.validate().is_ok());
        let snapshot = candidate_snapshot(&view, "ctx-1", ScreenRect::default())
            .expect("an ended view publishes");
        assert!(!snapshot.visible);
        assert_eq!(snapshot.page_count, 0);
        assert!(snapshot.candidates.is_empty());
        assert_eq!(snapshot.revision, 4);
    }

    #[test]
    fn candidate_snapshot_preserves_revision_ids_anchor_and_visibility() {
        let snapshot = candidate_snapshot(
            &view(true, vec![candidate(4, 1, "书"), candidate(5, 2, "数")]),
            "ctx-1",
            ScreenRect {
                left: 10,
                top: 20,
                right: 30,
                bottom: 40,
            },
        )
        .expect("candidate snapshot should validate");
        assert_eq!(snapshot.revision, 7);
        assert!(snapshot.visible);
        assert_eq!(snapshot.candidates[0].id, 4);
        assert_eq!(snapshot.page_count, 1);
        assert_eq!(snapshot.anchor.bottom, 40);

        let empty_page =
            candidate_snapshot(&view(true, Vec::new()), "ctx-1", ScreenRect::default())
                .expect("empty page should validate");
        assert!(empty_page.visible, "an empty page still shows the surface");
        assert_eq!(empty_page.page_count, 0);

        let ended = candidate_snapshot(&view(false, Vec::new()), "ctx-1", ScreenRect::default())
            .expect("ended composition should validate");
        assert!(!ended.visible);
    }

    #[test]
    fn candidate_snapshot_rejects_an_invalid_context_id() {
        assert!(
            candidate_snapshot(&view(true, Vec::new()), "ctx 1", ScreenRect::default()).is_err()
        );
    }

    #[test]
    fn cached_state_is_only_valid_for_the_same_live_connection() {
        assert!(!connection_changed(3, 3, true));
        assert!(connection_changed(3, 3, false));
        assert!(connection_changed(3, 4, true));
        assert!(connection_changed(0, 1, true));
    }
}
