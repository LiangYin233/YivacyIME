//! Thread-owned composition state, selection transitions, and foreground input edits.

mod commit;
mod context;
mod edit;
mod input;

use super::candidates::{
    CandidateComputation, CandidateInput, CandidateLearning, CandidateQuery, CandidateQueryResult,
};
#[cfg(feature = "benchmark-timings")]
use super::engine::CandidateStageTimings;
use super::engine::Engine;
pub use context::LeftContext;
use context::{CommittedContext, selected_token_context};
use edit::CandidateRefresh;
pub use edit::EditResult;
use input::InputBuffer;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::{Arc, Weak};
use std::thread;
use std::thread::ThreadId;
use yivacy_extensions::{ExtensionModeKind, TeardownPolicy};
use yivacy_types::{
    Action, Candidate, CandidateSource, CommitResult, ErrorCode, LearningToken, Snapshot,
    SnapshotStatus, YivacyError,
};

/// Explicit composition mode owned by [`Session`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum CompositionMode {
    #[default]
    Normal,
    ExtensionSelecting,
    ExtensionMode {
        kind: ExtensionModeKind,
    },
}

impl CompositionMode {
    fn is_extension(self) -> bool {
        !matches!(self, Self::Normal)
    }

    fn is_selecting(self) -> bool {
        matches!(self, Self::ExtensionSelecting)
    }
}

/// Per-session capabilities, in addition to the engine's configured features.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SessionCapabilities {
    /// Retain and use context across edits and commits.
    pub context: bool,
    /// Read and update the user learning store.
    pub learning: bool,
    /// Allow explicit next-word prediction requests.
    pub prediction: bool,
}

impl Default for SessionCapabilities {
    fn default() -> Self {
        Self {
            context: true,
            learning: true,
            prediction: true,
        }
    }
}

/// A single-thread-owned, deterministic input state machine.
pub struct Session {
    instance: u64,
    revision: u64,
    refresh_cancellation: Weak<AtomicBool>,
    engine: Engine,
    owner_thread: ThreadId,
    input: InputBuffer,
    selection_history: Vec<PartialSelection>,
    committed_gram_context: String,
    committed_reranker_context: String,
    host_context_authoritative: bool,
    capabilities: SessionCapabilities,
    last_committed_learning_word: Option<String>,
    candidate_learning: CandidateLearning,
    refresh_cache: Option<Arc<yivacy_model::RefreshCache>>,
    char_logits_cache: Arc<yivacy_lm::CharLogitsCache>,
    candidates_current: bool,
    mode: CompositionMode,
    #[cfg(feature = "benchmark-timings")]
    last_candidate_timings: CandidateStageTimings,
    snapshot: Arc<Snapshot>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.cancel_candidate_query();
    }
}

#[derive(Clone, Debug)]
struct PartialSelection {
    canonical_text: String,
    rendered_text: String,
    code: String,
    source: CandidateSource,
    candidate_id: u32,
    token_path: Vec<LearningToken>,
    learnable: bool,
    changed_default: bool,
    is_correction: bool,
}

fn collect_selected_text(selections: &[PartialSelection]) -> String {
    selections
        .iter()
        .map(|selection| selection.rendered_text.as_str())
        .collect()
}

fn collect_selected_code(selections: &[PartialSelection]) -> String {
    selections
        .iter()
        .map(|selection| selection.code.as_str())
        .collect()
}

fn selected_utf16_len(selections: &[PartialSelection]) -> usize {
    selections
        .iter()
        .map(|selection| selection.rendered_text.encode_utf16().count())
        .sum()
}

fn selected_code_char_len(selections: &[PartialSelection]) -> usize {
    selections
        .iter()
        .map(|selection| selection.code.chars().count())
        .sum()
}

fn preedit_and_cursor(selections: &[PartialSelection], input: &InputBuffer) -> (String, u32) {
    let mut preedit = collect_selected_text(selections);
    let selected_utf16 = u32::try_from(preedit.encode_utf16().count()).unwrap_or(u32::MAX);
    input.append_to(&mut preedit);
    (preedit, selected_utf16.saturating_add(input.cursor_utf16()))
}

