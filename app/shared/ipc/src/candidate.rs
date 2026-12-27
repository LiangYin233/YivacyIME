//! Candidate presentation types shared between engine server, UI, and TSF UIless hosts.

use serde::{Deserialize, Serialize};
use yivacy_rules::KeyCandidateViewport;

/// Maximum number of candidate seats in one viewport.
pub const MAX_CANDIDATES: usize = 64;
/// Candidate rows carried by the initial preview batch.
pub const CANDIDATES_PER_TRANSFER_PAGE: usize = 64;
/// Candidates shown on one page of the candidate window.
pub const CANDIDATE_PAGE_SIZE: usize = 7;

/// Page starts for `candidate_count` rows paginated in [`CANDIDATE_PAGE_SIZE`] steps.
pub fn page_starts(candidate_count: usize) -> Vec<u32> {
    (0..candidate_count as u32)
        .step_by(CANDIDATE_PAGE_SIZE)
        .collect()
}

/// Index of the page containing `index`, assuming `pages` is ascending and starts at zero.
pub fn page_for(pages: &[u32], index: usize) -> usize {
    pages
        .partition_point(|start| *start as usize <= index)
        .saturating_sub(1)
}

/// Checks that page starts partition a nonempty list into supported page sizes.
pub fn valid_page_starts(pages: &[u32], candidate_count: usize) -> bool {
    pages.first() == Some(&0)
        && pages
            .array_windows::<2>()
            .all(|&[start, end]| start < end && (end - start) as usize <= MAX_CANDIDATES)
        && pages.last().is_some_and(|&last| {
            let last = last as usize;
            last < candidate_count && candidate_count - last <= MAX_CANDIDATES
        })
}

/// Projects a page and absolute selection into the viewport for key routing.
pub fn key_candidate_viewport(
    pages: &[u32],
    candidate_count: usize,
    generation: u64,
    page: usize,
    selection: Option<usize>,
) -> Option<KeyCandidateViewport> {
    let &page_start = pages.get(page)?;
    let count = u32::try_from(candidate_count).ok()?;
    let end = pages.get(page + 1).copied().unwrap_or(count);
    let page_len = u16::try_from(end.checked_sub(page_start)?).ok()?;
    let selected_index = selection
        .filter(|&index| (page_start as usize..end as usize).contains(&index))
        .map(|index| index as u32 - page_start);
    Some(KeyCandidateViewport {
        generation,
        page_start,
        page_len,
        selected_index,
    })
}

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
    /// False when the engine cannot apply user actions to this row, because an
    /// extension or presentation candidate carries no decoded reading.
    pub actionable: bool,
    /// True while the engine keeps this row pinned to the front of every list.
    #[serde(default)]
    pub pinned: bool,
}

/// Compact candidate entry pushed to TSF for host rendering.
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

/// Win32 user handles are interoperable across x86 and x64 via their low 32 bits.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateTarget {
    pub owner: u32,
    /// TSF apartment's message-only HWND. Its property authorizes the current grant.
    pub source: u32,
    /// Identifies one successful BeginUIElement registration within the source.
    pub element: u32,
}

/// Only a successful UIElement negotiation can select a renderer.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidatePresentation {
    Hidden,
    Host,
    Custom(CandidateTarget),
}

/// Immutable candidate state for the current composition.
///
/// `candidates` starts the ordered result set. A following `UiPush::Append`
/// frame supplies remaining rows; the window owns display pagination and the highlight.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateSnapshot<C = Vec<CandidateItem>> {
    /// Local previews have no TSF owner.
    pub target: Option<CandidateTarget>,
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
    pub candidates: C,
}

impl<C> CandidateSnapshot<C> {
    pub(crate) fn with_candidates<T>(&self, candidates: T) -> CandidateSnapshot<T> {
        CandidateSnapshot {
            target: self.target,
            revision: self.revision,
            generation: self.generation,
            selected_id: self.selected_id,
            visible: self.visible,
            selectable: self.selectable,
            anchor: self.anchor,
            candidates,
        }
    }
}

/// Metadata update that retains the current candidate contents and layout.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CandidateStateUpdate {
    /// Host takeover or session teardown must bypass the exit animation.
    pub immediate: bool,
    pub visible: bool,
    pub selectable: bool,
    pub anchor: ScreenRect,
}

pub use yivacy_rules::CandidateNav;

/// Resolves navigation for a nonempty list. Page changes leave selection policy
/// to the caller. Moves return the absolute candidate index.
pub fn resolve_candidate_nav(
    pages: &[u32],
    candidate_count: usize,
    page: usize,
    selection: Option<usize>,
    nav: CandidateNav,
) -> (usize, Option<usize>) {
    match nav {
        CandidateNav::Page { delta } => {
            let target = page
                .saturating_add_signed(isize::from(delta))
                .min(pages.len().saturating_sub(1));
            (target, None)
        }
        CandidateNav::Move { delta } => {
            let start = pages.get(page).copied().unwrap_or(0) as usize;
            let index = selection
                .unwrap_or(start)
                .saturating_add_signed(isize::from(delta))
                .min(candidate_count - 1);
            (page_for(pages, index), Some(index))
        }
    }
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
    /// Candidate batch the page was measured against.
    pub generation: u64,
    /// Highlighted candidate as a zero-based offset inside the shown page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selected_index: Option<u32>,
}

impl CandidateViewport {
    /// Validates the reported pages and returns the displayed page and absolute selection.
    pub fn resolve(&self, candidate_count: usize) -> Option<(usize, Option<usize>)> {
        if !valid_page_starts(&self.page_starts, candidate_count) {
            return None;
        }
        let page = usize::from(self.page_index);
        let start = *self.page_starts.get(page)? as usize;
        let end = self
            .page_starts
            .get(page + 1)
            .map_or(candidate_count, |&next| next as usize);
        let selection = match self.selected_index {
            Some(index) if (index as usize) < end - start => Some(start + index as usize),
            Some(_) => return None,
            None => None,
        };
        Some((page, selection))
    }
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
pub enum UiPush<C = Vec<CandidateItem>> {
    Snapshot(CandidateSnapshot<C>),
    Append { candidates: C },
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
