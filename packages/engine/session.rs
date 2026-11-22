//! Thread-owned composition state, selection transitions, and foreground input edits.

mod commit;
mod input;
mod key_execution;

use super::candidates::{
    CandidateComputation, CandidateInput, CandidateLearning, CandidateQuery, CandidateQueryResult,
    LearningPolicy,
};
#[cfg(feature = "benchmark-timings")]
use super::engine::CandidateStageTimings;
use super::engine::Engine;
use super::key_routing::KeyRouteState;
use input::InputBuffer;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::thread;
use std::thread::ThreadId;
use yivacy_extensions::TeardownPolicy;
use yivacy_types::{
    Action, Candidate, CandidateSource, CommitResult, ErrorCode, HandleResult,
    KeyMapping as ConfigKeyMapping, KeyStroke, LearningSelectionSignal, LearningToken, Segment,
    Snapshot, SnapshotStatus, YivacyError, MAX_PREEDIT_UTF16,
};

/// Explicit composition mode owned by [`Session`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum CompositionMode {
    #[default]
    Normal,
    Extension {
        query_start: usize,
    },
}

impl CompositionMode {
    fn is_extension(self) -> bool {
        matches!(self, Self::Extension { .. })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CandidateRefresh {
    Immediate,
    Deferred,
}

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
    committed_gram_context: String,
    candidate_learning: CandidateLearning,
    analysis_cache: Option<Arc<yivacy_model::SegmentationAnalysis>>,
    candidates_current: bool,
    mode: CompositionMode,
    #[cfg(feature = "benchmark-timings")]
    last_candidate_timings: CandidateStageTimings,
    key_state: KeyRouteState,
    snapshot: Snapshot,
}

/// Result of a foreground composition edit without candidate recomputation.
#[must_use]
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

enum BatchTransition {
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

enum TransitionCandidates {
    Computed(Box<CandidateComputation>),
    Batch(BatchTransition),
}

enum ExtensionActionStep {
    Unchanged,
    Apply {
        action: Action,
        exits_extension_mode: bool,
    },
}

struct CompositionDraft {
    input: InputBuffer,
    selected_text: String,
    selected_code: String,
    selection_history: Vec<PartialSelection>,
}

struct TransitionContext<'a> {
    raw_input: &'a str,
    code: String,
    refresh: CandidateRefresh,
    cursor_only: bool,
    exits_extension_mode: bool,
    clear_analysis_cache: bool,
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
            committed_gram_context: String::new(),
            candidate_learning: CandidateLearning::new(1),
            analysis_cache: None,
            candidates_current: true,
            mode: CompositionMode::Normal,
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

    fn is_composing(&self) -> bool {
        !self.input.is_empty() || !self.selected_text.is_empty()
    }

    /// Returns whether the current ordinary input is an eligible extension trigger.
    fn can_enter_extension_mode(&self) -> bool {
        !self.mode.is_extension()
            && self.selected_text.is_empty()
            && self.selected_code.is_empty()
            && self.selection_history.is_empty()
            && self.input.cursor() == self.input.len()
            && self
                .engine
                .extension_resources
                .contains_mode_command(&self.input.as_string())
    }

