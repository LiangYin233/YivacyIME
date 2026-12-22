//! Thread-owned composition state, selection transitions, and foreground input edits.

mod commit;
mod input;
mod key_routing;

use super::candidates::{
    CandidateComputation, CandidateInput, CandidateLearning, CandidateQuery, CandidateQueryResult,
};
#[cfg(feature = "benchmark-timings")]
use super::engine::CandidateStageTimings;
use super::engine::Engine;
use input::InputBuffer;
use key_routing::KeyRouteState;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::thread;
use std::thread::ThreadId;
use yivacy_extensions::{ExtensionModeKind, ExtensionTrigger, TeardownPolicy};
use yivacy_types::{
    Action, Candidate, CandidateSource, CommitResult, ErrorCode, KeyMapping as ConfigKeyMapping,
    LearningSelectionSignal, LearningToken, MAX_PREEDIT_UTF16, Snapshot, SnapshotStatus,
    YivacyError,
};

/// Explicit composition mode owned by [`Session`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum CompositionMode {
    #[default]
    Normal,
    ExtensionSelecting {
        selector_start: usize,
    },
    ExtensionMode {
        kind: ExtensionModeKind,
        query_start: usize,
    },
}

impl CompositionMode {
    fn is_extension(self) -> bool {
        !matches!(self, Self::Normal)
    }

    fn is_selecting(self) -> bool {
        matches!(self, Self::ExtensionSelecting { .. })
    }

