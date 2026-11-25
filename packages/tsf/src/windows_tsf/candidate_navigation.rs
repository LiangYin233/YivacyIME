//! Candidate paging, selection, and viewport projection for the TSF surfaces.

use super::SessionMeta;
use std::sync::Arc;
use windows::Win32::Foundation::E_INVALIDARG;
use yivacy_ipc::engine::KeyCandidateViewport;
use yivacy_ipc::{
    CandidateItem, CandidateNav, CandidateSnapshot, CandidateStateUpdate, CandidateViewport,
    ScreenRect, MAX_CANDIDATES,
};

pub(super) struct CustomSnapshot {
    pub(super) base: Arc<CandidateSnapshot>,
    pub(super) extra_candidates: Vec<Arc<[CandidateItem]>>,
    pub(super) visible: bool,
    pub(super) selectable: bool,
    pub(super) anchor: ScreenRect,
    pub(super) selected_id: Option<u32>,
}

#[derive(Default)]
pub(super) struct CandidateNavigationState {
    base: Arc<CandidateSnapshot>,
    extra_candidates: Vec<Arc<[CandidateItem]>>,
    total_candidates: usize,
    visible: bool,
    selectable: bool,
    anchor: ScreenRect,
    pages: Vec<u32>,
    page: usize,
    selection: Option<usize>,
    navigation_id: u32,
    viewport: Option<CandidateViewport>,
}

impl CandidateNavigationState {
    pub(super) fn update(&mut self, snapshot: Arc<CandidateSnapshot>) {
        self.reset_view();
        self.extra_candidates.clear();
        self.total_candidates = snapshot.candidates.len();
        self.visible = snapshot.visible;
        self.selectable = snapshot.selectable;
        self.anchor = snapshot.anchor;
        self.selection = snapshot
            .selected_id
            .and_then(|id| snapshot.candidates.iter().position(|item| item.id == id));
        self.base = snapshot;
        self.reset_pages();
    }

    pub(super) fn set_visible(&mut self, visible: bool) {
        self.visible = visible;
    }

    pub(super) fn append(&mut self, candidates: Arc<[CandidateItem]>) {
        if candidates.is_empty() {
            return;
        }
        self.total_candidates += candidates.len();
        self.extra_candidates.push(candidates);
        self.reset_pages();
    }

    fn reset_pages(&mut self) {
        self.pages = (0..self.count() as u32).step_by(7).collect();
        self.page = self.selection.map_or(0, |index| self.page_for(index));
        self.invalidate_viewport();
    }

    fn candidate_at(&self, mut index: usize) -> Option<&CandidateItem> {
        if index < self.base.candidates.len() {
            return self.base.candidates.get(index);
        }
        index -= self.base.candidates.len();
        for chunk in &self.extra_candidates {
            if index < chunk.len() {
                return chunk.get(index);
            }
            index -= chunk.len();
        }
        None
    }

    pub(super) fn count(&self) -> usize {
        self.total_candidates
    }

    pub(super) fn visible(&self) -> bool {
        self.visible
    }

    pub(super) fn selection(&self) -> Option<usize> {
        self.selection
    }

    pub(super) fn candidate_text(&self, index: usize) -> Option<&str> {
        self.candidate_at(index).map(|item| item.text.as_str())
    }

    pub(super) fn selected_candidate_id(&self) -> Option<u32> {
        self.selection
            .and_then(|index| self.candidate_at(index))
            .map(|item| item.id)
    }

    pub(super) fn contains_candidate(&self, id: u32) -> bool {
        self.base.candidates.iter().any(|item| item.id == id)
            || self
                .extra_candidates
                .iter()
                .any(|chunk| chunk.iter().any(|item| item.id == id))
    }

    pub(super) fn selectable(&self) -> bool {
        self.selectable
    }

    pub(super) fn page_starts(&self) -> &[u32] {
        &self.pages
    }

    pub(super) fn page(&self) -> usize {
        self.page
    }

    pub(super) fn update_anchor(&mut self, anchor: ScreenRect) -> bool {
        if self.anchor == anchor {
            return false;
        }
        self.anchor = anchor;
        true
    }

    /// Projects the current model for the selected presentation surface.
    /// Native COM paging uses the base view id; custom IPC retains its current
    /// navigation id so a measured-page acknowledgement can be matched.
    pub(super) fn project_viewport(&mut self, custom_ui: bool) {
        if !custom_ui {
            self.navigation_id = 0;
        }
        self.viewport = Some(self.page_viewport());
    }

    pub(super) fn navigate_host(&mut self, nav: CandidateNav) {
        self.navigate(nav);
        self.project_viewport(false);
    }

    /// Projects an IPC navigation before the candidate window acknowledges its
    /// measured page. The navigation id advances only when the projection does.
    pub(super) fn project_custom_navigation(
        &mut self,
        nav: CandidateNav,
    ) -> Option<(u32, Option<u32>)> {
        let navigation_id = self.navigation_id.checked_add(1)?;
        let old_page = self.page;
        let old_selection = self.selection;
        self.navigate(nav);
        if matches!(nav, CandidateNav::Page { .. }) {
            self.selection = if self.page == old_page {
                old_selection
            } else {
                Some(self.pages[self.page] as usize)
            };
        }
        self.navigation_id = navigation_id;
        let viewport = self.page_viewport();
        let selected_id = self.selected_candidate_id();
        self.viewport = Some(viewport);
        Some((navigation_id, selected_id))
    }

