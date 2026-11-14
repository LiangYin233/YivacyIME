//! Thread-owned composition state, selection transitions, and foreground input edits.

#[cfg(test)]
use super::candidates::CandidateMetadata;
use super::candidates::{
    default_commit_candidate, take_candidate_id, CandidateComputation, CandidateInput,
    CandidateLearning, CandidateQuery, CandidateQueryResult,
};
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
    Action, Candidate, CandidateAttribute, CandidateSource, CommitResult, ErrorCode, HandleResult,
    KeyMapping as ConfigKeyMapping, LearningEvent, LearningSelectionSignal, LearningToken, Segment,
    Snapshot, SnapshotStatus, YivacyError, MAX_COMMIT_UTF16, MAX_PREEDIT_UTF16,
};

/// A single-thread-owned, deterministic input state machine.
pub struct Session {
    instance: u64,
    revision: u64,
    refresh_cancellation: Option<Arc<AtomicBool>>,
    engine: Engine,
    owner_thread: ThreadId,
    input: InputBuffer,
    selected_text: String,
    selected_code: String,
    selection_history: Vec<PartialSelection>,
    candidate_learning: CandidateLearning,
    analysis_cache: Option<Arc<yivacy_model::SegmentationAnalysis>>,
    candidates_current: bool,
    #[cfg(feature = "benchmark-timings")]
    last_candidate_timings: CandidateStageTimings,
    key_state: KeyRouteState,
    snapshot: Snapshot,
}

/// Result of a foreground composition edit without candidate recomputation.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditResult {
    pub snapshot: Snapshot,
    pub candidates_changed: bool,
}

#[derive(Clone, Debug)]
struct PartialSelection {
    canonical_text: String,
    rendered_text: String,
    code: String,
    source: CandidateSource,
    candidate_id: u32,
    token_path: Vec<LearningToken>,
    learning_policy: LearningPolicy,
    selection_signal: LearningSelectionSignal,
    is_correction: bool,
}

enum CommitSelection<'a> {
    Candidate(&'a Candidate),
    RawInput,
    SelectedText,
    LiteralText(String),
}

struct PreparedCommit {
    commit: CommitResult,
    next_candidate_id: u32,
    learning_event: Option<LearningEvent>,
}

enum BatchTransition {
    Replace(CandidateComputation),
    Retain {
        segments: Vec<Segment>,
        candidates: Vec<Candidate>,
        candidates_current: bool,
        clear_analysis_cache: bool,
    },
    Clear {
        next_candidate_id: Option<u32>,
        candidates_current: bool,
        clear_analysis_cache: bool,
    },
}

