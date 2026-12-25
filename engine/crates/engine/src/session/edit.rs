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
pub(super) enum CandidateRefresh {
    Immediate,
    Deferred,
}

/// Result of a foreground composition edit without candidate recomputation.
#[must_use]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditResult {
    pub snapshot: Arc<Snapshot>,
    pub candidates_changed: bool,
}

impl Session {
    pub(super) fn apply_composition_edit(
        &mut self,
        action: Action,
        refresh: CandidateRefresh,
    ) -> Result<(Arc<Snapshot>, bool), YivacyError> {
        let was_mode = self.mode;
        let raw_input = self.input.as_string();
        let Some(action) = self.normalize_extension_action(action)? else {
            return Ok((self.unchanged(), false));
        };
        let cursor_only = matches!(&action, Action::MoveCursor { .. });
        let resets_session = matches!(&action, Action::Reset);
        let (mut input, effective_history_len) = self.build_composition_draft(action)?;
        let code = input.as_string();
        let next_mode =
            self.resolve_next_mode(&code, &raw_input, cursor_only, effective_history_len);
        if let Some(boundary) = next_mode.boundary()
            && input.cursor() < boundary
        {
            // Mid-buffer edits can complete a mode prefix ahead of the caret.
            input.apply(&Action::MoveCursor {
                delta: (boundary - input.cursor()) as i32,
            })?;
        }
        let extension_boundary_crossed = was_mode.is_extension() != next_mode.is_extension();
        let clear_refresh_cache = extension_boundary_crossed
            || (refresh == CandidateRefresh::Immediate
                && (code.is_empty() || next_mode.is_extension()));
        enum PlannedPublish {
            Clear { candidates_current: bool },
            Retain { candidates_current: bool },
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
        } else if cursor_only
            || (refresh == CandidateRefresh::Immediate
                && code == raw_input
                && effective_history_len == self.selection_history.len()
                && self.candidates_current)
        {
            PlannedPublish::Retain {
                candidates_current: self.candidates_current,
            }
        } else if refresh == CandidateRefresh::Deferred && !next_mode.is_selecting() {
            if was_mode.is_selecting() {
                // Leaving the menu for a provider mode: drop the menu labels
                // immediately instead of showing them as stale candidates.
                PlannedPublish::Clear {
                    candidates_current: false,
                }
            } else {
                // Edits arrive on the foreground key path. Keep that path bounded:
                // both segmentation and candidate ranking run once the input has
                // settled in `refresh_candidates`.
                PlannedPublish::Retain {
                    candidates_current: false,
                }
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
                return Ok((self.publish_computation(*result, None), true));
            }
            PlannedPublish::Clear { candidates_current } => self.publish_cleared(ClearPublish {
                next_candidate_id: None,
                candidates_current,
                clear_refresh_cache,
                status: None,
                committed: None,
            }),
            PlannedPublish::Retain { candidates_current } => {
                self.publish_retained(candidates_current, clear_refresh_cache)
            }
        };
        let candidates_changed =
            snapshot.preedit.is_empty() || extension_boundary_crossed || was_mode != next_mode;
        Ok((snapshot, candidates_changed))
    }

    fn resolve_next_mode(
        &self,
        code: &str,
        raw_input: &str,
        cursor_only: bool,
        effective_history_len: usize,
    ) -> CompositionMode {
        if code.is_empty() {
            CompositionMode::Normal
        } else if cursor_only || code == raw_input {
            self.mode
        } else if effective_history_len > 0 {
            CompositionMode::Normal
        } else {
            match self.engine.resolve_extension(code) {
                Some(ExtensionTrigger::Selecting { selector_start, .. }) => {
                    CompositionMode::ExtensionSelecting { selector_start }
                }
                Some(ExtensionTrigger::Mode {
                    kind, query_start, ..
                }) => CompositionMode::ExtensionMode { kind, query_start },
                None => CompositionMode::Normal,
            }
        }
    }

    fn normalize_extension_action(
        &self,
        mut action: Action,
    ) -> Result<Option<Action>, YivacyError> {
        if let Some(boundary) = self.mode.boundary() {
            match &action {
                Action::MoveCursor { delta } => {
                    let current = self.input.cursor();
                    let requested = (current as i64 + i64::from(*delta))
                        .clamp(boundary as i64, self.input.len() as i64)
                        as usize;
                    action = Action::MoveCursor {
                        delta: requested as i32 - current as i32,
                    };
                }
                Action::Backspace if self.input.len() == boundary => {
                    if self.input.cursor() != boundary {
                        return Err(YivacyError::new(ErrorCode::InvalidInput));
                    }
                }
                Action::Backspace if self.input.cursor() <= boundary => {
                    return Ok(None);
                }
                Action::Delete if self.input.cursor() < boundary => {
                    action = Action::MoveCursor {
                        delta: boundary as i32 - self.input.cursor() as i32,
                    };
                }
                _ => {}
            }
        }
        Ok(Some(action))
    }

    fn build_composition_draft(&self, action: Action) -> Result<(InputBuffer, usize), YivacyError> {
        let mut input = self.input.clone();
        let mut history_len = self.selection_history.len();

        match action {
            Action::Key(_) | Action::InsertText(_) | Action::Delete | Action::MoveCursor { .. } => {
                input.apply(&action)?;
            }
            Action::Backspace if !self.selection_history.is_empty() => {
                // Restore every committed segment into the raw code so the caret
                // returns to segmented candidate selection instead of deleting a
                // character from the trailing pinyin.
                let restored = collect_selected_code(&self.selection_history);
                input.prepend(&restored)?;
                history_len = 0;
            }
            Action::Backspace => {
                input.apply(&Action::Backspace)?;
            }
            Action::Cancel | Action::Reset => {
                input.clear();
                history_len = 0;
            }
            Action::Commit | Action::CommitText(_) => {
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
