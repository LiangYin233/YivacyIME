//! Platform-neutral TSF event bridge.
//!
//! The Windows COM adapter owns `ITfContext` and edit-session lifetimes. This
//! module owns only the deterministic key policy and session transition so the
//! same TestKey/KeyDown contract can be exercised without a host application.

use serde::{Deserialize, Serialize};
use yivacy_runtime::{Engine, Session};
use yivacy_settings::{
    CandidateItem, CandidateSnapshot, ProtocolErrorCode, ScreenRect, PROTOCOL_VERSION,
};
use yivacy_types::{
    Action, HandleResult, KeyStroke, Modifiers, Snapshot, SnapshotStatus, YivacyError,
};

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
    pub modifiers: Modifiers,
    pub timestamp_ms: u64,
}

/// Immutable edit-session payload consumed by the platform-specific TSF adapter.
/// All lengths are UTF-16 code units; no host API needs to inspect Rust strings.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct CompositionUpdate {
    pub revision: u64,
    pub preedit_utf16: Vec<u16>,
    pub cursor_utf16: u32,
    pub commit_utf16: Option<Vec<u16>>,
    pub end_composition: bool,
}

/// Converts one immutable core snapshot into a TSF edit-session update.
pub fn composition_update(snapshot: &Snapshot) -> CompositionUpdate {
    let preedit_utf16: Vec<u16> = snapshot.preedit.encode_utf16().collect();
    let commit_utf16 = snapshot
        .committed
        .as_ref()
        .map(|commit| commit.text.encode_utf16().collect());
    CompositionUpdate {
        revision: snapshot.revision,
        preedit_utf16,
        cursor_utf16: snapshot.cursor_utf16,
        commit_utf16,
        end_composition: matches!(snapshot.status, SnapshotStatus::Idle),
    }
}

/// Adapts one immutable runtime snapshot to the Tauri candidate-window wire value.
/// The UI receives only the visible page and the revision needed for stale-action checks.
pub fn candidate_snapshot(
    snapshot: &Snapshot,
    context_id: &str,
    anchor: ScreenRect,
) -> Result<CandidateSnapshot, ProtocolErrorCode> {
    let candidate_snapshot = CandidateSnapshot {
        protocol_version: PROTOCOL_VERSION,
        context_id: context_id.to_owned(),
        revision: snapshot.revision,
        visible: !snapshot.preedit.is_empty() && !snapshot.candidates.is_empty(),
        page_index: snapshot.page_index,
        page_count: snapshot.page_count,
        selected_candidate_id: snapshot.selected_candidate_id,
        anchor,
        candidates: snapshot
            .candidates
            .iter()
            .enumerate()
            .map(|(index, candidate)| CandidateItem {
                id: candidate.id,
                ordinal: u16::try_from(index + 1).unwrap_or(u16::MAX),
                text: candidate.text.clone(),
                annotation: candidate.annotation.clone(),
            })
            .collect(),
    };
    candidate_snapshot.validate()?;
    Ok(candidate_snapshot)
}

impl TsfKeyEvent {
    pub const fn text(unicode: char) -> Self {
        Self {
            virtual_key: 0,
            unicode: Some(unicode),
            modifiers: Modifiers(0),
            timestamp_ms: 0,
        }
    }
}

/// Actions which the TSF adapter can route into one session.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TsfAction {
    Key(KeyStroke),
    Backspace,
    Delete,
    Commit,
    Cancel,
    Page { delta: i8 },
    SelectCandidate { ordinal: u16 },
}

impl TsfAction {
    fn into_action(self) -> Action {
        match self {
            Self::Key(key) => Action::Key(key),
            Self::Backspace => Action::Backspace,
            Self::Delete => Action::Delete,
            Self::Commit => Action::Commit,
            Self::Cancel => Action::Cancel,
            Self::Page { delta } => Action::Page { delta },
            Self::SelectCandidate { ordinal } => Action::SelectCandidate { ordinal },
        }
    }
}

/// Session-owned bridge used by the Windows key sink and portable harnesses.
#[derive(Clone)]
pub struct TsfSessionBridge {
    session: Session,
}

impl TsfSessionBridge {
    pub fn new(engine: &Engine, profile_id: &str) -> Result<Self, YivacyError> {
        Ok(Self {
            session: engine.new_session(profile_id)?,
        })
    }

    pub fn snapshot(&self) -> &Snapshot {
        self.session.snapshot()
    }

    /// Returns the current edit-session payload for the host's next TSF edit session.
    pub fn composition_update(&self) -> CompositionUpdate {
        composition_update(self.snapshot())
    }

    /// TestKey policy has no side effects and can be called before an edit session.
    pub fn test_key(&self, event: TsfKeyEvent) -> bool {
        action_for_key(event).is_some_and(|action| self.can_consume(action))
    }

    /// Applies one key using the revision observed by the host.
    pub fn handle_key(
        &mut self,
        expected_revision: u64,
        event: TsfKeyEvent,
    ) -> Result<Option<HandleResult>, YivacyError> {
        let Some(action) = action_for_key(event) else {
            return Ok(None);
        };
        if !self.can_consume(action) {
            return Ok(None);
        }
        self.session
            .handle(expected_revision, action.into_action())
            .map(Some)
    }

    fn can_consume(&self, action: TsfAction) -> bool {
        matches!(action, TsfAction::Key(_)) || !self.snapshot().preedit.is_empty()
    }

