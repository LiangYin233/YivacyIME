//! Candidate channel: bridge -> window snapshots/state/intents, and window -> bridge
//! selection/viewport reports.
//!
//! The window owns pagination and the highlight. The bridge publishes the
//! ordered candidate list plus the live composition and anchor; the window
//! measures each row, decides the page breaks, and reports back the viewport it
//! shows (`page_index`, `page_starts`, `selected_index`).
//! Selection resolves that position inside the engine's own candidate table, so a
//! page never carries candidate identities that can go stale.
//! When the TSF host draws the list, the bridge supplies its viewport locally instead.
//! The host key path never blocks on the custom window.
//!
//! Transport: one long-lived loopback connection carrying length-prefixed binary
//! frames. The single-instance window listens; each bridge text service connects.

use crate::ProtocolErrorCode;
use serde::{Deserialize, Serialize};

/// Maximum number of candidate seats in one viewport.
pub const MAX_CANDIDATES: usize = 64;
/// Candidate rows carried by the initial preview batch.
pub const CANDIDATES_PER_TRANSFER_PAGE: usize = 64;
pub const UI_PIPE_NAME: &str = r"\\.\pipe\YivacyIme.Ui";

/// Screen-space anchor supplied by the bridge to the candidate window.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// One candidate row rendered by the candidate window.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateItem {
    pub id: u32,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotation: Option<String>,
}

/// Immutable candidate state for the current composition.
///
/// `candidates` starts the ordered result set. A following `Append` frame
/// supplies remaining rows; the window owns display pagination and the highlight.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateSnapshot {
    /// Candidate list revision within the bridge's transport.
    pub revision: u64,
    /// Candidate batch the rows belong to, as published by the engine.
    pub generation: u64,
    /// Initial highlight requested by the TSF UIElement host.
    pub selected_id: Option<u32>,
    /// Permits the window to show a nonempty, measured candidate page.
    ///
    /// Content updates set this from composition state, so a composing session
    /// with an empty `candidates` list remains active while the surface waits
    /// for content. TSF document
    /// focus loss ends the composition and publishes a hidden ended state;
    /// returning to that document does not restore the previous contents.
    pub visible: bool,
    /// False while the displayed candidates are retained from an older input.
    pub selectable: bool,
    pub anchor: ScreenRect,
    pub candidates: Vec<CandidateItem>,
}

/// Metadata update that retains the current candidate contents and layout.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateStateUpdate {
    pub visible: bool,
    pub selectable: bool,
    pub anchor: ScreenRect,
}

/// One navigation intent the bridge forwards to the window.
///
/// The window owns the page breaks, so it alone can tell whether a move falls
/// off the current page; the bridge only reports the raw key direction.
pub use yivacy_rules::CandidateNav;

/// One navigation intent for the current candidate viewport.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateIntent {
    /// Sequence within this snapshot; the viewport echoes the applied intent.
    pub navigation_id: u32,
    pub nav: CandidateNav,
}

/// The viewport the window currently shows, reported back for key resolution.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateViewport {
    /// Start index of each measured page (the final end index is omitted).
    pub page_starts: Vec<u32>,
    /// Last navigation applied to this candidate state, or zero for its initial page.
    pub navigation_id: u32,
    pub page_index: u16,
    /// Candidate batch the page was measured against.
    pub generation: u64,
    /// Highlighted candidate as a zero-based offset inside the shown page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_index: Option<u32>,
}

impl CandidateIntent {
    /// Builds one intent.
    pub fn new(navigation_id: u32, nav: CandidateNav) -> Self {
        Self { navigation_id, nav }
    }
}

/// Bridge/installer -> UI frames carried on [`UI_PIPE_NAME`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum UiClientMessage {
    Hello { client_id: String },
    Snapshot(CandidateSnapshot),
    Append { candidates: Vec<CandidateItem> },
    State(CandidateStateUpdate),
    Intent(CandidateIntent),
    SettingsOpen,
    Shutdown,
}

/// UI -> bridge frames carried on [`UI_PIPE_NAME`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum UiServerMessage {
    Select {
        candidate_id: u32,
        snapshot_revision: u64,
    },
    Viewport(CandidateViewport),
}

/// Borrowed snapshot projection used to serialize `UiClientMessage::Snapshot` without cloning.
pub struct CandidateSnapshotRef<'a> {
    pub revision: u64,
    pub generation: u64,
    pub selected_id: Option<u32>,
    pub visible: bool,
    pub selectable: bool,
    pub anchor: ScreenRect,
    pub base_candidates: &'a [CandidateItem],
    pub extra_chunks: &'a [&'a [CandidateItem]],
}

pub use crate::codec::{
    encode_framed_ui_append_into, encode_framed_ui_client_into, encode_framed_ui_intent_into,
    encode_framed_ui_server_into, encode_framed_ui_snapshot_into, encode_framed_ui_state_into,
};

pub fn decode_ui_client_message(bytes: &[u8]) -> Result<UiClientMessage, ProtocolErrorCode> {
    crate::codec::decode_ui_client_bytes(bytes)
}

pub fn decode_ui_server_message(bytes: &[u8]) -> Result<UiServerMessage, ProtocolErrorCode> {
    crate::codec::decode_ui_server_bytes(bytes)
}

#[cfg(test)]
pub(crate) fn encode_ui_client_message(
    message: &UiClientMessage,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    crate::codec::encode_payload_bytes(message)
}

#[cfg(test)]
pub(crate) fn encode_ui_server_message(
    message: &UiServerMessage,
) -> Result<Vec<u8>, ProtocolErrorCode> {
    crate::codec::encode_payload_bytes(message)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(candidate);
}
