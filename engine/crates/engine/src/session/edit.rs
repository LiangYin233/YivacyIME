//! Foreground composition edits, extension-mode boundaries, and draft construction.

use super::input::InputBuffer;
use super::{
    ClearPublish, CompositionMode, Session, collect_selected_code, selected_code_char_len,
    selected_utf16_len,
};
use crate::candidates::CandidateComputation;
use std::sync::Arc;
use yivacy_extensions::ExtensionTrigger;
use yivacy_types::{Action, ErrorCode, MAX_PREEDIT_UTF16, Snapshot, YivacyError};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CandidateRefresh {
    /// Compute the new candidate page before publishing the selection.
    Immediate,
    /// Publish the edit first and let the host run the pending query.
    Deferred,
}

/// Result of a foreground session operation.
#[must_use]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditResult {
    pub snapshot: Arc<Snapshot>,
    pub candidates_changed: bool,
}

impl EditResult {
    pub(super) fn new(snapshot: Arc<Snapshot>, candidates_changed: bool) -> Self {
        Self {
            snapshot,
            candidates_changed,
        }
    }

    pub(super) fn changed(snapshot: Arc<Snapshot>) -> Self {
        Self::new(snapshot, true)
    }

    /// Set the candidate replacement flag for the host projection.
    pub fn with_changed(mut self, candidates_changed: bool) -> Self {
        self.candidates_changed = candidates_changed;
        self
    }
}

impl Session {
    pub(super) fn set_input_cursor(&mut self, target: usize) -> EditResult {
        if self.input.set_cursor(target) {
            let locked = selected_utf16_len(&self.selection_history) as u32;
            Arc::make_mut(&mut self.snapshot).cursor_utf16 = locked + self.input.cursor_utf16();
        } else if self.snapshot.committed.is_some() {
            // A cursor-only update must not replay the previous commit.
            Arc::make_mut(&mut self.snapshot).committed = None;
        }
        EditResult::new(self.shared_snapshot(), false)
    }

    pub(super) fn apply_composition_edit(
        &mut self,
        action: Action,
        refresh: CandidateRefresh,
    ) -> Result<EditResult, YivacyError> {
        // The caret is absent from CandidateInput. Keep both the projected
        // text and any pending query while moving within an active buffer.
        if let Action::MoveCursor { delta } = action {
            let target = self.input.cursor().saturating_add_signed(delta as isize);
            return Ok(self.set_input_cursor(target));
        }

        let was_mode = self.mode;
        let raw_input = self.input.as_string();
        let resets_session = matches!(&action, Action::Reset);
        let cancels = matches!(&action, Action::Cancel | Action::Reset);
        let had_candidates = !self.snapshot.candidates.is_empty();
        let (input, effective_history_len) = self.build_composition_draft(action)?;
        let code = input.as_string();
        let next_mode = self.resolve_next_mode(&code, &raw_input, effective_history_len);
        let extension_boundary_crossed = was_mode.is_extension() != next_mode.is_extension();
        let clear_refresh_cache = extension_boundary_crossed
            || (refresh == CandidateRefresh::Immediate
                && (code.is_empty() || next_mode.is_extension()));
        enum PlannedPublish {
            Clear { candidates_current: bool },
            Retain,
            Computed(Box<CandidateComputation>),
        }

        let plan = if was_mode.is_extension() && !next_mode.is_extension() {
            PlannedPublish::Clear {
                candidates_current: false,
            }
        } else if code.is_empty() {
            PlannedPublish::Clear {
                candidates_current: true,
            }
        } else if code == raw_input
            && effective_history_len == self.selection_history.len()
            && (refresh == CandidateRefresh::Deferred || self.candidates_current)
        {
            // Backspace at the start and delete at the end are no-ops.
            return Ok(EditResult::new(self.shared_snapshot(), false));
        } else if refresh == CandidateRefresh::Deferred && !next_mode.is_selecting() {
            if was_mode.is_selecting() {
                // Leaving the menu for a provider mode: drop the menu labels
                // immediately instead of showing them as stale candidates.
                PlannedPublish::Clear {
                    candidates_current: false,
                }
            } else {
                // Edits arrive on the foreground edit path. Keep that path bounded:
                // both segmentation and candidate ranking run once the input has
                // settled in `refresh_candidates`.
                PlannedPublish::Retain
            }
        } else {
            PlannedPublish::Computed(Box::new(self.compute_candidates_for(
                code,
                &self.selection_history[..effective_history_len],
            )?))
        };

        self.input = input;
        self.selection_history.truncate(effective_history_len);
        self.mode = next_mode;
        self.input_changed();
        if resets_session {
            self.clear_committed_contexts();
        } else {
            self.expire_host_context_if_idle();
        }
        let snapshot = match plan {
            PlannedPublish::Computed(result) => {
                return Ok(self.publish_computation(*result, None));
            }
            PlannedPublish::Clear { candidates_current } => self.publish_cleared(ClearPublish {
                next_candidate_id: None,
                candidates_current,
                clear_refresh_cache,
                status: None,
                committed: None,
            }),
            PlannedPublish::Retain => self.publish_retained(clear_refresh_cache),
        };
        let candidates_changed = if cancels {
            had_candidates
        } else {
            snapshot.preedit.is_empty() || extension_boundary_crossed || was_mode != next_mode
        };
        Ok(EditResult::new(snapshot, candidates_changed))
    }

