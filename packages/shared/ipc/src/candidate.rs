//! Candidate channel: bridge -> window snapshots, intents, and viewport/action
//! reports.
//!
//! The window owns pagination and the highlight. The bridge publishes the full
//! ordered candidate list in batches plus the live composition and anchor; the window
//! measures each row, decides the page breaks, and reports back the viewport it
//! shows (`page_index`, `page_starts`, `seats`, `selected_index`).
//! Selection resolves that position inside the engine's own candidate table, so a
//! page never carries candidate identities that can go stale.
//! When the TSF host draws the list, the bridge supplies its viewport locally instead.
//! The host key path never blocks on the custom window.
//!
//! Transport: one long-lived loopback connection carrying length-prefixed JSON
//! frames. The single-instance window listens; each bridge text service connects.

use crate::ProtocolErrorCode;
use serde::{Deserialize, Serialize};

/// Maximum number of candidate seats in one viewport.
pub const MAX_CANDIDATES: usize = 64;
/// Candidate rows carried by one transfer page, independent of display pagination.
pub const CANDIDATES_PER_TRANSFER_PAGE: usize = 64;
pub const UI_PIPE_NAME: &str = r"\\.\pipe\YivacyIme.Ui";
/// Default candidate surface width for preview clients. Native windows use display work-area limits.
pub const CANDIDATE_SURFACE_MAX_WIDTH_PX: u16 = 1024;
/// Horizontal transparent frame shadow padding on each side of `.candidate-frame`, in CSS px.
pub const CANDIDATE_SHADOW_PADDING_X_PX: u32 = 20;
/// Top transparent frame shadow padding of `.candidate-frame`, in CSS px.
pub const CANDIDATE_SHADOW_PADDING_TOP_PX: u32 = 18;
/// Bottom transparent frame shadow padding of `.candidate-frame`, in CSS px.
pub const CANDIDATE_SHADOW_PADDING_BOTTOM_PX: u32 = 28;
/// Narrowest candidate surface width, in CSS px.
pub const CANDIDATE_SURFACE_MIN_WIDTH_PX: u32 = 280;
/// Minimum candidate surface height, in CSS px.
pub const CANDIDATE_SURFACE_MIN_HEIGHT_PX: u32 = 45;
/// Top padding inside `.candidate-surface`, in CSS px.
pub const CANDIDATE_SURFACE_PADDING_TOP_PX: u32 = 5;
/// Horizontal padding on each side inside `.candidate-surface`, in CSS px.
pub const CANDIDATE_SURFACE_PADDING_X_PX: u32 = 8;
/// Bottom padding inside `.candidate-surface`, in CSS px.
pub const CANDIDATE_SURFACE_PADDING_BOTTOM_PX: u32 = 6;
/// Border thickness on each side of `.candidate-surface`, in CSS px.
pub const CANDIDATE_SURFACE_BORDER_PX: u32 = 1;
/// Gap between the candidate list and the page controls in `.candidate-toolbar`, in CSS px.
pub const CANDIDATE_TOOLBAR_GAP_PX: u32 = 7;
/// Reserved width of `.candidate-page-controls` (two 20px buttons + 32px indicator), in CSS px.
pub const CANDIDATE_PAGE_CONTROLS_RESERVE_PX: u32 = 72;
/// Horizontal margin between adjacent `.candidate-row` items, in CSS px.
pub const CANDIDATE_ROW_GAP_PX: u32 = 2;
/// Maximum candidate window height in CSS px.
pub const CANDIDATE_WINDOW_MAX_HEIGHT_PX: u32 = 360;
pub const MIN_CANDIDATES_PER_PAGE: u8 = 1;
pub const MAX_CANDIDATES_PER_PAGE: u8 = 9;
pub const DEFAULT_CANDIDATES_PER_PAGE: u8 = 7;
pub const MAX_CANDIDATE_ANIMATION_MS: u16 = 2000;
pub const MAX_CANDIDATE_HIGHLIGHT_MS: u16 = 1000;
pub const DEFAULT_CANDIDATE_ENTER_MS: u16 = 100;
pub const DEFAULT_CANDIDATE_EXIT_MS: u16 = 100;
pub const DEFAULT_CANDIDATE_HIGHLIGHT_MS: u16 = 140;
pub const MAX_DICTIONARY_SOURCE_MIB: u64 = 64;
pub const MAX_DICTIONARY_SOURCE_BYTES: u64 = MAX_DICTIONARY_SOURCE_MIB * 1024 * 1024;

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
    pub annotation: Option<String>,
}