fn make_snapshot(
    selected_text: &str,
    input: &InputBuffer,
    segments: Vec<Segment>,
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

fn derive_status(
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

fn selected_token_context(selections: &[PartialSelection]) -> Vec<LearningToken> {
    let mut context = Vec::with_capacity(2);
    for selection in selections.iter().rev() {
        for token in selection.token_path.iter().rev() {
            context.push(token.clone());
            if context.len() == 2 {
                context.reverse();
                return context;
            }
        }
    }
    context.reverse();
    context
}

impl Session {
    pub(super) fn new(engine: Engine, key_mappings: Vec<ConfigKeyMapping>) -> Self {
        static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);
        let max_code_length = engine.parameters.pinyin.max_code_length;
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

    pub(super) fn key_state(&self) -> &KeyRouteState {
        &self.key_state
    }

    pub(super) fn key_state_mut(&mut self) -> &mut KeyRouteState {
        &mut self.key_state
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
        self.input = input;
        self.input_changed();
        Ok(self.publish(
            BatchTransition::Clear {
                next_candidate_id: None,
                candidates_current: false,
                clear_analysis_cache: true,
            },
            Some(SnapshotStatus::Composing),
            None,
        ))
    }

    pub fn teardown_policy(&self) -> TeardownPolicy {
        if self.is_extension_mode() {
            TeardownPolicy::CancelComposition
        } else {
            TeardownPolicy::CommitPreedit
        }
    }

    fn set_composition(
        &mut self,
        input: InputBuffer,
        selected_text: String,
        selected_code: String,
        selection_history: Vec<PartialSelection>,
    ) {
        self.input = input;
        self.selected_text = selected_text;
        self.selected_code = selected_code;
        self.selection_history = selection_history;
        self.input_changed();
    }

    fn input_changed(&mut self) {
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

    /// Single state-transition seam: updates batch/cache state and publishes `self.snapshot`.
    fn publish(
        &mut self,
        batch: BatchTransition,
        status: Option<SnapshotStatus>,
        committed: Option<CommitResult>,
    ) -> HandleResult {
        let snapshot = match batch {
            BatchTransition::Replace(CandidateComputation {
                batch,
                analysis_cache,
            }) => {
                let status = status.unwrap_or_else(|| {
                    derive_status(
                        self.input.is_empty(),
                        self.selected_text.is_empty(),
                        batch.candidates.is_empty(),
                    )
                });
                #[cfg(feature = "benchmark-timings")]
                {
                    self.last_candidate_timings = batch.timings;
                }
                self.candidate_learning = batch.learning;
                self.analysis_cache = analysis_cache;
                self.candidates_current = true;
                yivacy_rules::measure_stage!(&mut self.last_candidate_timings, snapshot_ns, {
                    make_snapshot(
                        &self.selected_text,
                        &self.input,
                        batch.segments,
                        batch.candidates,
                        status,
                        committed.clone(),
                    )
                })
            }
            BatchTransition::Retain {
                segments,
                candidates,
                candidates_current,
                clear_analysis_cache,
            } => {
                if clear_analysis_cache {
                    self.analysis_cache = None;
                }
                self.candidates_current = candidates_current;
                let status = status.unwrap_or_else(|| {
                    derive_status(
                        self.input.is_empty(),
                        self.selected_text.is_empty(),
                        candidates.is_empty(),
                    )
                });
                make_snapshot(
                    &self.selected_text,
                    &self.input,
                    segments,
                    candidates,
                    status,
                    committed.clone(),
                )
            }
            BatchTransition::Clear {
                next_candidate_id,
                candidates_current,
                clear_analysis_cache,
            } => {
                match next_candidate_id {
                    Some(next_id) => self.candidate_learning = CandidateLearning::new(next_id),
                    None => self.candidate_learning.clear(),
                }
                if clear_analysis_cache {
                    self.analysis_cache = None;
                }
                self.candidates_current = candidates_current;
                let status = status.unwrap_or_else(|| {
                    derive_status(self.input.is_empty(), self.selected_text.is_empty(), true)
                });
                make_snapshot(
                    &self.selected_text,
                    &self.input,
                    Vec::new(),
                    Vec::new(),
                    status,
                    committed.clone(),
                )
            }
        };
        self.snapshot = snapshot.clone();
        HandleResult {
            snapshot,
            committed,
        }
    }

    /// Returns the current snapshot without a commit result.
    fn unchanged(&self) -> HandleResult {
        HandleResult {
            snapshot: self.snapshot.clone(),
            committed: None,
        }
    }

    fn candidate_input(
        &self,
        code: String,
        selection_history: &[PartialSelection],
    ) -> CandidateInput {
        CandidateInput {
            code,
            context: selected_token_context(selection_history),
            prior_utf16_len: selection_history
                .iter()
                .map(|selection| selection.rendered_text.encode_utf16().count())
                .sum(),
            prior_char_len: selection_history
                .iter()
                .map(|selection| selection.rendered_text.chars().count())
                .sum(),
            analysis_cache: self.analysis_cache.clone(),
            next_candidate_id: self.candidate_learning.next_id(),
        }
    }

    pub fn prepare_candidate_query(
        &mut self,
        cancellation: Arc<AtomicBool>,
    ) -> Result<CandidateQuery, YivacyError> {
        self.ensure_owner_thread()?;
        if let Some(previous) = self.refresh_cancellation.replace(Arc::clone(&cancellation)) {
            previous.store(true, AtomicOrdering::Release);
        }
        Ok(CandidateQuery::new(
            self.engine.clone(),
            self.candidate_input(self.input.as_string(), &self.selection_history),
            self.instance,
            self.revision,
            cancellation,
        ))
    }

    pub fn apply_candidate_query(
        &mut self,
        result: CandidateQueryResult,
        post_commit: Option<&str>,
    ) -> Result<Option<HandleResult>, YivacyError> {
        self.ensure_owner_thread()?;
        let Some(computation) = self.accept_candidate_query(result) else {
            return Ok(None);
        };
        let applied = match post_commit {
            Some(suffix) => self.commit_computed_candidates(computation, suffix)?,
            None => self.publish(BatchTransition::Replace(computation), None, None),
        };
        Ok(Some(applied))
    }

    fn accept_candidate_query(
        &mut self,
        result: CandidateQueryResult,
    ) -> Option<CandidateComputation> {
        if result.cancellation.load(AtomicOrdering::Acquire)
            || result.instance != self.instance
            || result.revision != self.revision
        {
            return None;
        }
        // A finished query must permit a retry even if its post-commit fails.
        self.refresh_cancellation = None;
        Some(result.computation)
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
        self.apply_candidate_query(result, None)?
            .ok_or_else(|| YivacyError::new(ErrorCode::Internal))
    }

    /// Recomputes candidates and leaves the session unchanged if cancelled.
    ///
    /// Cancellation is checked during segmentation, ranking, and correction.
    /// A cancelled refresh never publishes its partial candidates or consumes
    /// candidate identifiers.
    #[cfg(test)]
    pub(super) fn refresh_candidates_cancellable(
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
        Ok(Some(self.publish(
            BatchTransition::Replace(result),
            None,
            None,
        )))
    }

    /// Applies a candidate commit as one state transition.
    fn handle_with_candidate(
        &mut self,
        mut action: Action,
        refresh_candidates: bool,
        commit_suffix: &str,
    ) -> Result<(HandleResult, bool), YivacyError> {
        self.ensure_owner_thread()?;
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
            > self.engine.parameters.pinyin.max_code_length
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
        self.set_composition(draft_input, selected_text, selected_code, selection_history);
        if let Some(result) = computation {
            return Ok((
                self.publish(BatchTransition::Replace(result), None, None),
                true,
            ));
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
        let clear_analysis_cache =
            exits_extension_mode || (refresh_candidates && (code.is_empty() || is_extension));
        let batch = if clear_candidate_learning {
            BatchTransition::Clear {
                next_candidate_id: None,
                candidates_current,
                clear_analysis_cache,
            }
        } else {
            BatchTransition::Retain {
                segments,
                candidates,
                candidates_current,
                clear_analysis_cache,
            }
        };
        let result = self.publish(batch, Some(status), None);
        let candidates_changed =
            result.snapshot.preedit.is_empty() || was_extension != is_extension;
        Ok((result, candidates_changed))
    }

    fn commit_default_candidate(
        &mut self,
        extension_mode: bool,
        suffix: &str,
    ) -> Result<HandleResult, YivacyError> {
        let prepared = self.prepare_default_commit(
            extension_mode,
            &self.snapshot.candidates,
            &self.candidate_learning,
        )?;
        self.finish_commit(prepared, suffix)
    }

    fn prepare_default_commit(
        &self,
        extension_mode: bool,
        candidates: &[Candidate],
        learning: &CandidateLearning,
    ) -> Result<PreparedCommit, YivacyError> {
        if self.input.is_empty() && self.selected_text.is_empty() {
            return Err(YivacyError::new(ErrorCode::NoComposition));
        }
        let candidate = if extension_mode {
            candidates.first()
        } else {
            default_commit_candidate(candidates, self.input.len())
        };
        let selection = if let Some(candidate) = candidate {
            CommitSelection::Candidate(candidate)
        } else if self.input.is_empty() {
            CommitSelection::SelectedText
        } else {
            CommitSelection::RawInput
        };
        self.prepare_commit(selection, candidates, learning)
    }

    fn commit_computed_candidates(
        &mut self,
        computation: CandidateComputation,
        suffix: &str,
    ) -> Result<HandleResult, YivacyError> {
        let extension_mode = self.is_extension_mode();
        if extension_mode && computation.batch.candidates.is_empty() {
            return Ok(self.publish(BatchTransition::Replace(computation), None, None));
        }
        let prepared = self.prepare_default_commit(
            extension_mode,
            &computation.batch.candidates,
            &computation.batch.learning,
        )?;
        #[cfg(feature = "benchmark-timings")]
        let timings = computation.batch.timings;
        let result = self.finish_commit(prepared, suffix)?;
        #[cfg(feature = "benchmark-timings")]
        {
            self.last_candidate_timings = timings;
        }
        Ok(result)
    }

    fn commit_literal_text(
        &mut self,
        text: String,
        suffix: &str,
    ) -> Result<HandleResult, YivacyError> {
        if text.is_empty() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        let prepared = self.prepare_commit(
            CommitSelection::LiteralText(text),
            &self.snapshot.candidates,
            &self.candidate_learning,
        )?;
        self.finish_commit(prepared, suffix)
    }

    fn prepare_commit(
        &self,
        selection: CommitSelection<'_>,
        candidates: &[Candidate],
        learning: &CandidateLearning,
    ) -> Result<PreparedCommit, YivacyError> {
        let mut next_candidate_id = learning.next_id();
        let mut canonical_text: String = self
            .selection_history
            .iter()
            .map(|step| step.canonical_text.as_str())
            .collect();
        let mut selection_signals: Vec<_> = self
            .selection_history
            .iter()
            .map(|step| step.selection_signal)
            .collect();
        let mut skip_learning = self
            .selection_history
            .iter()
            .any(|step| step.learning_policy == LearningPolicy::Skip);
        let mut is_correction = self.selection_history.iter().any(|step| step.is_correction);
        let mut trailing_tokens: &[LearningToken] = &[];
        let commit = match selection {
            CommitSelection::Candidate(candidate) => {
                let (metadata, signal) =
                    learning.selection_learning(candidates, candidate.id, self.input.len())?;
                selection_signals.push(signal);
                skip_learning |= metadata.learning_policy == LearningPolicy::Skip;
                canonical_text.push_str(&metadata.canonical_text);
                is_correction |= candidate.source == CandidateSource::Dictionary
                    && candidate
                        .attributes
                        .contains(&CandidateAttribute::Correction);
                trailing_tokens = &metadata.token_path;
                CommitResult {
                    text: format!("{}{}", self.selected_text, candidate.text),
                    source: candidate.source,
                    candidate_id: candidate.id,
                }
            }
            CommitSelection::SelectedText => {
                let last = self
                    .selection_history
                    .last()
                    .expect("selected text has selection history");
                CommitResult {
                    text: self.selected_text.clone(),
                    source: last.source,
                    candidate_id: last.candidate_id,
                }
            }
            CommitSelection::RawInput => {
                let code = self.input.as_string();
                canonical_text.push_str(&code);
                CommitResult {
                    text: format!("{}{}", self.selected_text, code),
                    source: CandidateSource::Fallback,
                    candidate_id: take_candidate_id(&mut next_candidate_id)?,
                }
            }
            CommitSelection::LiteralText(text) => {
                skip_learning = true;
                CommitResult {
                    text,
                    source: CandidateSource::Fallback,
                    candidate_id: take_candidate_id(&mut next_candidate_id)?,
                }
            }
        };
        let learning_event =
            if !skip_learning && !is_correction && self.engine.learning_sink.is_some() {
                let token_path = self
                    .selection_history
                    .iter()
                    .flat_map(|step| step.token_path.iter().cloned())
                    .chain(trailing_tokens.iter().cloned())
                    .collect();
                let code = format!("{}{}", self.selected_code, self.input.as_string());
                Some(LearningEvent {
                    code,
                    text: canonical_text,
                    source: commit.source,
                    token_path,
                    selection_signals,
                    permanent: !self.selection_history.is_empty(),
                })
            } else {
                None
            };
        Ok(PreparedCommit {
            commit,
            next_candidate_id,
            learning_event,
        })
    }

    fn finish_commit(
        &mut self,
        mut prepared: PreparedCommit,
        suffix: &str,
    ) -> Result<HandleResult, YivacyError> {
        if prepared.commit.text.encode_utf16().count() + suffix.encode_utf16().count()
            > MAX_COMMIT_UTF16
        {
            return Err(YivacyError::new(ErrorCode::ResourceLimit));
        }
        prepared.commit.text.push_str(suffix);
        self.input.clear();
        self.selected_text.clear();
        self.selected_code.clear();
        self.selection_history.clear();
        self.input_changed();
        let result = self.publish(
            BatchTransition::Clear {
                next_candidate_id: Some(prepared.next_candidate_id),
                candidates_current: true,
                clear_analysis_cache: true,
            },
            Some(SnapshotStatus::Idle),
            Some(prepared.commit),
        );
        if let (Some(sink), Some(event)) = (
            self.engine.learning_sink.as_deref(),
            prepared.learning_event,
        ) {
            let _ = sink.record(event);
        }
        Ok(result)
    }

    /// Selects a candidate only when it is in the current selectable list.
    /// Partial selections stay in the composition; full-span selections commit.
    pub fn commit_candidate(&mut self, candidate_id: u32) -> Result<HandleResult, YivacyError> {
        self.commit_candidate_with_refresh(candidate_id, true, "")
    }

    /// Applies selection immediately and leaves suffix candidates for the query worker.
    pub fn select_candidate_deferred(
        &mut self,
        candidate_id: u32,
    ) -> Result<HandleResult, YivacyError> {
        self.select_candidate_deferred_with_suffix(candidate_id, "")
    }

    /// Adds mapped text only when this selection commits the complete input.
    pub(super) fn select_candidate_deferred_with_suffix(
        &mut self,
        candidate_id: u32,
        suffix: &str,
    ) -> Result<HandleResult, YivacyError> {
        self.commit_candidate_with_refresh(candidate_id, false, suffix)
    }

    fn commit_candidate_with_refresh(
        &mut self,
        candidate_id: u32,
        refresh: bool,
        commit_suffix: &str,
    ) -> Result<HandleResult, YivacyError> {
        self.ensure_owner_thread()?;
        if !self.candidates_current {
            return Err(YivacyError::new(ErrorCode::CandidateOutOfRange));
        }
        let candidate = self
            .snapshot
            .candidates
            .iter()
            .find(|candidate| candidate.id == candidate_id)
            .ok_or_else(|| YivacyError::new(ErrorCode::CandidateOutOfRange))?;
        let remaining_len = self.input.len();
        let consumed_len = usize::from(candidate.consumed_code_len);
        if consumed_len == 0 || consumed_len > remaining_len {
            return Err(YivacyError::new(ErrorCode::CandidateOutOfRange));
        }

        if consumed_len == remaining_len {
            let prepared = self.prepare_commit(
                CommitSelection::Candidate(candidate),
                &self.snapshot.candidates,
                &self.candidate_learning,
            )?;
            return self.finish_commit(prepared, commit_suffix);
        }

        let (candidate_metadata, selection_signal) = self.candidate_learning.selection_learning(
            &self.snapshot.candidates,
            candidate.id,
            remaining_len,
        )?;
        let mut draft_input = self.input.clone();
        let consumed_code = draft_input
            .consume_prefix(consumed_len)
            .ok_or_else(|| YivacyError::new(ErrorCode::CandidateOutOfRange))?;
        if self.selected_text.encode_utf16().count()
            + candidate.text.encode_utf16().count()
            + draft_input.as_string().encode_utf16().count()
            > MAX_PREEDIT_UTF16
        {
            return Err(YivacyError::new(ErrorCode::ResourceLimit));
        }
        let mut selected_text = self.selected_text.clone();
        selected_text.push_str(&candidate.text);
        let mut selected_code = self.selected_code.clone();
        selected_code.push_str(&consumed_code);
        let mut selection_history = self.selection_history.clone();
        selection_history.push(PartialSelection {
            canonical_text: candidate_metadata.canonical_text.clone(),
            rendered_text: candidate.text.clone(),
            code: consumed_code,
            source: candidate.source,
            candidate_id: candidate.id,
            token_path: candidate_metadata.token_path.clone(),
            learning_policy: candidate_metadata.learning_policy,
            selection_signal,
            is_correction: candidate.source == CandidateSource::Dictionary
                && candidate
                    .attributes
                    .contains(&CandidateAttribute::Correction),
        });
        let computation = if refresh {
            let input = self.candidate_input(draft_input.as_string(), &selection_history);
            Some(
                self.engine
                    .compute(&input, None)?
                    .ok_or_else(|| YivacyError::new(ErrorCode::Internal))?,
            )
        } else {
            None
        };
        self.set_composition(draft_input, selected_text, selected_code, selection_history);
        if let Some(result) = computation {
            return Ok(self.publish(
                BatchTransition::Replace(result),
                Some(SnapshotStatus::CandidateVisible),
                None,
            ));
        }
        Ok(self.publish(
            BatchTransition::Clear {
                next_candidate_id: None,
                candidates_current: false,
                clear_analysis_cache: false,
            },
            Some(SnapshotStatus::CandidateVisible),
            None,
        ))
    }

    fn ensure_owner_thread(&self) -> Result<(), YivacyError> {
        if thread::current().id() != self.owner_thread {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn candidate_metadata(
        &self,
        candidate_id: u32,
    ) -> Result<&CandidateMetadata, YivacyError> {
        self.candidate_learning
            .metadata(candidate_id)
            .ok_or_else(|| YivacyError::new(ErrorCode::Internal))
    }

    #[cfg(test)]
    pub(super) fn revision_for_test(&self) -> u64 {
        self.revision
    }

    #[cfg(test)]
    pub(super) fn has_refresh_cancellation_for_test(&self) -> bool {
        self.refresh_cancellation.is_some()
    }

    #[cfg(test)]
    pub(super) fn refresh_cancellation_ptr_eq_for_test(&self, token: &Arc<AtomicBool>) -> bool {
        self.refresh_cancellation
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, token))
    }

    #[cfg(test)]
    pub(super) fn input_for_test(&self) -> &InputBuffer {
        &self.input
    }

    #[cfg(test)]
    pub(super) fn selected_text_for_test(&self) -> &str {
        &self.selected_text
    }

    #[cfg(test)]
    pub(super) fn selected_code_for_test(&self) -> &str {
        &self.selected_code
    }

    #[cfg(test)]
    pub(super) fn selection_history_len_for_test(&self) -> usize {
        self.selection_history.len()
    }

    #[cfg(test)]
    pub(super) fn candidate_learning_for_test(&self) -> &CandidateLearning {
        &self.candidate_learning
    }

    #[cfg(test)]
    pub(super) fn candidate_learning_mut_for_test(&mut self) -> &mut CandidateLearning {
        &mut self.candidate_learning
    }

    #[cfg(test)]
    pub(super) fn analysis_cache_for_test(
        &self,
    ) -> Option<&Arc<yivacy_model::SegmentationAnalysis>> {
        self.analysis_cache.as_ref()
    }

    #[cfg(test)]
    pub(super) fn clear_analysis_cache_for_test(&mut self) {
        self.analysis_cache = None;
    }

    #[cfg(test)]
    pub(super) fn engine_for_test(&self) -> &Engine {
        &self.engine
    }
}