    /// Accepts the viewport measured for the latest projected navigation,
    /// provided its generation, page span, and highlight still describe rows
    /// the model holds. Updates the model's measured page and selection as one transition.
    pub(super) fn accept_custom_viewport(&mut self, viewport: CandidateViewport) -> bool {
        if viewport.generation != self.base.generation
            || viewport.navigation_id != self.navigation_id
        {
            return false;
        }
        let page = usize::from(viewport.page_index);
        let Some(&start) = viewport.page_starts.get(page) else {
            return false;
        };
        let count = u32::try_from(self.count()).unwrap_or(u32::MAX);
        let end = viewport.page_starts.get(page + 1).copied().unwrap_or(count);
        let page_len = end.saturating_sub(start);
        if end > count
            || page_len == 0
            || page_len as usize > MAX_CANDIDATES
            || viewport
                .selected_index
                .is_some_and(|index| index >= page_len)
        {
            return false;
        }
        if self.set_pages(&viewport.page_starts).is_err() {
            return false;
        }
        self.page = page;
        self.selection = viewport
            .selected_index
            .map(|index| (start + index) as usize);
        self.viewport = Some(viewport);
        true
    }

    pub(super) fn current_key_context(
        &self,
        session: Option<&SessionMeta>,
    ) -> Option<KeyCandidateViewport> {
        if !session.is_some_and(|meta| meta.text.composing && meta.candidates_selectable) {
            return None;
        }
        let viewport = self.viewport.as_ref()?;
        let page = usize::from(viewport.page_index);
        let &page_start = viewport.page_starts.get(page)?;
        let count = u32::try_from(self.count()).unwrap_or(u32::MAX);
        let end = viewport.page_starts.get(page + 1).copied().unwrap_or(count);
        let page_len = u16::try_from(end.checked_sub(page_start)?).ok()?;
        Some(KeyCandidateViewport {
            generation: viewport.generation,
            page_start,
            page_len,
            selected_index: viewport.selected_index,
        })
    }

    pub(super) fn reset_view(&mut self) {
        self.navigation_id = 0;
        self.viewport = None;
    }

    fn invalidate_viewport(&mut self) {
        self.viewport = None;
    }

    pub(super) fn update_state(&mut self, state: CandidateStateUpdate) -> bool {
        let changed = self.visible != state.visible
            || self.selectable != state.selectable
            || self.anchor != state.anchor;
        if changed {
            self.visible = state.visible;
            self.selectable = state.selectable;
            self.anchor = state.anchor;
        }
        changed
    }

    /// The self-drawn window always shows a highlight: the model selection when
    /// there is one, otherwise the first candidate. The host viewport is built
    /// from `selection` directly, so this fallback never reaches it.
    pub(super) fn custom_snapshot(&self, show: bool) -> CustomSnapshot {
        let visible = self.visible && show;
        let selected_id = self
            .selected_candidate_id()
            .or_else(|| self.candidate_at(0).map(|item| item.id));
        CustomSnapshot {
            base: Arc::clone(&self.base),
            extra_candidates: self.extra_candidates.clone(),
            visible,
            selectable: self.selectable,
            anchor: self.anchor,
            selected_id,
        }
    }

    fn page_for(&self, index: usize) -> usize {
        self.pages
            .partition_point(|start| *start as usize <= index)
            .saturating_sub(1)
    }

    pub(super) fn set_pages(&mut self, pages: &[u32]) -> windows::core::Result<()> {
        let count = self.count();
        let starts_at_zero = pages.first() == Some(&0);
        let strictly_increasing = pages.array_windows::<2>().all(|pair| pair[0] < pair[1]);
        let last_page_in_bounds = pages.last().is_some_and(|last| (*last as usize) < count);
        let every_span_within_limit = pages.iter().enumerate().all(|(index, &start)| {
            let start = start as usize;
            let end = pages.get(index + 1).map_or(count, |&end| end as usize);
            end.saturating_sub(start) <= yivacy_ipc::MAX_CANDIDATES
        });
        let valid =
            starts_at_zero && strictly_increasing && last_page_in_bounds && every_span_within_limit;
        if !valid {
            return Err(E_INVALIDARG.into());
        }
        self.pages = pages.to_vec();
        self.page = self.selection.map_or(0, |index| self.page_for(index));
        Ok(())
    }

    pub(super) fn select(&mut self, index: usize) -> windows::core::Result<()> {
        if index >= self.count() {
            return Err(E_INVALIDARG.into());
        }
        self.selection = Some(index);
        self.page = self.page_for(index);
        Ok(())
    }

    fn navigate(&mut self, nav: CandidateNav) {
        if self.count() == 0 {
            return;
        }
        match nav {
            CandidateNav::Page { delta } => {
                self.page = self
                    .page
                    .saturating_add_signed(isize::from(delta))
                    .min(self.pages.len() - 1);
                self.selection = None;
            }
            CandidateNav::Move { delta } => {
                let start = self.pages[self.page] as usize;
                let index = self
                    .selection
                    .unwrap_or(start)
                    .saturating_add_signed(isize::from(delta))
                    .min(self.count() - 1);
                let _ = self.select(index);
            }
        }
    }

    fn page_span(&self) -> (usize, usize) {
        let start = self.pages.get(self.page).copied().unwrap_or(0) as usize;
        let end = self
            .pages
            .get(self.page + 1)
            .copied()
            .map_or(self.count(), |end| end as usize);
        (start, end.max(start))
    }

    pub(super) fn page_viewport(&self) -> CandidateViewport {
        let (start, end) = self.page_span();
        CandidateViewport {
            page_starts: self.pages.clone(),
            navigation_id: self.navigation_id,
            page_index: u16::try_from(self.page).unwrap_or(u16::MAX),
            generation: self.base.generation,
            selected_index: self
                .selection
                .filter(|index| *index >= start && *index < end)
                .and_then(|index| u32::try_from(index - start).ok()),
        }
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(candidate_navigation);
}