fn make_snapshot(
    selections: &[PartialSelection],
    input: &InputBuffer,
    candidates: Vec<Candidate>,
    generation: u64,
    status: SnapshotStatus,
    committed: Option<CommitResult>,
) -> Snapshot {
    let (preedit, cursor_utf16) = preedit_and_cursor(selections, input);
    Snapshot {
        preedit,
        cursor_utf16,
        candidates,
        generation,
        status,
        committed,
    }
}

fn derive_status(
    input_empty: bool,
    selections_empty: bool,
    candidates_empty: bool,
) -> SnapshotStatus {
    if input_empty && selections_empty {
        SnapshotStatus::Idle
    } else if input_empty || candidates_empty {
        SnapshotStatus::Composing
    } else {
        SnapshotStatus::CandidateVisible
    }
}

struct ClearPublish {
    next_candidate_id: Option<u32>,
    candidates_current: bool,
    clear_refresh_cache: bool,
    status: Option<SnapshotStatus>,
    committed: Option<CommitResult>,
}

impl Session {
    pub(super) fn new(engine: Engine) -> Self {
        static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);
        Self {
            instance: NEXT_INSTANCE.fetch_add(1, AtomicOrdering::Relaxed),
            revision: 0,
            refresh_cancellation: Weak::new(),
            engine,
            owner_thread: thread::current().id(),
            input: InputBuffer::default(),
            selection_history: Vec::new(),
            committed_gram_context: String::new(),
            committed_reranker_context: String::new(),
            host_context_authoritative: false,
            capabilities: SessionCapabilities::default(),
            last_committed_learning_word: None,
            candidate_learning: CandidateLearning::new(1),
            refresh_cache: None,
            char_logits_cache: Arc::new(yivacy_lm::CharLogitsCache::new()),
            candidates_current: true,
            mode: CompositionMode::Normal,
            #[cfg(feature = "benchmark-timings")]
            last_candidate_timings: CandidateStageTimings::default(),
            snapshot: Arc::new(Snapshot {
                preedit: String::new(),
                cursor_utf16: 0,
                candidates: Vec::new(),
                generation: 0,
                status: SnapshotStatus::Idle,
                committed: None,
            }),
        }
    }

    /// Updates session capabilities without changing engine configuration or other
    /// sessions. Context and learning changes invalidate the old candidate batch,
    /// leaving the current composition available for a fresh query.
    ///
    /// # Errors
    /// Returns an error off the owner thread.
    pub fn set_capabilities(
        &mut self,
        capabilities: SessionCapabilities,
    ) -> Result<bool, YivacyError> {
        self.ensure_owner_thread()?;
        let old = self.capabilities;
        if old == capabilities {
            return Ok(false);
        }
        self.capabilities = capabilities;
        if old.context != capabilities.context {
            self.clear_committed_contexts();
            self.host_context_authoritative = false;
        }
        if old.learning != capabilities.learning {
            self.last_committed_learning_word = None;
            for selection in &mut self.selection_history {
                selection.learnable = false;
            }
        }
        if old.context != capabilities.context || old.learning != capabilities.learning {
            self.input_changed();
            self.publish_cleared(ClearPublish {
                next_candidate_id: None,
                candidates_current: !self.is_composing(),
                clear_refresh_cache: true,
                status: None,
                committed: None,
            });
        }
        Ok(true)
    }

    /// Predicts next words from an explicit prefix and the enabled sources.
    ///
    /// # Errors
    /// Returns an error off the owner thread or when normal prediction fails.
    pub fn predict_next(
        &self,
        text: &str,
        limit: usize,
    ) -> Result<Vec<crate::NextPrediction>, YivacyError> {
        self.ensure_owner_thread()?;
        if !self.capabilities.prediction {
            return Ok(Vec::new());
        }
        let reranker = self.engine.reranker_model.as_deref().map(|model| &**model);
        let learning = self
            .engine
            .learning_sink
            .as_deref()
            .filter(|_| self.capabilities.learning);
        if reranker.is_none() && learning.is_none() {
            return Err(YivacyError::new(ErrorCode::UnsupportedPack));
        }
        if limit == 0 {
            return Ok(Vec::new());
        }
        let snapshot = learning.and_then(|sink| sink.context_score_snapshot());
        yivacy_model::predict_next(reranker, snapshot.as_deref(), text, limit)
    }

    /// Whether the session has editable input or a locked selection.
    #[must_use]
    pub fn is_composing(&self) -> bool {
        !self.input.is_empty() || !self.selection_history.is_empty()
    }

    /// Whether an extension owns the current composition.
    #[must_use]
    pub fn is_extension(&self) -> bool {
        self.mode.is_extension()
    }

    /// Whether numeric input accepts decimal points and signs.
    #[must_use]
    pub fn is_num_extension_mode(&self) -> bool {
        matches!(
            self.mode,
            CompositionMode::ExtensionMode {
                kind: ExtensionModeKind::Num
            }
        )
    }

    /// First selectable candidate in the current batch.
    #[must_use]
    pub fn first_selectable_id(&self) -> Option<u32> {
        if !self.candidates_current {
            return None;
        }
        super::candidates::first_selectable_candidate(
            &self.snapshot.candidates,
            self.is_extension(),
        )
        .map(|c| c.id)
    }

    /// Whether the foreground composition needs a candidate query.
    #[must_use]
    pub fn composing_with_stale_candidates(&self) -> bool {
        self.is_composing() && !self.candidates_current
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
        selection_history: Vec<PartialSelection>,
        mode: CompositionMode,
    ) {
        self.input = input;
        self.selection_history = selection_history;
        self.mode = mode;
        self.input_changed();
    }

    fn input_changed(&mut self) {
        self.revision += 1;
        self.cancel_candidate_query();
    }

    /// A query and its completed result keep the token alive until consumed
    /// or discarded. The session itself must not keep dropped work pending.
    #[must_use]
    pub fn candidate_query_pending(&self) -> bool {
        self.refresh_cancellation
            .upgrade()
            .is_some_and(|token| !token.load(AtomicOrdering::Acquire))
    }

    pub fn cancel_candidate_query(&mut self) {
        if let Some(token) = std::mem::take(&mut self.refresh_cancellation).upgrade() {
            token.store(true, AtomicOrdering::Release);
            self.engine.terminate_cancellable_rerank_for(&token);
        }
    }

    /// Returns and clears the last refresh's phase timings.
    #[cfg(feature = "benchmark-timings")]
    pub fn take_candidate_stage_timings(&mut self) -> CandidateStageTimings {
        std::mem::take(&mut self.last_candidate_timings)
    }

    /// Returns the complete raw input code (locked segment codes followed by
    /// the remaining raw code buffer).
    #[must_use]
    pub fn raw_code(&self) -> String {
        let mut code = collect_selected_code(&self.selection_history);
        self.input.append_to(&mut code);
        code
    }

    /// Previews interruption without refreshing, committing or learning.
    /// A stale table cannot describe the remaining input.
    ///
    /// # Errors
    /// Returns an error off the owner thread.
    pub fn interrupt_preview(&self, first_candidate: bool) -> Result<String, YivacyError> {
        self.ensure_owner_thread()?;
        if self.teardown_policy() == TeardownPolicy::CancelComposition {
            return Ok(String::new());
        }
        if first_candidate
            && self.candidates_current
            && let Some(first) = self.snapshot.candidates.first()
        {
            let mut text = self.snapshot.preedit.clone();
            let start = self.locked_text_utf8_bytes();
            let end = text[start..]
                .char_indices()
                .nth(usize::from(first.consumed_code_len))
                .map_or(text.len(), |(offset, _)| start + offset);
            text.replace_range(start..end, &first.text);
            return Ok(text);
        }
        Ok(self.raw_code())
    }

    /// Returns the UTF-8 byte length of the locked candidate text prefix at the
    /// start of `snapshot().preedit`.
    #[must_use]
    pub fn locked_text_utf8_bytes(&self) -> usize {
        self.selection_history
            .iter()
            .map(|selection| selection.rendered_text.len())
            .sum()
    }

    /// Moves the raw-code cursor to the Unicode scalar boundary at or before
    /// `utf8_byte_offset` inside `snapshot().preedit`, clamped to the active
    /// raw-code suffix `[locked_text_utf8_bytes(), preedit.len()]`.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if called off the session owner thread.
    pub fn set_cursor_utf8_bytes(
        &mut self,
        utf8_byte_offset: usize,
    ) -> Result<EditResult, YivacyError> {
        self.ensure_owner_thread()?;
        let suffix_offset = utf8_byte_offset.saturating_sub(self.locked_text_utf8_bytes());
        self.set_input_cursor(self.input.scalar_index_for_utf8_bytes(suffix_offset))
    }

    /// Move to a Unicode scalar offset in the displayed preedit. Positions
    /// within locked text resolve to the start of the editable suffix.
    ///
    /// # Errors
    /// Returns an error off the session owner thread.
    pub fn set_cursor_chars(&mut self, offset: usize) -> Result<EditResult, YivacyError> {
        self.ensure_owner_thread()?;
        let locked = self.snapshot.preedit[..self.locked_text_utf8_bytes()]
            .chars()
            .count();
        self.set_input_cursor(offset.saturating_sub(locked).min(self.input.len()))
    }

    fn set_input_cursor(&mut self, target: usize) -> Result<EditResult, YivacyError> {
        let target =
            i32::try_from(target).map_err(|_| YivacyError::new(ErrorCode::ResourceLimit))?;
        let cursor = i32::try_from(self.input.cursor())
            .map_err(|_| YivacyError::new(ErrorCode::ResourceLimit))?;
        self.edit(Action::MoveCursor {
            delta: target - cursor,
        })
    }

    /// Returns the current immutable snapshot.
    #[must_use]
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// Returns the resolved token path for `candidate_id`, if available.
    #[must_use]
    pub fn candidate_token_path(&self, candidate_id: u32) -> Option<&[LearningToken]> {
        self.candidate_learning
            .metadata(candidate_id)
            .map(|metadata| metadata.token_path.as_slice())
    }

    /// Returns the current input revision counter.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Returns whether the candidate list belongs to the current input.
    #[must_use]
    pub fn candidates_current(&self) -> bool {
        self.candidates_current
    }

    /// Publishes a computed candidate batch and replaces candidate/cache state.
    fn publish_computation(
        &mut self,
        computation: CandidateComputation,
        status: Option<SnapshotStatus>,
    ) -> EditResult {
        let status = status.unwrap_or_else(|| {
            derive_status(
                self.input.is_empty(),
                self.selection_history.is_empty(),
                computation.candidates.is_empty(),
            )
        });
        #[cfg(feature = "benchmark-timings")]
        {
            self.last_candidate_timings = computation.timings;
        }
        self.candidate_learning = computation.learning;
        self.refresh_cache = computation.refresh_cache;
        self.candidates_current = true;
        let generation = self.snapshot.generation.wrapping_add(1);
        let snapshot = Arc::new(yivacy_model::measure_stage!(
            &mut self.last_candidate_timings,
            snapshot_ns,
            {
                make_snapshot(
                    &self.selection_history,
                    &self.input,
                    computation.candidates,
                    generation,
                    status,
                    None,
                )
            }
        ));
        self.snapshot = Arc::clone(&snapshot);
        EditResult::changed(snapshot)
    }

    fn publish_cleared(&mut self, options: ClearPublish) -> Arc<Snapshot> {
        match options.next_candidate_id {
            Some(next_id) => self.candidate_learning = CandidateLearning::new(next_id),
            None => self.candidate_learning.clear(),
        }
        if options.clear_refresh_cache {
            self.refresh_cache = None;
        }
        self.candidates_current = options.candidates_current;
        let generation = self.snapshot.generation.wrapping_add(1);
        let status = options.status.unwrap_or_else(|| {
            derive_status(
                self.input.is_empty(),
                self.selection_history.is_empty(),
                true,
            )
        });
        let snapshot = Arc::new(make_snapshot(
            &self.selection_history,
            &self.input,
            Vec::new(),
            generation,
            status,
            options.committed,
        ));
        self.snapshot = Arc::clone(&snapshot);
        snapshot
    }

    fn publish_retained(&mut self, clear_refresh_cache: bool) -> Arc<Snapshot> {
        if clear_refresh_cache {
            self.refresh_cache = None;
        }
        self.candidates_current = false;
        let (preedit, cursor_utf16) = preedit_and_cursor(&self.selection_history, &self.input);
        let status = derive_status(
            self.input.is_empty(),
            self.selection_history.is_empty(),
            self.snapshot.candidates.is_empty(),
        );
        let snapshot = Arc::make_mut(&mut self.snapshot);
        snapshot.preedit = preedit;
        snapshot.cursor_utf16 = cursor_utf16;
        snapshot.status = status;
        snapshot.committed = None;
        Arc::clone(&self.snapshot)
    }

    /// Shares the latest snapshot without copying candidate rows.
    #[must_use]
    pub fn shared_snapshot(&self) -> Arc<Snapshot> {
        Arc::clone(&self.snapshot)
    }

    fn candidate_input(
        &self,
        code: String,
        selection_history: &[PartialSelection],
    ) -> CandidateInput {
        CandidateInput {
            user_learning: self.capabilities.learning,
            code,
            context: if self.capabilities.context {
                selected_token_context(selection_history)
            } else {
                Vec::new()
            },
            octagram_context: if self.engine.octagram_model.is_some() {
                self.gram_context().to_owned()
            } else {
                String::new()
            },
            user_context_word: self
                .engine
                .parameters
                .learning
                .enabled
                .then(|| self.last_committed_learning_word.clone())
                .flatten(),
            reranker_context: {
                use yivacy_lm::TextScoringContext::{Host, Session as Portable};
                let text = self.reranker_context(selection_history);
                // Disabling context also disables retaining scores in the shared cache.
                if !self.capabilities.context
                    || (self.host_context_authoritative
                        && !self.committed_reranker_context.is_empty())
                {
                    Host(text)
                } else {
                    Portable(text)
                }
            },
            prior_utf16_len: selected_utf16_len(selection_history),
            refresh_cache: self.refresh_cache.clone(),
            char_logits_cache: Arc::clone(&self.char_logits_cache),
            next_candidate_id: self.candidate_learning.next_id(),
            allow_extension: selection_history.is_empty(),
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
        self.cancel_candidate_query();
        self.refresh_cancellation = Arc::downgrade(&cancellation);
        Ok(CandidateQuery::new(
            self.engine.clone(),
            self.candidate_input(self.input.as_string(), &self.selection_history),
            self.instance,
            self.revision,
            cancellation,
        ))
    }

    /// Starts background work only when the composition needs a query and none
    /// is already pending.
    ///
    /// # Errors
    /// Returns an error off the session owner thread.
    pub fn prepare_pending_query(&mut self) -> Result<Option<CandidateQuery>, YivacyError> {
        self.ensure_owner_thread()?;
        if self.composing_with_stale_candidates() && !self.candidate_query_pending() {
            return self
                .prepare_candidate_query(Arc::new(AtomicBool::new(false)))
                .map(Some);
        }
        Ok(None)
    }

    /// Publishes a completed candidate query if its cancellation token and revision still match.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if called off the session owner thread.
    pub fn apply_candidate_query(
        &mut self,
        result: CandidateQueryResult,
    ) -> Result<Option<EditResult>, YivacyError> {
        self.ensure_owner_thread()?;
        if result.cancellation.load(AtomicOrdering::Acquire)
            || !self
                .refresh_cancellation
                .ptr_eq(&Arc::downgrade(&result.cancellation))
            || result.instance != self.instance
            || result.revision != self.revision
        {
            return Ok(None);
        }
        self.refresh_cancellation = Weak::new();
        Ok(Some(self.publish_computation(result.computation, None)))
    }

    /// Applies one action to the current session state.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if called off the session owner thread or if the
    /// action fails validation, preedit/commit bounds, or candidate computation.
    pub fn handle(&mut self, action: Action) -> Result<EditResult, YivacyError> {
        self.ensure_owner_thread()?;
        match action {
            Action::Commit => {
                if self.mode.is_extension()
                    && (!self.candidates_current || self.snapshot.candidates.is_empty())
                {
                    return Ok(EditResult::new(self.shared_snapshot(), false));
                }
                if !self.candidates_current {
                    return Err(YivacyError::new(ErrorCode::CandidateOutOfRange));
                }
                self.commit_default_candidate("")
            }
            Action::CommitText(text) => self.commit_literal_text(text, ""),
            other => self.apply_composition_edit(other, CandidateRefresh::Immediate),
        }
    }

    /// Applies a foreground composition edit while retaining the previous candidate list.
    /// Candidate ranking and segmentation are deferred until [`Session::refresh_candidates`].
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if `action` is not a composition edit, if called
    /// off the owner thread, or if input/preedit limits are exceeded.
    pub fn edit(&mut self, action: Action) -> Result<EditResult, YivacyError> {
        self.ensure_owner_thread()?;
        if !matches!(
            action,
            Action::InsertChar(_)
                | Action::InsertText(_)
                | Action::Backspace
                | Action::Delete
                | Action::MoveCursor { .. }
        ) {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        self.apply_composition_edit(action, CandidateRefresh::Deferred)
    }

    fn compute_candidates_for(
        &self,
        code: String,
        selection_history: &[PartialSelection],
    ) -> Result<CandidateComputation, YivacyError> {
        self.compute_candidate_input(self.candidate_input(code, selection_history))
    }

    fn compute_candidate_input(
        &self,
        input: CandidateInput,
    ) -> Result<CandidateComputation, YivacyError> {
        self.engine
            .compute(&input, None)?
            .ok_or_else(|| YivacyError::new(ErrorCode::Internal))
    }

    /// Executes one synchronous candidate computation on the owner thread.
    fn compute_candidates_sync(&mut self) -> Result<CandidateComputation, YivacyError> {
        self.cancel_candidate_query();
        self.compute_candidates_for(self.input.as_string(), &self.selection_history)
    }

    /// Recomputes the candidate list for the current input.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if called off the session owner thread or if
    /// synchronous candidate computation fails.
    pub fn refresh_candidates(&mut self) -> Result<EditResult, YivacyError> {
        self.ensure_owner_thread()?;
        let computation = self.compute_candidates_sync()?;
        Ok(self.publish_computation(computation, None))
    }

    /// Synchronously resolves a stale candidate batch, returning whether it changed.
    ///
    /// # Errors
    /// Returns an error off the owner thread or on computation failure.
    pub fn refresh_if_stale(&mut self) -> Result<bool, YivacyError> {
        self.ensure_owner_thread()?;
        if self.composing_with_stale_candidates() {
            let _ = self.refresh_candidates()?;
            return Ok(true);
        }
        Ok(false)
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
    ) -> Result<Option<Arc<Snapshot>>, YivacyError> {
        self.ensure_owner_thread()?;
        #[cfg(feature = "benchmark-timings")]
        {
            self.last_candidate_timings = CandidateStageTimings::default();
        }
        let input = self.candidate_input(self.input.as_string(), &self.selection_history);
        let Some(result) = self.engine.compute(&input, Some(cancellation))? else {
            return Ok(None);
        };
        Ok(Some(self.publish_computation(result, None).snapshot))
    }

    /// Checks the calling thread before borrowing session-owned data.
    ///
    /// # Errors
    /// Returns an error on a different thread.
    pub fn ensure_owner_thread(&self) -> Result<(), YivacyError> {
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
