//! Candidate channel: bridge -> window snapshots, intents, and viewport/action
//! reports.
//!
//! The window owns pagination and the highlight. The bridge publishes the full
//! ordered candidate list in batches plus the live composition and anchor; the window
//! measures each row, decides the page breaks, and reports back the viewport it
//! shows (`page_index`, `page_starts`, `visible_ids`, `selected_id`). When the
//! TSF host draws the list, the bridge supplies its viewport locally instead.
//! The host key path never blocks on the custom window.
//!
//! Transport: one long-lived loopback connection carrying length-prefixed JSON
//! frames. The single-instance window listens; each bridge text service connects.

use crate::ProtocolErrorCode;
use serde::{Deserialize, Serialize};

/// Maximum number of candidate ids in one viewport.
pub const MAX_CANDIDATES: usize = 64;
/// Candidate rows carried by one transfer page, independent of display pagination.
pub const CANDIDATES_PER_TRANSFER_PAGE: usize = 64;
pub const UI_PIPE_NAME: &str = r"\\.\pipe\YivacyIme.Ui";
/// Default candidate surface width for preview clients. Native windows use display work-area limits.
pub const CANDIDATE_SURFACE_MAX_WIDTH_PX: u16 = 1024;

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
    pub ordinal: u16,
    pub text: String,
    pub annotation: Option<String>,
}

/// Immutable candidate state for the current composition.
///
/// `candidates` starts the ordered result set. Following `CandidatePage` frames
/// append rows; the window owns display pagination and the highlight.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateSnapshot {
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
    pub fn into_messages(mut self) -> Result<Vec<CandidateMessage>, ProtocolErrorCode> {
        let mut candidates = std::mem::take(&mut self.candidates).into_iter();
        let empty_snapshot = CandidateMessage::Snapshot {
            snapshot: self.clone(),
        };
        self.candidates = take_candidate_batch(&mut candidates, &empty_snapshot)?;
        let mut messages = vec![CandidateMessage::Snapshot { snapshot: self }];
        messages.extend(Self::candidate_pages(candidates)?);
        Ok(messages)
    }

    /// Splits appended candidates into frames that fit the UI channel.
    pub fn candidate_pages(
        mut candidates: std::vec::IntoIter<CandidateItem>,
    ) -> Result<Vec<CandidateMessage>, ProtocolErrorCode> {
        let mut messages = Vec::new();
        while candidates.len() > 0 {
            let empty_page = CandidateMessage::CandidatePage {
                candidates: Vec::new(),
            };
            messages.push(CandidateMessage::CandidatePage {
                candidates: take_candidate_batch(&mut candidates, &empty_page)?,
            });
        }
        Ok(messages)
    }
}

fn take_candidate_batch(
    candidates: &mut std::vec::IntoIter<CandidateItem>,
    empty_message: &CandidateMessage,
) -> Result<Vec<CandidateItem>, ProtocolErrorCode> {
    let envelope = serde_json::to_vec(&crate::ui::UiMessage::Candidate(empty_message.clone()))
        .map_err(|_| ProtocolErrorCode::InvalidJson)?;
    if envelope.len() > crate::MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::CandidatePayloadTooLarge);
    }
    let allow_empty = matches!(empty_message, CandidateMessage::Snapshot { .. });
    let mut frame_bytes = envelope.len();
    let mut count = 0usize;
    for candidate in candidates
        .as_slice()
        .iter()
        .take(CANDIDATES_PER_TRANSFER_PAGE)
    {
        let item_bytes = serde_json::to_vec(candidate)
            .map_err(|_| ProtocolErrorCode::InvalidJson)?
            .len();
        let added_bytes = item_bytes + usize::from(count != 0);
        if frame_bytes.saturating_add(added_bytes) > crate::MAX_REQUEST_BYTES {
            break;
        }
        frame_bytes += added_bytes;
        count += 1;
    }
    if count == 0 && candidates.len() > 0 && !allow_empty {
        return Err(ProtocolErrorCode::CandidatePayloadTooLarge);
    }
    Ok(candidates.by_ref().take(count).collect())
}

