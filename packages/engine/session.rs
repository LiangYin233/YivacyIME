//! Thread-owned composition state and foreground input edits.

use super::candidates::CandidateLearning;
#[cfg(feature = "benchmark-timings")]
use super::engine::CandidateStageTimings;
use super::engine::Engine;
use super::extensions::{LearningPolicy, TeardownPolicy};
use super::input::InputBuffer;
use super::key_routing::KeyRouteState;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::thread;
use std::thread::ThreadId;
use yivacy_types::{
    Action, Candidate, CandidateSource, CommitResult, ErrorCode, HandleResult,
    KeyMapping as ConfigKeyMapping, LearningSelectionSignal, LearningToken, Snapshot,
    SnapshotStatus, YivacyError, MAX_PREEDIT_UTF16,
};

pub(super) fn is_cancelled(cancellation: Option<&AtomicBool>) -> bool {
    cancellation.is_some_and(|token| token.load(AtomicOrdering::Acquire))
}

/// A single-thread-owned, deterministic input state machine.
pub struct Session {
    pub(super) instance: u64,
    pub(super) revision: u64,
    pub(super) refresh_cancellation: Option<Arc<AtomicBool>>,
    pub(super) engine: Engine,
    pub(super) owner_thread: ThreadId,
    pub(super) input: InputBuffer,
    pub(super) selected_text: String,
    pub(super) selected_code: String,
    pub(super) selection_history: Vec<PartialSelection>,
    pub(super) candidate_learning: CandidateLearning,
    pub(super) analysis_cache: Option<Arc<yivacy_model::SegmentationAnalysis>>,
    pub(super) candidates_current: bool,
    #[cfg(feature = "benchmark-timings")]
    pub(super) last_candidate_timings: CandidateStageTimings,
    pub(super) pending_text: Option<String>,
    pub(super) key_state: KeyRouteState,
    pub(super) snapshot: Snapshot,
}

/// Result of a foreground composition edit without candidate recomputation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditResult {
    pub snapshot: Snapshot,
    pub candidates_changed: bool,
}

#[derive(Clone, Debug)]
pub(super) struct PartialSelection {
    pub(super) canonical_text: String,
    pub(super) rendered_text: String,
    pub(super) code: String,
    pub(super) source: CandidateSource,
    pub(super) candidate_id: u32,
    pub(super) token_path: Vec<LearningToken>,
    pub(super) learning_policy: LearningPolicy,
    pub(super) selection_signal: LearningSelectionSignal,
    pub(super) is_correction: bool,
}

pub(super) fn make_snapshot(
    selected_text: &str,
    input: &InputBuffer,
    segments: Vec<yivacy_types::Segment>,
    candidates: Vec<Candidate>,
    status: SnapshotStatus,
    committed: Option<CommitResult>,
) -> Snapshot {
    let selected_utf16 = u32::try_from(selected_text.encode_utf16().count()).unwrap_or(u32::MAX);
    Snapshot {
        preedit: format!("{}{}", selected_text, input.as_string()),
        cursor_utf16: selected_utf16.saturating_add(input.cursor_utf16()),
        segments,
        candidates,
        status,
        committed,
    }
}

pub(super) fn derive_status(
    input_empty: bool,
    selected_text_empty: bool,
    candidates_empty: bool,
) -> SnapshotStatus {
    if input_empty && selected_text_empty {
        SnapshotStatus::Idle
    } else if input_empty || candidates_empty {
        SnapshotStatus::Composing
    } else {
        SnapshotStatus::CandidateVisible
    }
}

