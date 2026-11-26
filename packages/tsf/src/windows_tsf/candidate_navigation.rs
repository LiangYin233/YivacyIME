//! Minimal candidate list state for UIless native `ITfCandidateListUIElement` hosts.

use windows::Win32::Foundation::E_INVALIDARG;
use yivacy_ipc::engine::KeyCandidateViewport;
use yivacy_ipc::{CandidateNav, HostCandidateBatch, HostCandidateItem, MAX_CANDIDATES};

#[derive(Default)]
pub(super) struct HostCandidateList {
    generation: u64,
    selectable: bool,
    candidates: Vec<HostCandidateItem>,
    pages: Vec<u32>,
    page: usize,
    selection: Option<usize>,
}

impl HostCandidateList {
    pub(super) fn replace(&mut self, batch: HostCandidateBatch) {
        self.generation = batch.generation;
        self.selectable = batch.selectable;
        self.candidates = batch.candidates;
        self.pages = (0..self.candidates.len() as u32).step_by(7).collect();
        self.page = 0;
        self.selection = None;
    }

    pub(super) fn clear(&mut self) {
        self.candidates.clear();
        self.pages.clear();
        self.page = 0;
        self.selection = None;
        self.selectable = false;
    }

    pub(super) fn count(&self) -> usize {
        self.candidates.len()
    }

    pub(super) fn selectable(&self) -> bool {
        self.selectable
    }

    pub(super) fn selection(&self) -> Option<usize> {
        self.selection
    }

    pub(super) fn candidate_text(&self, index: usize) -> Option<&str> {
        self.candidates.get(index).map(|item| item.text.as_str())
    }

    pub(super) fn selected_candidate_id(&self) -> Option<u32> {
        self.selection
            .and_then(|index| self.candidates.get(index))
            .map(|item| item.id)
    }

    pub(super) fn contains_candidate(&self, id: u32) -> bool {
        self.candidates.iter().any(|item| item.id == id)
    }

    pub(super) fn page_starts(&self) -> &[u32] {
        &self.pages
    }

    pub(super) fn page(&self) -> usize {
        self.page
    }

    fn page_for(&self, index: usize) -> usize {
        self.pages
            .partition_point(|start| *start as usize <= index)
            .saturating_sub(1)
    }

    pub(super) fn set_pages(&mut self, pages: &[u32]) -> windows::core::Result<()> {
        let count = self.candidates.len();
        let valid = pages.first() == Some(&0)
            && pages.array_windows::<2>().all(|pair| pair[0] < pair[1])
            && pages.last().is_some_and(|last| (*last as usize) < count)
            && pages.iter().enumerate().all(|(i, &start)| {
                let end = pages.get(i + 1).map_or(count, |&next| next as usize);
                end.saturating_sub(start as usize) <= MAX_CANDIDATES
            });
        if !valid {
            return Err(E_INVALIDARG.into());
        }
        self.pages = pages.to_vec();
        self.page = self.selection.map_or(0, |index| self.page_for(index));
        Ok(())
    }

    pub(super) fn select(&mut self, index: usize) -> windows::core::Result<()> {
        if index >= self.candidates.len() {
            return Err(E_INVALIDARG.into());
        }
        self.selection = Some(index);
        self.page = self.page_for(index);
        Ok(())
    }

    pub(super) fn navigate(&mut self, nav: CandidateNav) {
        if self.candidates.is_empty() {
            return;
        }
        match nav {
            CandidateNav::Page { delta } => {
                self.page = self
                    .page
                    .saturating_add_signed(isize::from(delta))
                    .min(self.pages.len().saturating_sub(1));
                self.selection = None;
            }
            CandidateNav::Move { delta } => {
                let start = self.pages.get(self.page).copied().unwrap_or(0) as usize;
                let index = self
                    .selection
                    .unwrap_or(start)
                    .saturating_add_signed(isize::from(delta))
                    .min(self.candidates.len() - 1);
                let _ = self.select(index);
            }
        }
    }

    pub(super) fn key_context(&self, composing: bool) -> Option<KeyCandidateViewport> {
        if !composing || !self.selectable || self.candidates.is_empty() {
            return None;
        }
        let &page_start = self.pages.get(self.page)?;
        let count = u32::try_from(self.candidates.len()).unwrap_or(u32::MAX);
        let end = self.pages.get(self.page + 1).copied().unwrap_or(count);
        let page_len = u16::try_from(end.checked_sub(page_start)?).ok()?;
        let selected_index = self
            .selection
            .filter(|&i| i >= page_start as usize && i < end as usize)
            .and_then(|i| u32::try_from(i - page_start as usize).ok());
        Some(KeyCandidateViewport {
            generation: self.generation,
            page_start,
            page_len,
            selected_index,
        })
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(candidate_navigation);
}