/// One navigation intent the bridge forwards to the window.
///
/// The window owns the page breaks, so it alone can tell whether a move falls
/// off the current page; the bridge only reports the raw key direction.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateNav {
    /// Move the highlight one row (left/up = -1, right/down = +1).
    Move { delta: i8 },
    /// Move one page (PageUp = -1, PageDown = +1).
    Page { delta: i8 },
}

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
    pub page_count: u16,
    /// Candidate ids on the shown page, in display order.
    pub visible_ids: Vec<u32>,
    /// Highlighted candidate id, if the window highlights one.
    pub selected_id: Option<u32>,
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
    /// Bridge -> window: layout changed without changing candidate contents.
    Anchor { anchor: ScreenRect },
    /// Bridge -> window: one navigation key the window must apply.
    Intent { intent: CandidateIntent },
    /// Bridge -> window: the settings surface was asked for.
    SettingsOpen,
    /// Window -> bridge: a commit or cancel verdict.
    Action { action: CandidateAction },
    /// Window -> bridge: the page and highlight the window shows.
    Viewport { viewport: CandidateViewport },
}

impl CandidateIntent {
    /// Builds one intent.
    pub fn new(navigation_id: u32, nav: CandidateNav) -> Self {
        Self { navigation_id, nav }
    }
}

impl CandidateNav {
    /// Returns false when the intent would move nowhere.
    pub const fn is_valid(self) -> bool {
        let delta = match self {
            Self::Move { delta } | Self::Page { delta } => delta,
        };
        delta != 0
    }
}

impl CandidateViewport {
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        if self.visible_ids.len() > MAX_CANDIDATES
            || self.page_starts.len() != usize::from(self.page_count)
            || self.page_starts.first().is_some_and(|start| *start != 0)
            || self.page_starts.windows(2).any(|pair| pair[0] >= pair[1])
            || (self.page_count == 0) != self.visible_ids.is_empty()
            || (self.page_count != 0 && self.page_index >= self.page_count)
            || self
                .selected_id
                .is_some_and(|id| !self.visible_ids.contains(&id))
        {
            return Err(ProtocolErrorCode::InvalidCandidateViewport);
        }
        Ok(())
    }
}

impl CandidateMessage {
    pub fn validate(&self) -> Result<(), ProtocolErrorCode> {
        match self {
            // Snapshot candidate fields are carried as supplied; frame size and
            // JSON field types are still checked by the codec.
            Self::Snapshot { .. } | Self::Anchor { .. } => Ok(()),
            Self::CandidatePage { candidates } => {
                if candidates.is_empty() || candidates.len() > CANDIDATES_PER_TRANSFER_PAGE {
                    return Err(ProtocolErrorCode::InvalidCandidateMessage);
                }
                Ok(())
            }
            Self::Intent { intent } => {
                if intent.navigation_id == 0 || !intent.nav.is_valid() {
                    return Err(ProtocolErrorCode::InvalidCandidateMessage);
                }
                Ok(())
            }
            Self::SettingsOpen | Self::Action { .. } => Ok(()),
            Self::Viewport { viewport } => viewport.validate(),
        }
    }
}

/// Serializes and validates one frame payload.
pub fn encode_candidate_message(message: &CandidateMessage) -> Result<Vec<u8>, ProtocolErrorCode> {
    message.validate()?;
    let bytes = serde_json::to_vec(message).map_err(|_| ProtocolErrorCode::InvalidJson)?;
    if bytes.len() > crate::MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::CandidatePayloadTooLarge);
    }
    Ok(bytes)
}

/// Parses and validates one frame payload.
pub fn decode_candidate_message(bytes: &[u8]) -> Result<CandidateMessage, ProtocolErrorCode> {
    if bytes.len() > crate::MAX_REQUEST_BYTES {
        return Err(ProtocolErrorCode::CandidatePayloadTooLarge);
    }
    let message: CandidateMessage =
        serde_json::from_slice(bytes).map_err(|_| ProtocolErrorCode::InvalidJson)?;
    message.validate()?;
    Ok(message)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(candidate);
}
