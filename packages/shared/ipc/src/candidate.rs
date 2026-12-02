//! Candidate presentation types shared between engine server, UI, and TSF UIless hosts.

use serde::{Deserialize, Serialize};

/// Maximum number of candidate seats in one viewport.
pub const MAX_CANDIDATES: usize = 64;
/// Candidate rows carried by the initial preview batch.
pub const CANDIDATES_PER_TRANSFER_PAGE: usize = 64;

/// Screen-space anchor supplied by the TSF bridge to the engine server / UI.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct ScreenRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

/// Engine-emitted candidate provenance/model badge carried to the UI for display filtering.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateTag {
    Correction,
    Gram,
    Onnx,
    User,
}

/// One candidate row rendered by the candidate window.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateItem {
    pub id: u32,
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<CandidateTag>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub annotation: Option<String>,
}

/// Compact candidate entry pushed to TSF only when `custom_ui == false` (UIless host).
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostCandidateItem {
    pub id: u32,
    pub text: String,
}

/// Candidate batch pushed to TSF for UIless native `ITfCandidateListUIElement` rendering.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct HostCandidateBatch {
    pub generation: u64,
    pub selectable: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<HostCandidateItem>,
}

/// Immutable candidate state for the current composition.
///
/// `candidates` starts the ordered result set. A following `UiPush::Append`
/// frame supplies remaining rows; the window owns display pagination and the highlight.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateSnapshot {
    /// Candidate list revision assigned by the engine server.
    pub revision: u64,
    /// Candidate batch the rows belong to, as published by the engine.
    pub generation: u64,
    /// Initial highlight requested by the engine.
    pub selected_id: Option<u32>,
    /// Permits the window to show a nonempty, measured candidate page.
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

/// Server -> UI async push messages (`request_id == 0`) carried on the engine pipe.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "payload", rename_all = "snake_case")]
pub enum UiPush {
    Snapshot(CandidateSnapshot),
    Append { candidates: Vec<CandidateItem> },
    State(CandidateStateUpdate),
    Intent(CandidateIntent),
    OpenSettings,
    OpenGuide,
    Shutdown,
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(candidate);
}