    pub fn handle_action(
        &mut self,
        expected_revision: u64,
        action: TsfAction,
    ) -> Result<HandleResult, YivacyError> {
        self.session.handle(expected_revision, action.into_action())
    }

    pub fn commit_candidate(
        &mut self,
        expected_revision: u64,
        candidate_id: u32,
    ) -> Result<HandleResult, YivacyError> {
        self.session
            .commit_candidate(expected_revision, candidate_id)
    }
}

fn action_for_key(event: TsfKeyEvent) -> Option<TsfAction> {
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
            TsfAction::Key(KeyStroke {
                virtual_key: event.virtual_key,
                unicode: Some(unicode),
                modifiers: event.modifiers,
                timestamp_ms: event.timestamp_ms,
            })
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::{candidate_snapshot, virtual_key, TsfKeyEvent, TsfSessionBridge};
    use yivacy_runtime::Engine;
    use yivacy_settings::ScreenRect;
    use yivacy_types::{ErrorCode, Modifiers};

    #[test]
    fn test_key_is_pure_and_host_shortcuts_are_not_consumed() {
        let engine = Engine::new();
        let bridge = TsfSessionBridge::new(&engine, "pinyin").expect("profile should exist");
        assert_eq!(bridge.snapshot().revision, 0);
        assert!(bridge.test_key(TsfKeyEvent::text('s')));
        assert!(!bridge.test_key(TsfKeyEvent {
            unicode: Some('a'),
            modifiers: Modifiers(Modifiers::CONTROL),
            ..TsfKeyEvent::default()
        }));
        assert!(!bridge.test_key(TsfKeyEvent {
            virtual_key: virtual_key::BACKSPACE,
            ..TsfKeyEvent::default()
        }));
        assert!(!bridge.test_key(TsfKeyEvent {
            virtual_key: virtual_key::ENTER,
            ..TsfKeyEvent::default()
        }));
        assert_eq!(bridge.snapshot().revision, 0);
    }

    #[test]
    fn keydown_maps_edit_commit_and_selection_actions_with_revision_checks() {
        let engine = Engine::new();
        let mut bridge = TsfSessionBridge::new(&engine, "pinyin").expect("profile should exist");
        for ch in ['s', 'h', 'u'] {
            let revision = bridge.snapshot().revision;
            bridge
                .handle_key(revision, TsfKeyEvent::text(ch))
                .expect("key should be accepted")
                .expect("text key should be consumed");
        }
        let revision = bridge.snapshot().revision;
        bridge
            .handle_key(
                revision,
                TsfKeyEvent {
                    virtual_key: b'2' as u16,
                    ..TsfKeyEvent::default()
                },
            )
            .expect("selection should be accepted");
        assert_eq!(bridge.snapshot().selected_candidate_id, Some(4));
        let stale = bridge.handle_key(
            revision,
            TsfKeyEvent {
                virtual_key: virtual_key::BACKSPACE,
                ..TsfKeyEvent::default()
            },
        );
        assert_eq!(
            stale.err().map(|error| error.code()),
            Some(ErrorCode::StaleSnapshot)
        );
        let revision = bridge.snapshot().revision;
        let committed = bridge
            .handle_key(
                revision,
                TsfKeyEvent {
                    virtual_key: virtual_key::ENTER,
                    ..TsfKeyEvent::default()
                },
            )
            .expect("commit should be accepted")
            .expect("enter should be consumed");
        assert_eq!(committed.committed.expect("commit event").text, "数");
    }

    #[test]
    fn composition_update_uses_utf16_and_closes_after_commit() {
        let engine = Engine::new();
        let mut bridge = TsfSessionBridge::new(&engine, "pinyin").expect("profile should exist");
        bridge
            .handle_key(0, TsfKeyEvent::text('😀'))
            .expect("emoji key should be handled")
            .expect("emoji key should be consumed");
        let update = bridge.composition_update();
        assert_eq!(update.preedit_utf16, vec![0xd83d, 0xde00]);
        assert_eq!(update.cursor_utf16, 2);
        assert!(!update.end_composition);
        let revision = bridge.snapshot().revision;
        bridge
            .handle_action(revision, super::TsfAction::Commit)
            .expect("raw candidate should commit");
        let update = bridge.composition_update();
        assert_eq!(update.preedit_utf16, Vec::<u16>::new());
        assert_eq!(update.commit_utf16, Some(vec![0xd83d, 0xde00]));
        assert!(update.end_composition);
    }

    #[test]
    fn candidate_snapshot_adapter_preserves_revision_ids_and_anchor() {
        let engine = Engine::new();
        let mut bridge = TsfSessionBridge::new(&engine, "pinyin").expect("profile should exist");
        for ch in ['s', 'h', 'u'] {
            let revision = bridge.snapshot().revision;
            bridge
                .handle_key(revision, TsfKeyEvent::text(ch))
                .expect("key should be accepted");
        }
        let candidate = candidate_snapshot(
            bridge.snapshot(),
            "ctx-1",
            ScreenRect {
                left: 10,
                top: 20,
                right: 30,
                bottom: 40,
            },
        )
        .expect("candidate snapshot should validate");
        assert_eq!(candidate.revision, bridge.snapshot().revision);
        assert_eq!(
            candidate.candidates[0].id,
            bridge.snapshot().candidates[0].id
        );
        assert_eq!(candidate.anchor.bottom, 40);
    }
}