    /// Appends the mode separator once and invalidates the old ordinary query.
    fn enter_extension_mode(&mut self) -> Result<HandleResult, YivacyError> {
        self.ensure_owner_thread()?;
        if !self.can_enter_extension_mode() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        self.input.apply(&Action::Key(KeyStroke::text('\\')))?;
        let query_start = self.input.len();
        self.mode = CompositionMode::Extension { query_start };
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

    /// Returns the teardown policy matching the current composition mode.
    #[must_use]
    pub fn teardown_policy(&self) -> TeardownPolicy {
        if self.mode.is_extension() {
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
        mode: CompositionMode,
    ) {
        self.input = input;
        self.selected_text = selected_text;
        self.selected_code = selected_code;
        self.selection_history = selection_history;
        self.mode = mode;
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
    #[must_use]
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// Returns whether the candidate list belongs to the current input.
    #[must_use]
    pub fn candidates_current(&self) -> bool {
        self.candidates_current
    }

    /// Publishes a computed candidate batch and replaces candidate/cache state.
    fn publish_computation(
        &mut self,
        CandidateComputation {
            batch,
            analysis_cache,
        }: CandidateComputation,
        status: Option<SnapshotStatus>,
    ) -> HandleResult {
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
        let snapshot =
            yivacy_rules::measure_stage!(&mut self.last_candidate_timings, snapshot_ns, {
                make_snapshot(
                    &self.selected_text,
                    &self.input,
                    batch.segments,
                    batch.candidates,
                    status,
                    None,
                )
            });
        self.finish_publish(snapshot, None)
    }

    /// Updates batch/cache state and publishes `self.snapshot`.
    fn publish(
        &mut self,
        batch: BatchTransition,
        status: Option<SnapshotStatus>,
        committed: Option<CommitResult>,
    ) -> HandleResult {
        let (segments, candidates, candidates_current, clear_analysis_cache) = match batch {
            BatchTransition::Retain {
                segments,
                candidates,
                candidates_current,
                clear_analysis_cache,
            } => (
                segments,
                candidates,
                candidates_current,
                clear_analysis_cache,
            ),
            BatchTransition::Clear {
                next_candidate_id,
                candidates_current,
                clear_analysis_cache,
            } => {
                match next_candidate_id {
                    Some(next_id) => self.candidate_learning = CandidateLearning::new(next_id),
                    None => self.candidate_learning.clear(),
                }
                (
                    Vec::new(),
                    Vec::new(),
                    candidates_current,
                    clear_analysis_cache,
                )
            }
        };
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
        let snapshot = make_snapshot(
            &self.selected_text,
            &self.input,
            segments,
            candidates,
            status,
            committed.clone(),
        );
        self.finish_publish(snapshot, committed)
    }

    fn finish_publish(
        &mut self,
        snapshot: Snapshot,
        committed: Option<CommitResult>,
    ) -> HandleResult {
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

    pub(super) fn gram_context(&self) -> &str {
        &self.committed_gram_context
    }

    pub(super) fn clear_committed_gram_context(&mut self) {
        self.committed_gram_context.clear();
    }

    pub(super) fn record_committed_gram_context(
        &mut self,
        source: CandidateSource,
        canonical_text: &str,
        suffix: &str,
    ) {
        if !self.engine.parameters.octagram.context_enabled
            || matches!(
                source,
                CandidateSource::Fallback | CandidateSource::Generated
            )
        {
            self.committed_gram_context.clear();
            return;
        }
        self.push_gram_context_text(canonical_text);
        self.push_gram_context_text(suffix);
    }

    fn push_gram_context_text(&mut self, text: &str) {
        let tail = match text.char_indices().rfind(|(_, ch)| !ch.is_alphanumeric()) {
            Some((idx, ch)) => {
                self.committed_gram_context.clear();
                &text[idx + ch.len_utf8()..]
            }
            None => text,
        };
        if tail.is_empty() {
            return;
        }
        self.committed_gram_context.push_str(tail);
        if let Some((start_byte, _)) = self
            .committed_gram_context
            .char_indices()
            .rev()
            .nth(yivacy_model::OCTAGRAM_CONTEXT_CHARS - 1)
        {
            if start_byte > 0 {
                self.committed_gram_context.drain(..start_byte);
            }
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
            octagram_context: self.gram_context().to_owned(),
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

    /// Captures the current revision into a cancellable candidate query.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if called off the session owner thread.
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

    /// Publishes a completed candidate query if its cancellation token and revision still match.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if called off the session owner thread.
    pub fn apply_candidate_query(
        &mut self,
        result: CandidateQueryResult,
    ) -> Result<Option<HandleResult>, YivacyError> {
        self.ensure_owner_thread()?;
        let Some(computation) = self.accept_candidate_query(result) else {
            return Ok(None);
        };
        Ok(Some(self.publish_computation(computation, None)))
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
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if called off the session owner thread or if the
    /// action fails validation, preedit/commit bounds, or candidate computation.
    pub fn handle(&mut self, action: Action) -> Result<HandleResult, YivacyError> {
        let (result, _) = self.handle_with_candidate(action, CandidateRefresh::Immediate, "")?;
        Ok(result)
    }

    /// Commits the composition and mapped text in one bounded state transition.
    fn commit_with_suffix(&mut self, suffix: &str) -> Result<HandleResult, YivacyError> {
        let (result, _) =
            self.handle_with_candidate(Action::Commit, CandidateRefresh::Immediate, suffix)?;
        Ok(result)
    }

    /// Applies a composition edit while retaining the previous candidate list.
    /// Candidate ranking and segmentation are deferred until
    /// [`Session::refresh_candidates`].
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if `action` is not a composition edit, if called
    /// off the owner thread, or if input/preedit limits are exceeded.
    pub fn edit(&mut self, action: Action) -> Result<HandleResult, YivacyError> {
        let (result, _) = self.edit_internal(action)?;
        Ok(result)
    }

    /// Applies a foreground edit and reports whether the published candidates changed.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if `action` is not a composition edit, if called
    /// off the owner thread, or if input/preedit limits are exceeded.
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
        self.handle_with_candidate(action, CandidateRefresh::Deferred, "")
    }

    /// Executes one synchronous, single-revision candidate query on the owner thread.
    pub(super) fn run_sync_candidate_query(
        &mut self,
    ) -> Result<Option<CandidateComputation>, YivacyError> {
        let query = self.prepare_candidate_query(Arc::new(AtomicBool::new(false)))?;
        let Some(result) = query.run()? else {
            return Ok(None);
        };
        Ok(self.accept_candidate_query(result))
    }

    /// Recomputes the candidate list for the current input.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if called off the session owner thread or if
    /// synchronous candidate computation fails.
    pub fn refresh_candidates(&mut self) -> Result<HandleResult, YivacyError> {
        let computation = self
            .run_sync_candidate_query()?
            .ok_or_else(|| YivacyError::new(ErrorCode::Internal))?;
        Ok(self.publish_computation(computation, None))
    }

    /// Recomputes candidates and leaves the session unchanged if cancelled.
    ///
    /// Cancellation is checked during segmentation, ranking, and correction.
    /// A cancelled refresh never publishes its partial candidates or consumes
    /// candidate identifiers.
    #[cfg(test)]
    fn refresh_candidates_cancellable(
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
        Ok(Some(self.publish_computation(result, None)))
    }

    /// Applies a candidate commit as one state transition.
    fn handle_with_candidate(
        &mut self,
        action: Action,
        refresh: CandidateRefresh,
        commit_suffix: &str,
    ) -> Result<(HandleResult, bool), YivacyError> {
        self.ensure_owner_thread()?;
        let previous_mode = self.mode;
        let was_extension = previous_mode.is_extension();
        match action {
            Action::Commit => {
                if was_extension
                    && (!self.candidates_current || self.snapshot.candidates.is_empty())
                {
                    return Ok((self.unchanged(), false));
                }
                if !self.candidates_current {
                    return Err(YivacyError::new(ErrorCode::CandidateOutOfRange));
                }
                return self
                    .commit_default_candidate(previous_mode, commit_suffix)
                    .map(|result| (result, true));
            }
            Action::CommitText(text) => {
                return self
                    .commit_literal_text(text, commit_suffix)
                    .map(|result| (result, true));
            }
            _ => {}
        }

        let raw_input = self.input.as_string();
        let (action, exits_extension_mode) = match self.normalize_extension_action(action)? {
            ExtensionActionStep::Unchanged => return Ok((self.unchanged(), false)),
            ExtensionActionStep::Apply {
                action,
                exits_extension_mode,
            } => (action, exits_extension_mode),
        };
        let cursor_only = matches!(&action, Action::MoveCursor { .. });
        let resets_session = matches!(&action, Action::Reset);
        let draft = self.build_composition_draft(action)?;
        let code = draft.input.as_string();
        let next_mode =
            self.resolve_next_mode(&code, &raw_input, cursor_only, exits_extension_mode);
        let is_extension = next_mode.is_extension();
        let clear_analysis_cache = exits_extension_mode
            || (refresh == CandidateRefresh::Immediate && (code.is_empty() || is_extension));
        let transition = self.plan_transition_candidates(
            &draft,
            TransitionContext {
                raw_input: &raw_input,
                code,
                refresh,
                cursor_only,
                exits_extension_mode,
                clear_analysis_cache,
            },
        )?;
        self.set_composition(
            draft.input,
            draft.selected_text,
            draft.selected_code,
            draft.selection_history,
            next_mode,
        );
        if resets_session {
            self.clear_committed_gram_context();
        }
        match transition {
            TransitionCandidates::Computed(result) => {
                Ok((self.publish_computation(*result, None), true))
            }
            TransitionCandidates::Batch(batch) => {
                let result = self.publish(batch, None, None);
                let candidates_changed =
                    result.snapshot.preedit.is_empty() || was_extension != is_extension;
                Ok((result, candidates_changed))
            }
        }
    }

    fn resolve_next_mode(
        &self,
        code: &str,
        raw_input: &str,
        cursor_only: bool,
        exits_extension_mode: bool,
    ) -> CompositionMode {
        if exits_extension_mode || code.is_empty() {
            CompositionMode::Normal
        } else if cursor_only || code == raw_input {
            self.mode
        } else {
            self.engine
                .resolve_mode(code)
                .map_or(CompositionMode::Normal, |resolved| {
                    CompositionMode::Extension {
                        query_start: resolved.command.chars().count() + 1,
                    }
                })
        }
    }

    fn plan_transition_candidates(
        &self,
        draft: &CompositionDraft,
        ctx: TransitionContext<'_>,
    ) -> Result<TransitionCandidates, YivacyError> {
        let composing = !ctx.code.is_empty() || !draft.selected_text.is_empty();
        let clear_batch = |candidates_current| {
            TransitionCandidates::Batch(BatchTransition::Clear {
                next_candidate_id: None,
                candidates_current,
                clear_analysis_cache: ctx.clear_analysis_cache,
            })
        };
        if ctx.exits_extension_mode {
            return Ok(clear_batch(false));
        }
        if !composing || ctx.code.is_empty() {
            return Ok(clear_batch(true));
        }
        if ctx.cursor_only
            || (ctx.refresh == CandidateRefresh::Immediate
                && ctx.code == ctx.raw_input
                && draft.selected_text == self.selected_text
                && self.candidates_current)
        {
            return Ok(TransitionCandidates::Batch(BatchTransition::Retain {
                segments: self.snapshot.segments.clone(),
                candidates: self.snapshot.candidates.clone(),
                candidates_current: self.candidates_current,
                clear_analysis_cache: ctx.clear_analysis_cache,
            }));
        }
        if ctx.refresh == CandidateRefresh::Deferred {
            // Edits arrive on the foreground key path. Keep that path bounded:
            // both segmentation and candidate ranking run once the input has
            // settled in `refresh_candidates`.
            return Ok(TransitionCandidates::Batch(BatchTransition::Retain {
                segments: Vec::new(),
                candidates: self.snapshot.candidates.clone(),
                candidates_current: false,
                clear_analysis_cache: ctx.clear_analysis_cache,
            }));
        }
        let input = self.candidate_input(ctx.code, &draft.selection_history);
        let computed = self
            .engine
            .compute(&input, None)?
            .ok_or_else(|| YivacyError::new(ErrorCode::Internal))?;
        Ok(TransitionCandidates::Computed(Box::new(computed)))
    }

    fn normalize_extension_action(
        &self,
        mut action: Action,
    ) -> Result<ExtensionActionStep, YivacyError> {
        let mut exits_extension_mode = false;
        if let CompositionMode::Extension { query_start } = self.mode {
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
                Action::Backspace if self.input.len() == query_start => {
                    if self.input.cursor() != query_start {
                        return Err(YivacyError::new(ErrorCode::InvalidInput));
                    }
                    exits_extension_mode = true;
                }
                Action::Backspace if self.input.cursor() <= query_start => {
                    return Ok(ExtensionActionStep::Unchanged);
                }
                Action::Delete if self.input.cursor() < query_start => {
                    action = Action::MoveCursor {
                        delta: query_start as i32 - self.input.cursor() as i32,
                    };
                }
                _ => {}
            }
        }
        Ok(ExtensionActionStep::Apply {
            action,
            exits_extension_mode,
        })
    }

    fn build_composition_draft(&self, action: Action) -> Result<CompositionDraft, YivacyError> {
        let mut input = self.input.clone();
        let mut selected_text = self.selected_text.clone();
        let mut selected_code = self.selected_code.clone();
        let mut selection_history = self.selection_history.clone();

        match action {
            Action::Key(_) | Action::InsertText(_) | Action::Delete | Action::MoveCursor { .. } => {
                input.apply(&action)?;
            }
            Action::Backspace if input.cursor() == 0 => {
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
                        input.prepend(&selection.code)?;
                    }
                } else {
                    input.apply(&Action::Backspace)?;
                }
            }
            Action::Backspace => {
                input.apply(&Action::Backspace)?;
            }
            Action::Cancel | Action::Reset => {
                input.clear();
                selected_text.clear();
                selected_code.clear();
                selection_history.clear();
            }
            Action::Commit | Action::CommitText(_) => unreachable!("handled above"),
        }

        // Count the locked pinyin prefix with the remaining raw code.
        if input.len().saturating_add(selected_code.chars().count())
            > self.engine.parameters.pinyin.max_code_length
        {
            return Err(YivacyError::new(ErrorCode::InputTooLong));
        }
        let preedit_utf16 = selected_text.encode_utf16().count() + input.utf16_len();
        if preedit_utf16 > MAX_PREEDIT_UTF16 {
            return Err(YivacyError::new(ErrorCode::ResourceLimit));
        }

        Ok(CompositionDraft {
            input,
            selected_text,
            selected_code,
            selection_history,
        })
    }

    fn ensure_owner_thread(&self) -> Result<(), YivacyError> {
        if thread::current().id() != self.owner_thread {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(session);
}
