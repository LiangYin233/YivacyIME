//! Platform-neutral TSF key policy and engine-view adaptation.
//!
//! The Windows COM adapter owns `ITfContext` and edit-session lifetimes. This
//! module owns only the deterministic key policy and the projection of one
//! immutable backend view onto the candidate-window wire value, so the same
//! `TsfKeyEvent` contract can be exercised without a host application.
//!
//! This module compiles against `yivacy-ipc` only: the TSF bridge must not link
//! algorithm crates, otherwise an algorithm change would force a bridge rebuild
//! and a TSF host restart.

use serde::{Deserialize, Serialize};
use yivacy_ipc::engine::{EngineAction, KeyModifiers, KeyStrokeView, SessionView};
use yivacy_ipc::{CandidateSnapshot, ProtocolErrorCode, ScreenRect, CANDIDATE_PROTOCOL_VERSION};

/// Virtual-key values used by the bridge. They intentionally match Win32 VK_* values.
pub mod virtual_key {
    pub const BACKSPACE: u16 = 0x08;
    pub const ENTER: u16 = 0x0d;
    pub const ESCAPE: u16 = 0x1b;
    pub const PAGE_UP: u16 = 0x21;
    pub const PAGE_DOWN: u16 = 0x22;
    pub const DELETE: u16 = 0x2e;
}

/// One key event normalized by the TSF adapter before policy evaluation.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct TsfKeyEvent {
    pub virtual_key: u16,
    pub unicode: Option<char>,
    pub modifiers: KeyModifiers,
    pub timestamp_ms: u64,
}

impl TsfKeyEvent {
    pub const fn text(unicode: char) -> Self {
        Self {
            virtual_key: 0,
            unicode: Some(unicode),
            modifiers: KeyModifiers(0),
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
    Page { delta: i8 },
    SelectCandidate { ordinal: u16 },
}

impl TsfAction {
    /// Maps this action onto the engine-channel action.
    pub const fn into_action(self) -> EngineAction {
        match self {
            Self::Key(stroke) => EngineAction::Key(stroke),
            Self::Backspace => EngineAction::Backspace,
            Self::Delete => EngineAction::Delete,
            Self::Commit => EngineAction::Commit,
            Self::Cancel => EngineAction::Cancel,
            Self::Page { delta } => EngineAction::Page { delta },
            Self::SelectCandidate { ordinal } => EngineAction::SelectCandidate { ordinal },
        }
    }
}

/// Maps one host key event onto a bridge action, or `None` when the key belongs
/// to the host application.
///
/// This is a pure function: it never touches backend state, which is what lets
/// `OnTestKeyDown` answer without an inter-process round trip.
pub fn action_for_key(event: TsfKeyEvent) -> Option<TsfAction> {
    if event.modifiers.has_host_shortcut() {
        return None;
    }
    match event.virtual_key {
        virtual_key::BACKSPACE => Some(TsfAction::Backspace),
        virtual_key::DELETE => Some(TsfAction::Delete),
        virtual_key::ESCAPE => Some(TsfAction::Cancel),
        virtual_key::ENTER => Some(TsfAction::Commit),
        virtual_key::PAGE_UP => Some(TsfAction::Page { delta: -1 }),
        virtual_key::PAGE_DOWN => Some(TsfAction::Page { delta: 1 }),
        key if (b'1' as u16..=b'9' as u16).contains(&key) => Some(TsfAction::SelectCandidate {
            ordinal: key - b'0' as u16,
        }),
        _ => event.unicode.map(|unicode| {
            TsfAction::Key(KeyStrokeView {
                virtual_key: event.virtual_key,
                unicode: Some(unicode),
                modifiers: event.modifiers,
                timestamp_ms: event.timestamp_ms,
            })
        }),
    }
}

/// Returns true when the bridge may claim the key for the given action.
///
/// Text keys are always claimed; editing and selection keys are claimed only
/// while the session holds an uncommitted composition.
pub const fn consumes(action: TsfAction, composing: bool) -> bool {
    matches!(action, TsfAction::Key(_)) || composing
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
        action_for_key, candidate_snapshot, connection_changed, consumes, virtual_key, TsfAction,
        TsfKeyEvent,
    };
    use yivacy_ipc::engine::{KeyModifiers, KeyStrokeView, SessionView};
    use yivacy_ipc::{CandidateItem, ScreenRect};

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
    fn host_shortcuts_are_never_claimed() {
        assert!(action_for_key(TsfKeyEvent::text('s')).is_some());
        assert!(action_for_key(TsfKeyEvent {
            unicode: Some('a'),
            modifiers: KeyModifiers(KeyModifiers::CONTROL),
            ..TsfKeyEvent::default()
        })
        .is_none());
        assert!(action_for_key(TsfKeyEvent {
            unicode: Some('a'),
            modifiers: KeyModifiers(KeyModifiers::ALT),
            ..TsfKeyEvent::default()
        })
        .is_none());
        assert!(action_for_key(TsfKeyEvent {
            unicode: Some('a'),
            modifiers: KeyModifiers(KeyModifiers::SUPER),
            ..TsfKeyEvent::default()
        })
        .is_none());
        assert!(action_for_key(TsfKeyEvent {
            virtual_key: 0x70,
            ..TsfKeyEvent::default()
        })
        .is_none());
    }

    #[test]
    fn editing_and_selection_keys_are_claimed_only_while_composing() {
        for key in [
            virtual_key::BACKSPACE,
            virtual_key::DELETE,
            virtual_key::ESCAPE,
            virtual_key::ENTER,
            virtual_key::PAGE_UP,
            virtual_key::PAGE_DOWN,
            b'2' as u16,
        ] {
            let event = TsfKeyEvent {
                virtual_key: key,
                ..TsfKeyEvent::default()
            };
            let action = action_for_key(event).expect("host key maps to a bridge action");
            assert!(
                !consumes(action, false),
                "idle host key {key:#x} must pass through"
            );
            assert!(
                consumes(action, true),
                "composing host key {key:#x} is claimed"
            );
        }
    }

    #[test]
    fn navigation_and_selection_keys_map_to_their_actions() {
        assert_eq!(
            action_for_key(TsfKeyEvent {
                virtual_key: virtual_key::PAGE_UP,
                ..TsfKeyEvent::default()
            }),
            Some(TsfAction::Page { delta: -1 })
        );
        assert_eq!(
            action_for_key(TsfKeyEvent {
                virtual_key: b'3' as u16,
                ..TsfKeyEvent::default()
            }),
            Some(TsfAction::SelectCandidate { ordinal: 3 })
        );
        match action_for_key(TsfKeyEvent::text('😀')).expect("emoji maps") {
            TsfAction::Key(KeyStrokeView { unicode, .. }) => assert_eq!(unicode, Some('😀')),
            other => panic!("unexpected action {other:?}"),
        }
        assert_eq!(
            TsfAction::Commit.into_action(),
            yivacy_ipc::engine::EngineAction::Commit
        );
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