    fn boundary(self) -> Option<usize> {
        match self {
            Self::Normal => None,
            Self::ExtensionSelecting { selector_start } => Some(selector_start),
            Self::ExtensionMode { query_start, .. } => Some(query_start),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CandidateRefresh {
    Immediate,
    Deferred,
}

/// Text immediately before the caret, with its source and lifetime.
pub enum LeftContext<'a> {
    /// Portable callers supply context as part of the session's rolling history.
    Provided(&'a str),
    /// The host supplies the authoritative prefix for this composition, even if empty.
    Host(&'a str),
}

/// A single-thread-owned, deterministic input state machine.
pub struct Session {
    instance: u64,
    revision: u64,
    refresh_cancellation: Option<Arc<AtomicBool>>,
    engine: Engine,
    owner_thread: ThreadId,
    input: InputBuffer,
    selection_history: Vec<PartialSelection>,
    committed_gram_context: String,
    committed_reranker_context: String,
    host_context_authoritative: bool,
    last_committed_learning_word: Option<String>,
    candidate_learning: CandidateLearning,
    refresh_cache: Option<Arc<yivacy_model::RefreshCache>>,
    char_logits_cache: Arc<yivacy_lm::CharLogitsCache>,
    candidates_current: bool,
    mode: CompositionMode,
    #[cfg(feature = "benchmark-timings")]
    last_candidate_timings: CandidateStageTimings,
    key_state: KeyRouteState,
    snapshot: Arc<Snapshot>,
}

/// Result of a foreground composition edit without candidate recomputation.
#[must_use]
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditResult {
    pub snapshot: Arc<Snapshot>,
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
    learnable: bool,
    selection_signal: LearningSelectionSignal,
    is_correction: bool,
}

/// Whether `ch` ends a sentence for reranker-context purposes.
fn is_reranker_context_break(ch: char) -> bool {
    matches!(ch, '。' | '！' | '？' | '!' | '?' | '\n')
}

/// Whether `ch` ends an Octagram context word.
fn is_gram_context_break(ch: char) -> bool {
    !ch.is_alphanumeric()
}

#[derive(Clone, Copy)]
pub(super) enum CommittedContext {
    Gram,
    Reranker,
}

/// Keeps at most `max_chars` trailing characters in `text`.
fn truncate_trailing_chars(text: &mut String, max_chars: usize) {
    if let Some((start_byte, _)) = text.char_indices().rev().nth(max_chars - 1)
        && start_byte > 0
    {
        text.drain(..start_byte);
    }
}

/// Appends `text` onto a rolling context buffer, clearing everything before the
/// last break character and retaining at most `max_chars` trailing characters.
fn push_context_text(
    buffer: &mut String,
    text: &str,
    max_chars: usize,
    is_break: impl Fn(char) -> bool,
) {
    let tail = match text.char_indices().rfind(|(_, ch)| is_break(*ch)) {
        Some((idx, ch)) => {
            buffer.clear();
            &text[idx + ch.len_utf8()..]
        }
        None => text,
    };
    if tail.is_empty() {
        return;
    }
    buffer.push_str(tail);
    truncate_trailing_chars(buffer, max_chars);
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
    preedit.push_str(&input.as_string());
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

fn selected_token_context(selections: &[PartialSelection]) -> Vec<LearningToken> {
    let mut context = Vec::with_capacity(yivacy_lm::OCTAGRAM_CONTEXT_CHARS);
    for selection in selections.iter().rev() {
        for token in selection.token_path.iter().rev() {
            context.push(token.clone());
            if context.len() == yivacy_lm::OCTAGRAM_CONTEXT_CHARS {
                context.reverse();
                return context;
            }
        }
    }
    context.reverse();
    context
}

struct ClearPublish {
    next_candidate_id: Option<u32>,
    candidates_current: bool,
    clear_refresh_cache: bool,
    status: Option<SnapshotStatus>,
    committed: Option<CommitResult>,
}

impl Session {
    pub(super) fn new(engine: Engine, key_mappings: Vec<ConfigKeyMapping>) -> Self {
        static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);
        Self {
            instance: NEXT_INSTANCE.fetch_add(1, AtomicOrdering::Relaxed),
            revision: 0,
            refresh_cancellation: None,
            engine,
            owner_thread: thread::current().id(),
            input: InputBuffer::default(),
            selection_history: Vec::new(),
            committed_gram_context: String::new(),
            committed_reranker_context: String::new(),
            host_context_authoritative: false,
            last_committed_learning_word: None,
            candidate_learning: CandidateLearning::new(1),
            refresh_cache: None,
            char_logits_cache: Arc::new(yivacy_lm::CharLogitsCache::new()),
            candidates_current: true,
            mode: CompositionMode::Normal,
            #[cfg(feature = "benchmark-timings")]
            last_candidate_timings: CandidateStageTimings::default(),
            key_state: KeyRouteState::new(key_mappings),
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

    fn is_composing(&self) -> bool {
        !self.input.is_empty() || !self.selection_history.is_empty()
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

    pub fn cancel_candidate_query(&mut self) {
        if let Some(token) = self.refresh_cancellation.take() {
            token.store(true, AtomicOrdering::Release);
            self.engine.terminate_cancellable_rerank_for(&token);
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
    ) -> Arc<Snapshot> {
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
        let snapshot = Arc::new(yivacy_rules::measure_stage!(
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
        snapshot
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

    fn publish_retained(
        &mut self,
        candidates_current: bool,
        clear_refresh_cache: bool,
    ) -> Arc<Snapshot> {
        if clear_refresh_cache {
            self.refresh_cache = None;
        }
        self.candidates_current = candidates_current;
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

    /// Returns the current snapshot without a commit result.
    fn unchanged(&self) -> Arc<Snapshot> {
        Arc::clone(&self.snapshot)
    }

    pub(super) fn gram_context(&self) -> &str {
        &self.committed_gram_context
    }

    /// Replaces the committed left-context windows from an external surrounding-text
    /// prefix before the caret (e.g. Android `SurroundingText`).
    ///
    /// Applies the engine's Octagram and neural-reranker truncation/break rules
    /// and invalidates any stale candidate list when currently composing.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if called off the session owner thread.
    pub fn set_left_context(&mut self, left_context: LeftContext<'_>) -> Result<(), YivacyError> {
        self.ensure_owner_thread()?;
        self.clear_model_left_context();
        let text = match left_context {
            LeftContext::Provided(text) => {
                self.host_context_authoritative = false;
                self.last_committed_learning_word = None;
                text
            }
            LeftContext::Host(text) => {
                self.host_context_authoritative = true;
                text
            }
        };
        if self.engine.parameters.octagram.context_enabled {
            push_context_text(
                &mut self.committed_gram_context,
                text,
                yivacy_lm::OCTAGRAM_CONTEXT_CHARS,
                is_gram_context_break,
            );
        }
        if self.reranker_context_enabled() {
            push_context_text(
                &mut self.committed_reranker_context,
                text,
                yivacy_lm::RERANKER_CONTEXT_CHARS,
                is_reranker_context_break,
            );
        }
        if !self.input.is_empty() {
            self.input_changed();
            self.candidates_current = false;
        }
        Ok(())
    }

    pub(super) fn clear_committed_contexts(&mut self) {
        self.clear_model_left_context();
        self.last_committed_learning_word = None;
    }

    fn clear_model_left_context(&mut self) {
        self.committed_gram_context.clear();
        self.committed_reranker_context.clear();
        let shared = Arc::strong_count(&self.char_logits_cache) > 1;
        if shared || !self.char_logits_cache.is_empty() {
            if shared {
                self.char_logits_cache.clear();
            }
            self.char_logits_cache = Arc::new(yivacy_lm::CharLogitsCache::new());
        }
        if self.host_context_authoritative {
            self.refresh_cache = None;
        }
    }

    fn expire_host_context_if_idle(&mut self) {
        if self.host_context_authoritative
            && self.input.is_empty()
            && self.selection_history.is_empty()
        {
            self.clear_model_left_context();
        }
    }

    fn reranker_context_enabled(&self) -> bool {
        self.engine.parameters.reranker.enabled && self.engine.parameters.reranker.context_enabled
    }

    /// Keeps the trailing committed text one model conditions on.
    ///
    /// Strong sentence terminators drop everything before them so a new topic
    /// does not inherit the previous one's context.
    pub(super) fn record_committed_context(
        &mut self,
        context: CommittedContext,
        source: CandidateSource,
        canonical_text: &str,
        suffix: &str,
    ) {
        let (enabled, max_chars, is_break): (bool, usize, fn(char) -> bool) = match context {
            CommittedContext::Gram => (
                self.engine.parameters.octagram.context_enabled,
                yivacy_lm::OCTAGRAM_CONTEXT_CHARS,
                is_gram_context_break,
            ),
            CommittedContext::Reranker => (
                self.reranker_context_enabled(),
                yivacy_lm::RERANKER_CONTEXT_CHARS,
                is_reranker_context_break,
            ),
        };
        let buffer = match context {
            CommittedContext::Gram => &mut self.committed_gram_context,
            CommittedContext::Reranker => &mut self.committed_reranker_context,
        };
        if self.host_context_authoritative
            || !enabled
            || matches!(
                source,
                CandidateSource::Fallback | CandidateSource::Generated
            )
        {
            buffer.clear();
            return;
        }
        push_context_text(buffer, canonical_text, max_chars, is_break);
        push_context_text(buffer, suffix, max_chars, is_break);
    }

    fn candidate_input(
        &self,
        code: String,
        selection_history: &[PartialSelection],
    ) -> CandidateInput {
        CandidateInput {
            code,
            context: selected_token_context(selection_history),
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
                if self.host_context_authoritative && !self.committed_reranker_context.is_empty() {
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

    fn reranker_context(&self, selection_history: &[PartialSelection]) -> String {
        if !self.reranker_context_enabled() {
            return String::new();
        }
        let mut context = self.committed_reranker_context.clone();
        for selection in selection_history {
            context.push_str(&selection.canonical_text);
        }
        truncate_trailing_chars(&mut context, yivacy_lm::RERANKER_CONTEXT_CHARS);
        context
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
            self.engine.terminate_cancellable_rerank_for(&previous);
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
    ) -> Result<Option<Arc<Snapshot>>, YivacyError> {
        self.ensure_owner_thread()?;
        if result.cancellation.load(AtomicOrdering::Acquire)
            || result.instance != self.instance
            || result.revision != self.revision
        {
            return Ok(None);
        }
        // A finished query must permit a retry even if its post-commit fails,
        // without clearing a newer token that replaced this one.
        if self
            .refresh_cancellation
            .as_ref()
            .is_some_and(|token| Arc::ptr_eq(token, &result.cancellation))
        {
            self.refresh_cancellation = None;
        }
        Ok(Some(self.publish_computation(result.computation, None)))
    }

    /// Applies one action to the current session state.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if called off the session owner thread or if the
    /// action fails validation, preedit/commit bounds, or candidate computation.
    pub fn handle(&mut self, action: Action) -> Result<Arc<Snapshot>, YivacyError> {
        self.ensure_owner_thread()?;
        match action {
            Action::Commit => {
                if self.mode.is_extension()
                    && (!self.candidates_current || self.snapshot.candidates.is_empty())
                {
                    return Ok(self.unchanged());
                }
                if !self.candidates_current {
                    return Err(YivacyError::new(ErrorCode::CandidateOutOfRange));
                }
                self.commit_default_candidate(self.mode, "")
            }
            Action::CommitText(text) => self.commit_literal_text(text, ""),
            other => self
                .apply_composition_edit(other, CandidateRefresh::Immediate)
                .map(|(snapshot, _)| snapshot),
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
            Action::Key(_)
                | Action::InsertText(_)
                | Action::Backspace
                | Action::Delete
                | Action::MoveCursor { .. }
        ) {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        let (snapshot, candidates_changed) =
            self.apply_composition_edit(action, CandidateRefresh::Deferred)?;
        Ok(EditResult {
            snapshot,
            candidates_changed,
        })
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
    pub fn refresh_candidates(&mut self) -> Result<Arc<Snapshot>, YivacyError> {
        self.ensure_owner_thread()?;
        let computation = self.compute_candidates_sync()?;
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
        Ok(Some(self.publish_computation(result, None)))
    }

    fn apply_composition_edit(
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