    fn resolve_next_mode(
        &self,
        code: &str,
        raw_input: &str,
        effective_history_len: usize,
    ) -> CompositionMode {
        if code.is_empty() {
            CompositionMode::Normal
        } else if code == raw_input {
            self.mode
        } else if effective_history_len > 0 {
            CompositionMode::Normal
        } else {
            match self.engine.resolve_extension(code) {
                Some(ExtensionTrigger::Selecting { .. }) => CompositionMode::ExtensionSelecting,
                Some(ExtensionTrigger::Mode { kind, .. }) => {
                    CompositionMode::ExtensionMode { kind }
                }
                None => CompositionMode::Normal,
            }
        }
    }

    fn build_composition_draft(&self, action: Action) -> Result<(InputBuffer, usize), YivacyError> {
        let mut input = self.input.clone();
        let mut history_len = self.selection_history.len();

        match action {
            Action::InsertChar(ch) => input.insert_char(ch)?,
            Action::InsertText(text) => input.insert_text(&text)?,
            Action::Delete => input.delete(),
            Action::Backspace if !self.selection_history.is_empty() => {
                // Restore every committed segment into the raw code so the caret
                // returns to segmented candidate selection instead of deleting a
                // character from the trailing pinyin.
                let restored = collect_selected_code(&self.selection_history);
                input.prepend(&restored)?;
                history_len = 0;
            }
            Action::Backspace => input.backspace(),
            Action::Cancel | Action::Reset => {
                input.clear();
                history_len = 0;
            }
            Action::MoveCursor { .. } | Action::Commit | Action::CommitText(_) => {
                return Err(YivacyError::new(ErrorCode::InvalidInput));
            }
        }

        let effective_selections = &self.selection_history[..history_len];
        // Count the locked pinyin prefix with the remaining raw code.
        if input
            .len()
            .saturating_add(selected_code_char_len(effective_selections))
            > yivacy_rules::PinyinParameters::DEFAULT_MAX_CODE_LENGTH
        {
            return Err(YivacyError::new(ErrorCode::InputTooLong));
        }
        let preedit_utf16 = selected_utf16_len(effective_selections) + input.utf16_len();
        if preedit_utf16 > MAX_PREEDIT_UTF16 {
            return Err(YivacyError::new(ErrorCode::ResourceLimit));
        }

        Ok((input, history_len))
    }
}