impl Session {
    pub(super) fn new(engine: Engine, key_mappings: Vec<ConfigKeyMapping>) -> Self {
        static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);
        let max_code_length = engine.dictionary.parameters().pinyin.max_code_length;
        Self {
            instance: NEXT_INSTANCE.fetch_add(1, AtomicOrdering::Relaxed),
            revision: 0,
            refresh_cancellation: None,
            engine,
            owner_thread: thread::current().id(),
            input: InputBuffer::with_limit(max_code_length),
            selected_text: String::new(),
            selected_code: String::new(),
            selection_history: Vec::new(),
            candidate_learning: CandidateLearning::new(1),
            analysis_cache: None,
            candidates_current: true,
            #[cfg(feature = "benchmark-timings")]
            last_candidate_timings: CandidateStageTimings::default(),
            pending_text: None,
            key_state: KeyRouteState::new(key_mappings),
            snapshot: Snapshot {
                preedit: String::new(),
                cursor_utf16: 0,
                segments: Vec::new(),
                candidates: Vec::new(),
                status: SnapshotStatus::Idle,
                committed: None,
            },
        }
    }

    /// Returns whether the raw preedit belongs to a registered extension.
    pub(super) fn is_extension_mode(&self) -> bool {
        self.engine.resolve_mode(&self.input.as_string()).is_some()
    }

    /// Returns whether the current ordinary input is an eligible extension trigger.
    pub(super) fn can_enter_extension_mode(&self) -> bool {
        self.selected_text.is_empty()
            && self.selected_code.is_empty()
            && self.selection_history.is_empty()
            && self.input.cursor() == self.input.len()
            && self
                .engine
                .extension_resources
                .mode_registry
                .contains_command(&self.input.as_string())
    }

    /// Appends the mode separator once and invalidates the old ordinary query.
    pub(super) fn enter_extension_mode(&mut self) -> Result<HandleResult, YivacyError> {
        self.ensure_owner_thread()?;
        if !self.can_enter_extension_mode() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        let mut input = self.input.clone();
        input.apply(&Action::Key(yivacy_types::KeyStroke::text('\\')))?;
        let snapshot = make_snapshot(
            &self.selected_text,
            &input,
            Vec::new(),
            Vec::new(),
            SnapshotStatus::Composing,
            None,
        );
        self.input = input;
        self.candidate_learning.clear();
        self.analysis_cache = None;
        self.candidates_current = false;
        self.input_changed();
        Ok(self.publish(snapshot))
    }

    pub fn teardown_policy(&self) -> TeardownPolicy {
        if self.is_extension_mode() {
            TeardownPolicy::CancelComposition
        } else {
            TeardownPolicy::CommitPreedit
        }
    }

    pub(super) fn input_changed(&mut self) {
        self.revision += 1;
        self.cancel_candidate_query();
    }

    pub fn cancel_candidate_query(&mut self) {
        if let Some(token) = self.refresh_cancellation.take() {
            token.store(true, AtomicOrdering::Release);
        }
    }

    /// Returns and clears the last refresh's phase timings.
    #[cfg(feature = "benchmark-timings")]
    pub fn take_candidate_stage_timings(&mut self) -> CandidateStageTimings {
        std::mem::take(&mut self.last_candidate_timings)
    }

    /// Returns the current immutable snapshot.
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// Returns whether the candidate list belongs to the current input.
    pub fn candidates_current(&self) -> bool {
        self.candidates_current
    }

    /// Publishes `snapshot` as the current state and returns it.
    pub(super) fn publish(&mut self, snapshot: Snapshot) -> HandleResult {
        self.snapshot = snapshot.clone();
        HandleResult {
            snapshot,
            committed: None,
        }
    }

    /// Returns the current snapshot without a commit result.
    pub(super) fn unchanged(&self) -> HandleResult {
        HandleResult {
            snapshot: self.snapshot.clone(),
            committed: None,
        }
    }

    /// Applies one action to the current session state.
    pub fn handle(&mut self, action: Action) -> Result<HandleResult, YivacyError> {
        let (result, _) = self.handle_with_candidate(action, true, "")?;
        Ok(result)
    }

    /// Commits the composition and mapped text in one bounded state transition.
    pub(super) fn commit_with_suffix(&mut self, suffix: &str) -> Result<HandleResult, YivacyError> {
        let (result, _) = self.handle_with_candidate(Action::Commit, true, suffix)?;
        Ok(result)
    }

    /// Applies a composition edit while retaining the previous candidate list.
    /// Candidate ranking and segmentation are deferred until
    /// [`Session::refresh_candidates`].
    pub fn edit(&mut self, action: Action) -> Result<HandleResult, YivacyError> {
        let (result, _) = self.edit_internal(action)?;
        Ok(result)
    }

    /// Applies a foreground edit and reports whether the published candidates changed.
    pub fn edit_with_change(&mut self, action: Action) -> Result<EditResult, YivacyError> {
        let (result, candidates_changed) = self.edit_internal(action)?;
        Ok(EditResult {
            snapshot: result.snapshot,
            candidates_changed,
        })
    }

    fn edit_internal(&mut self, action: Action) -> Result<(HandleResult, bool), YivacyError> {
        if !matches!(
            action,
            Action::Key(_)
                | Action::InsertText(_)
                | Action::Backspace
                | Action::Delete
                | Action::MoveCursor { .. }
        ) {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        self.handle_with_candidate(action, false, "")
    }

    /// Recomputes the candidate list for the current input.
    pub fn refresh_candidates(&mut self) -> Result<HandleResult, YivacyError> {
        let query = self.prepare_candidate_query(Arc::new(AtomicBool::new(false)))?;
        let result = query
            .run()?
            .ok_or_else(|| YivacyError::new(ErrorCode::Internal))?;
        self.apply_candidate_query(result)?
            .ok_or_else(|| YivacyError::new(ErrorCode::Internal))
    }

    /// Recomputes candidates and leaves the session unchanged if cancelled.
    ///
    /// Cancellation is checked during segmentation, ranking, and correction.
    /// A cancelled refresh never publishes its partial candidates or consumes
    /// candidate identifiers.
    pub fn refresh_candidates_cancellable(
        &mut self,
        cancellation: &AtomicBool,
    ) -> Result<Option<HandleResult>, YivacyError> {
        self.ensure_owner_thread()?;
        #[cfg(feature = "benchmark-timings")]
        {
            self.last_candidate_timings = CandidateStageTimings::default();
        }
        let input = self.candidate_input(self.input.as_string(), &self.selection_history);
        let Some(result) = self.engine.compute(&input, Some(cancellation))? else {
            return Ok(None);
        };
        Ok(Some(self.finish_candidate_computation(result)?))
    }

    /// Applies a candidate commit as one state transition.
    fn handle_with_candidate(
        &mut self,
        mut action: Action,
        refresh_candidates: bool,
        commit_suffix: &str,
    ) -> Result<(HandleResult, bool), YivacyError> {
        self.ensure_owner_thread()?;
        let cleared = matches!(action, Action::Cancel | Action::Reset);
        let mut exits_extension_mode = false;
        let raw_input = self.input.as_string();
        let mode = self.engine.resolve_mode(&raw_input);
        let was_extension = mode.is_some();
        if let Some(mode) = &mode {
            let query_start = mode.command.chars().count() + 1;
            match &action {
                Action::MoveCursor { delta } => {
                    let current = self.input.cursor();
                    let requested = (current as i64 + i64::from(*delta))
                        .clamp(query_start as i64, self.input.len() as i64)
                        as usize;
                    action = Action::MoveCursor {
                        delta: requested as i32 - current as i32,
                    };
                }
                Action::Backspace if mode.query.is_empty() => {
                    if self.input.cursor() != query_start {
                        return Err(YivacyError::new(ErrorCode::InvalidInput));
                    }
                    exits_extension_mode = true;
                }
                Action::Backspace if self.input.cursor() <= query_start => {
                    return Ok((self.unchanged(), false));
                }
                Action::Delete if self.input.cursor() < query_start => {
                    action = Action::MoveCursor {
                        delta: query_start as i32 - self.input.cursor() as i32,
                    };
                }
                _ => {}
            }
        }
        let cursor_only = matches!(&action, Action::MoveCursor { .. });
        if matches!(&action, Action::Commit)
            && mode.is_some()
            && (!self.candidates_current || self.snapshot.candidates.is_empty())
        {
            return Ok((self.unchanged(), false));
        }
        if matches!(action, Action::Commit) && !self.candidates_current {
            return Err(YivacyError::new(ErrorCode::CandidateOutOfRange));
        }

        let mut draft_input = self.input.clone();
        let mut selected_text = self.selected_text.clone();
        let mut selected_code = self.selected_code.clone();
        let mut selection_history = self.selection_history.clone();

        match action {
            Action::Key(stroke) => {
                draft_input.apply(&Action::Key(stroke))?;
            }
            Action::InsertText(text) => {
                draft_input.apply(&Action::InsertText(text))?;
            }
            Action::Backspace => {
                if draft_input.cursor() == 0 && !selection_history.is_empty() {
                    if let Some(selection) = selection_history.pop() {
                        if selected_text.ends_with(&selection.rendered_text)
                            && selected_code.ends_with(&selection.code)
                        {
                            selected_text.truncate(
                                selected_text
                                    .len()
                                    .saturating_sub(selection.rendered_text.len()),
                            );
                            selected_code
                                .truncate(selected_code.len().saturating_sub(selection.code.len()));
                            draft_input.prepend(&selection.code)?;
                        }
                    }
                } else {
                    draft_input.apply(&Action::Backspace)?;
                }
            }
            Action::Delete | Action::MoveCursor { .. } => {
                draft_input.apply(&action)?;
            }
            Action::Cancel | Action::Reset => {
                draft_input.clear();
                selected_text.clear();
                selected_code.clear();
                selection_history.clear();
            }
            Action::Commit => {
                return self
                    .commit_default_candidate(mode.is_some(), commit_suffix)
                    .map(|result| (result, true));
            }
            Action::CommitText(text) => {
                return self
                    .commit_literal_text(text, commit_suffix)
                    .map(|result| (result, true));
            }
        }

        // Count the locked pinyin prefix with the remaining raw code.
        if draft_input
            .len()
            .saturating_add(selected_code.chars().count())
            > self.engine.dictionary.parameters().pinyin.max_code_length
        {
            return Err(YivacyError::new(ErrorCode::InputTooLong));
        }

        let code = draft_input.as_string();
        if selected_text.encode_utf16().count() + code.encode_utf16().count() > MAX_PREEDIT_UTF16 {
            return Err(YivacyError::new(ErrorCode::ResourceLimit));
        }
        let composing = !code.is_empty() || !selected_text.is_empty();
        let mut computation = None;
        let (segments, candidates, candidates_current, clear_candidate_learning) =
            if exits_extension_mode {
                (Vec::new(), Vec::new(), false, true)
            } else if !composing {
                (Vec::new(), Vec::new(), true, true)
            } else if cursor_only {
                (
                    self.snapshot.segments.clone(),
                    self.snapshot.candidates.clone(),
                    self.candidates_current,
                    false,
                )
            } else if !refresh_candidates {
                // Edits arrive on the foreground key path. Keep that path bounded:
                // both segmentation and candidate ranking run once the input has
                // settled in `refresh_candidates`.
                (Vec::new(), self.snapshot.candidates.clone(), false, false)
            } else if code.is_empty() {
                (Vec::new(), Vec::new(), true, true)
            } else if code == raw_input
                && selected_text == self.selected_text
                && self.candidates_current
            {
                let segments = self.snapshot.segments.clone();
                (segments, self.snapshot.candidates.clone(), true, false)
            } else {
                let input = self.candidate_input(code.clone(), &selection_history);
                computation = Some(
                    self.engine
                        .compute(&input, None)?
                        .ok_or_else(|| YivacyError::new(ErrorCode::Internal))?,
                );
                (Vec::new(), Vec::new(), true, false)
            };
        self.input = draft_input;
        self.selected_text = selected_text;
        self.selected_code = selected_code;
        self.selection_history = selection_history;
        self.input_changed();
        if cleared {
            self.pending_text = None;
        }
        if let Some(result) = computation {
            return Ok((self.apply_candidates(result, None), true));
        }
        let is_extension = if exits_extension_mode || code.is_empty() {
            false
        } else if cursor_only || code == raw_input {
            was_extension
        } else {
            self.engine.resolve_mode(&code).is_some()
        };
        let status = derive_status(
            code.is_empty(),
            self.selected_text.is_empty(),
            candidates.is_empty(),
        );
        let snapshot = make_snapshot(
            &self.selected_text,
            &self.input,
            segments,
            candidates,
            status,
            None,
        );
        let candidates_changed = snapshot.preedit.is_empty() || was_extension != is_extension;
        self.candidates_current = candidates_current;
        if clear_candidate_learning {
            self.candidate_learning.clear();
        }
        if exits_extension_mode || (refresh_candidates && (code.is_empty() || is_extension)) {
            self.analysis_cache = None;
        }
        Ok((self.publish(snapshot), candidates_changed))
    }

    pub(super) fn ensure_owner_thread(&self) -> Result<(), YivacyError> {
        if thread::current().id() != self.owner_thread {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        Ok(())
    }
}