/// Immutable candidate state for the current composition.
///
/// `candidates` starts the ordered result set. Following `CandidatePage` frames
/// append rows; the window owns display pagination and the highlight.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateSnapshot {
    /// Candidate list revision within the bridge's transport.
    pub revision: u64,
    /// Candidate batch the rows belong to, as published by the engine.
    pub generation: u64,
    /// Initial highlight requested by the TSF UIElement host.
    #[serde(deserialize_with = "Option::<u32>::deserialize")]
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

impl CandidateSnapshot {
    /// Publishes the first batch immediately, then appends the remaining rows.
    pub fn into_messages(mut self) -> Vec<CandidateMessage> {
        let mut candidates = std::mem::take(&mut self.candidates).into_iter();
        self.candidates = candidates
            .by_ref()
            .take(CANDIDATES_PER_TRANSFER_PAGE)
            .collect();
        let mut messages = vec![CandidateMessage::Snapshot { snapshot: self }];
        messages.extend(Self::candidate_pages(candidates));
        messages
    }

    /// Splits appended candidates into fixed-size transfer batches.
    pub fn candidate_pages(
        mut candidates: std::vec::IntoIter<CandidateItem>,
    ) -> Vec<CandidateMessage> {
        let mut messages = Vec::new();
        while candidates.len() > 0 {
            messages.push(CandidateMessage::CandidatePage {
                candidates: candidates
                    .by_ref()
                    .take(CANDIDATES_PER_TRANSFER_PAGE)
                    .collect(),
            });
        }
        messages
    }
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
    /// Candidate-table indices shown on the page, in display order.
    pub seats: Vec<u32>,
    /// Highlighted candidate as a zero-based offset inside `seats`.
    pub selected_index: Option<u32>,
}

/// One verdict the window sends that ends or commits a candidate.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CandidateAction {
    Select { candidate_id: u32 },
    Cancel,
}

/// One frame on the candidate channel.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CandidateMessage {
    /// Bridge -> window: append one batch to the current snapshot.
    CandidatePage { candidates: Vec<CandidateItem> },
    /// Bridge -> window: the current composition and full candidate list.
    Snapshot { snapshot: CandidateSnapshot },
    /// Bridge -> window: update presentation state without replacing candidates.
    State { state: CandidateStateUpdate },
    /// Bridge -> window: layout changed without changing candidate contents.
    Anchor { anchor: ScreenRect },
    /// Bridge -> window: one navigation key the window must apply.
    Intent { intent: CandidateIntent },
    /// Bridge -> window: the settings surface was asked for.
    SettingsOpen,
    /// Bridge -> window: request the UI host process to exit gracefully.
    Shutdown,
    /// Window -> bridge: a commit or cancel verdict.
    Action {
        action: CandidateAction,
        snapshot_revision: u64,
    },
    /// Window -> bridge: the page and highlight the window shows.
    Viewport { viewport: CandidateViewport },
}

impl CandidateIntent {
    /// Builds one intent.
    pub fn new(navigation_id: u32, nav: CandidateNav) -> Self {
        Self { navigation_id, nav }
    }
}

/// Top-level frame carried on [`UI_PIPE_NAME`].
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "channel", content = "payload", rename_all = "snake_case")]
pub enum UiMessage {
    Hello { client_id: String },
    Candidate(CandidateMessage),
}

pub fn encode_ui_message(message: &UiMessage) -> Result<Vec<u8>, ProtocolErrorCode> {
    crate::encode_message(message)
}

pub fn decode_ui_message(bytes: &[u8]) -> Result<UiMessage, ProtocolErrorCode> {
    crate::decode_message(bytes)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(candidate);
}
