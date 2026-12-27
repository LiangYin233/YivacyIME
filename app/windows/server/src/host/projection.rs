//! Candidate-list, viewport, and presentation state for the active composition.

use super::view;
use std::sync::Arc;
use yivacy_engine::{Snapshot, SnapshotStatus};
use yivacy_ipc::candidate::{key_candidate_viewport, page_for, page_starts, resolve_candidate_nav};
use yivacy_ipc::engine::KeyCandidateViewport;
use yivacy_ipc::{
    CandidateIntent, CandidateItem, CandidateNav, CandidateSnapshot, CandidateViewport, ScreenRect,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct PresentationState {
    pub(super) anchor: ScreenRect,
    pub(super) renderer: yivacy_ipc::CandidatePresentation,
}

#[derive(Default)]
pub(super) struct CandidateProjection {
    pub(super) snapshot_revision: u64,
    pub(super) generation: u64,
    pub(super) candidates: Arc<[CandidateItem]>,
    pub(super) visible: bool,
    pub(super) selectable: bool,
    pages: Vec<u32>,
    page: usize,
    selection: Option<usize>,
    navigation_id: u32,
}

impl CandidateProjection {
    fn selected_id(&self) -> Option<u32> {
        self.selection
            .and_then(|index| self.candidates.get(index))
            .map(|item| item.id)
    }

    fn reset_pages(&mut self) {
        self.pages = page_starts(self.candidates.len());
        self.page = self
            .selection
            .map_or(0, |index| page_for(&self.pages, index));
    }

    fn clear(&mut self, generation: u64) {
        self.generation = generation;
        self.candidates = Arc::default();
        self.visible = false;
        self.selectable = false;
        self.pages.clear();
        self.page = 0;
        self.selection = None;
        self.navigation_id = 0;
    }

    pub(super) fn apply_snapshot(
        &mut self,
        snapshot: &Snapshot,
        candidates_changed: bool,
        candidates_current: bool,
        next_revision: &mut u64,
    ) -> bool {
        if is_composition_ended(snapshot) {
            self.clear(snapshot.generation);
            return true;
        }
        if candidates_changed {
            let items = view::candidate_items(snapshot);
            if items.is_empty() {
                self.clear(snapshot.generation);
                return false;
            }
            self.snapshot_revision = *next_revision;
            *next_revision = next_revision.wrapping_add(1).max(1);
            self.generation = snapshot.generation;
            self.candidates = items;
            self.visible = true;
            self.selectable = candidates_current;
            self.navigation_id = 0;
            self.selection = Some(0);
            self.reset_pages();
        } else {
            self.visible = !self.candidates.is_empty();
            self.selectable = candidates_current && self.visible;
        }
        false
    }

    pub(super) fn to_ui_snapshot(
        &self,
        anchor: ScreenRect,
        target: yivacy_ipc::CandidateTarget,
    ) -> CandidateSnapshot<Arc<[CandidateItem]>> {
        let selected_id = self
            .selected_id()
            .or_else(|| self.candidates.first().map(|item| item.id));
        CandidateSnapshot {
            target: Some(target),
            revision: self.snapshot_revision,
            generation: self.generation,
            selected_id,
            visible: self.visible,
            selectable: self.selectable,
            anchor,
            candidates: Arc::clone(&self.candidates),
        }
    }

    pub(super) fn contains_candidate(&self, id: u32) -> bool {
        self.candidates.iter().any(|item| item.id == id)
    }

    pub(super) fn project_navigation(&mut self, nav: CandidateNav) -> Option<CandidateIntent> {
        if self.candidates.is_empty() || !nav.is_valid() {
            return None;
        }
        let navigation_id = self.navigation_id.checked_add(1)?;
        let old_page = self.page;
        let old_selection = self.selection;
        let (target_page, selection) = resolve_candidate_nav(
            &self.pages,
            self.candidates.len(),
            self.page,
            self.selection,
            nav,
        );
        self.page = target_page;
        self.selection = match selection {
            Some(index) => Some(index),
            None if target_page == old_page => old_selection,
            None => self.pages.get(target_page).map(|&start| start as usize),
        };
        self.navigation_id = navigation_id;
        Some(CandidateIntent::new(navigation_id, nav))
    }

    pub(super) fn accept_viewport(&mut self, viewport: CandidateViewport) -> bool {
        if viewport.generation != self.generation || viewport.navigation_id != self.navigation_id {
            return false;
        }
        let Some((page, selection)) = viewport.resolve(self.candidates.len()) else {
            return false;
        };
        self.pages = viewport.page_starts;
        self.page = page;
        self.selection = selection;
        true
    }

    pub(super) fn key_context(
        &self,
        snapshot: &Snapshot,
        candidates_current: bool,
    ) -> Option<KeyCandidateViewport> {
        if snapshot.preedit.is_empty() || !candidates_current || !self.selectable {
            return None;
        }
        key_candidate_viewport(
            &self.pages,
            self.candidates.len(),
            self.generation,
            self.page,
            self.selection,
        )
    }
}

fn is_composition_ended(snapshot: &Snapshot) -> bool {
    matches!(snapshot.status, SnapshotStatus::Idle) || snapshot.preedit.is_empty()
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(projection);
}
