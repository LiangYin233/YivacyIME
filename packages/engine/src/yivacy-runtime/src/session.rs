//! Thread-owned composition state and foreground input edits.

use super::candidate_merge::has_annotation;
#[cfg(feature = "benchmark-timings")]
use super::engine::CandidateStageTimings;
use super::extensions::{CandidateMetadata, ExtensionResources, LearningPolicy, TeardownPolicy};
use super::input::InputBuffer;
use super::selection::{
    candidate_selection_signal, default_commit_candidate, record_candidate_learning,
};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::thread;
use std::thread::ThreadId;
use yivacy_dict::MemoryDictionary;
use yivacy_pinyin::{is_single_vowel_syllable, split_pinyin};
use yivacy_rules::ExtensionConfig;
use yivacy_rules::ENGINE_RULES;
use yivacy_types::{
    Action, Candidate, CandidateSource, CommitResult, ErrorCode, HandleResult,
    LearningSelectionSignal, LearningSink, LearningToken, Snapshot, SnapshotStatus, YivacyError,
    MAX_COMMIT_UTF16, MAX_PREEDIT_UTF16,
};

pub(super) fn is_single_final_query(code: &str, canonical_code: &str) -> bool {
    !code.contains('\'')
        && split_pinyin(canonical_code).is_some_and(|syllables| {
            syllables.len() == 1 && is_single_vowel_syllable(&syllables[0])
        })
}

pub(super) fn is_cancelled(cancellation: Option<&AtomicBool>) -> bool {
    cancellation.is_some_and(|token| token.load(AtomicOrdering::Acquire))
}

/// A single-thread-owned, deterministic input state machine.
pub struct Session {
    pub(super) instance: u64,
    pub(super) revision: u64,
    pub(super) refresh_cancellation: Option<Arc<AtomicBool>>,
    pub(super) dictionary: Arc<MemoryDictionary>,
    pub(super) extension_resources: Arc<ExtensionResources>,
    pub(super) extension_config: ExtensionConfig,
    pub(super) octagram_model: Option<Arc<yivacy_model::OctagramModel>>,
    pub(super) learning_sink: Option<Arc<dyn LearningSink>>,
    pub(super) max_correction_edits: u8,
    pub(super) user_context_weight_percent: u8,
    pub(super) boundary_penalty_units: u8,
    pub(super) owner_thread: ThreadId,
    pub(super) input: InputBuffer,
    pub(super) selected_text: String,
    pub(super) selected_code: String,
    pub(super) selection_history: Vec<PartialSelection>,
    pub(super) candidate_paths: BTreeMap<u32, CandidateMetadata>,
    pub(super) analysis_cache: Option<Arc<yivacy_model::SegmentationAnalysis>>,
    pub(super) next_candidate_id: u32,
    pub(super) candidates_current: bool,
    #[cfg(feature = "benchmark-timings")]
    pub(super) last_candidate_timings: CandidateStageTimings,
    pub(super) snapshot: Snapshot,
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

impl Session {
    /// Returns whether the raw preedit belongs to a registered extension.
    pub fn is_extension_mode(&self) -> bool {
        self.extension_resources
            .mode_registry
            .resolve(&self.input.as_string())
            .is_some()
    }

    /// Returns whether the current ordinary input is an eligible extension trigger.
    pub fn can_enter_extension_mode(&self) -> bool {
        self.selected_text.is_empty()
            && self.selected_code.is_empty()
            && self.selection_history.is_empty()
            && self.input.cursor() == self.input.len()
            && self
                .extension_resources
                .mode_registry
                .contains_command(&self.input.as_string())
    }

    /// Appends the mode separator once and invalidates the old ordinary query.
    pub fn enter_extension_mode(&mut self) -> Result<HandleResult, YivacyError> {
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
        self.candidate_paths.clear();
        self.analysis_cache = None;
        self.candidates_current = false;
        self.input_changed();
        self.snapshot = snapshot.clone();
        Ok(HandleResult {
            snapshot,
            committed: None,
        })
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

    /// Applies one action to the current session state.
    pub fn handle(&mut self, action: Action) -> Result<HandleResult, YivacyError> {
        self.handle_with_candidate(action, true, "")
    }

    /// Commits the composition and mapped text in one bounded state transition.
    pub fn commit_with_suffix(&mut self, suffix: &str) -> Result<HandleResult, YivacyError> {
        self.handle_with_candidate(Action::Commit, true, suffix)
    }

    /// Applies a composition edit while retaining the previous candidate list.
    /// Candidate ranking and segmentation are deferred until
    /// [`Session::refresh_candidates`].
    pub fn edit(&mut self, action: Action) -> Result<HandleResult, YivacyError> {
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
        if cancellation.load(AtomicOrdering::Acquire) {
            return Ok(None);
        }
        let code = self.input.as_string();
        let mut analysis_update = None;
        let (segments, candidates, next_candidate_id, candidate_paths) = if code.is_empty() {
            (
                Vec::new(),
                Vec::new(),
                self.next_candidate_id,
                BTreeMap::new(),
            )
        } else {
            let Some((ranked, analysis)) = self.rank_candidates_with_cancellation(
                &code,
                self.next_candidate_id,
                &self.selection_history,
                self.analysis_cache.as_deref(),
                Some(cancellation),
            )?
            else {
                return Ok(None);
            };
            analysis_update = analysis;
            #[cfg(feature = "benchmark-timings")]
            {
                self.last_candidate_timings = ranked.timings;
            }
            (
                ranked.segments,
                ranked.candidates,
                ranked.next_candidate_id,
                ranked.candidate_paths,
            )
        };
        if cancellation.load(AtomicOrdering::Acquire) {
            return Ok(None);
        }
        let status = if code.is_empty() {
            if self.selected_text.is_empty() {
                SnapshotStatus::Idle
            } else {
                SnapshotStatus::Composing
            }
        } else if candidates.is_empty() {
            SnapshotStatus::Composing
        } else {
            SnapshotStatus::CandidateVisible
        };
        let result = yivacy_rules::measure_stage!(&mut self.last_candidate_timings, snapshot_ns, {
            let snapshot = make_snapshot(
                &self.selected_text,
                &self.input,
                segments,
                candidates,
                status,
                None,
            );
            self.next_candidate_id = next_candidate_id;
            self.candidate_paths = candidate_paths;
            self.analysis_cache = analysis_update.map(Arc::new);
            self.candidates_current = true;
            self.snapshot = snapshot.clone();
            HandleResult {
                snapshot,
                committed: None,
            }
        });
        Ok(Some(result))
    }

    /// Applies a candidate commit as one state transition.
    fn handle_with_candidate(
        &mut self,
        mut action: Action,
        refresh_candidates: bool,
        commit_suffix: &str,
    ) -> Result<HandleResult, YivacyError> {
        self.ensure_owner_thread()?;
        let mut exits_extension_mode = false;
        let raw_input = self.input.as_string();
        let mode = self.extension_resources.mode_registry.resolve(&raw_input);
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
                    return Ok(HandleResult {
                        snapshot: self.snapshot.clone(),
                        committed: None,
                    });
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
            return Ok(HandleResult {
                snapshot: self.snapshot.clone(),
                committed: None,
            });
        }
        if matches!(action, Action::Commit) && !self.candidates_current {
            return Err(YivacyError::new(ErrorCode::CandidateOutOfRange));
        }
        let should_learn_commit = !matches!(&action, Action::CommitText(_));

        let mut draft_input = self.input.clone();
        let mut selected_text = self.selected_text.clone();
        let mut selected_code = self.selected_code.clone();
        let mut selection_history = self.selection_history.clone();
        let mut learning_selection_signals = Vec::new();
        let mut next_candidate_id = self.next_candidate_id;
        let mut committed = None;
        let mut committed_is_correction = false;
        let mut permanent_learning = false;
        let mut learning_token_path = Vec::new();
        let mut skip_learning = false;
        let mut canonical_learning_text = String::new();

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
                if draft_input.is_empty() && selected_text.is_empty() {
                    return Err(YivacyError::new(ErrorCode::NoComposition));
                }
                learning_selection_signals.extend(
                    selection_history
                        .iter()
                        .map(|selection| selection.selection_signal),
                );
                permanent_learning = !selection_history.is_empty();
                skip_learning = selection_history
                    .iter()
                    .any(|selection| selection.learning_policy == LearningPolicy::Skip);
                canonical_learning_text = selection_history
                    .iter()
                    .map(|selection| selection.canonical_text.as_str())
                    .collect();
                let input_code = draft_input.as_string();
                // Provider results consume the full query. Ordinary input uses
                // the first complete, non-correction candidate.
                let selected = if mode.is_some() {
                    self.snapshot.candidates.first()
                } else {
                    default_commit_candidate(&self.snapshot.candidates, draft_input.len())
                };
                if let Some(selected) = selected {
                    learning_selection_signals.push(
                        candidate_selection_signal(
                            &self.snapshot.candidates,
                            selected.id,
                            draft_input.len(),
                        )
                        .expect("default candidate is in the current candidate list"),
                    );
                    committed_is_correction = selected.source == CandidateSource::Dictionary
                        && has_annotation(
                            selected.annotation.as_deref(),
                            ENGINE_RULES.runtime.correction_annotation,
                        );
                    committed_is_correction |= selection_history
                        .iter()
                        .any(|selection| selection.is_correction);
                    let metadata = self.candidate_metadata(selected.id)?;
                    skip_learning |= metadata.learning_policy == LearningPolicy::Skip;
                    canonical_learning_text.push_str(&metadata.canonical_text);
                    if !committed_is_correction {
                        learning_token_path.extend(
                            selection_history
                                .iter()
                                .flat_map(|selection| selection.token_path.clone()),
                        );
                        learning_token_path.extend(metadata.token_path.clone());
                    }
                    committed = Some(CommitResult {
                        text: format!("{}{}", selected_text, selected.text),
                        source: selected.source,
                        candidate_id: selected.id,
                    });
                } else if input_code.is_empty() {
                    let last_selection = selection_history.last();
                    committed_is_correction = selection_history
                        .iter()
                        .any(|selection| selection.is_correction);
                    if !committed_is_correction {
                        learning_token_path.extend(
                            selection_history
                                .iter()
                                .flat_map(|selection| selection.token_path.clone()),
                        );
                    }
                    committed = Some(CommitResult {
                        text: selected_text.clone(),
                        source: last_selection
                            .map_or(CandidateSource::Fallback, |step| step.source),
                        candidate_id: last_selection
                            .map_or(next_candidate_id, |step| step.candidate_id),
                    });
                } else {
                    committed = Some(CommitResult {
                        text: format!("{}{}", selected_text, input_code),
                        source: CandidateSource::Fallback,
                        candidate_id: next_candidate_id,
                    });
                    canonical_learning_text.push_str(&input_code);
                    next_candidate_id = next_candidate_id
                        .checked_add(1)
                        .ok_or_else(|| YivacyError::new(ErrorCode::ResourceLimit))?;
                }
                draft_input.clear();
                selected_text.clear();
                selected_code.clear();
                selection_history.clear();
            }
            Action::CommitText(text) => {
                if text.is_empty() {
                    return Err(YivacyError::new(ErrorCode::InvalidInput));
                }
                committed = Some(CommitResult {
                    text,
                    source: CandidateSource::Fallback,
                    candidate_id: next_candidate_id,
                });
                next_candidate_id = next_candidate_id
                    .checked_add(1)
                    .ok_or_else(|| YivacyError::new(ErrorCode::ResourceLimit))?;
                draft_input.clear();
                selected_text.clear();
                selected_code.clear();
                selection_history.clear();
            }
        }

        // Count the locked pinyin prefix with the remaining raw code.
        if draft_input
            .len()
            .saturating_add(selected_code.chars().count())
            > self.dictionary.parameters().pinyin.max_code_length
        {
            return Err(YivacyError::new(ErrorCode::InputTooLong));
        }

        let code = draft_input.as_string();
        if selected_text.encode_utf16().count() + code.encode_utf16().count() > MAX_PREEDIT_UTF16 {
            return Err(YivacyError::new(ErrorCode::ResourceLimit));
        }
        if let Some(commit) = committed.as_mut() {
            if commit.text.encode_utf16().count() + commit_suffix.encode_utf16().count()
                > MAX_COMMIT_UTF16
            {
                return Err(YivacyError::new(ErrorCode::ResourceLimit));
            }
            commit.text.push_str(commit_suffix);
        }
        let composing = !code.is_empty() || !selected_text.is_empty();
        let mut analysis_update = None;
        let (segments, candidates, candidates_current, candidate_paths) = if exits_extension_mode {
            (Vec::new(), Vec::new(), false, Some(BTreeMap::new()))
        } else if !composing {
            (Vec::new(), Vec::new(), true, Some(BTreeMap::new()))
        } else if cursor_only {
            (
                self.snapshot.segments.clone(),
                self.snapshot.candidates.clone(),
                self.candidates_current,
                None,
            )
        } else if !refresh_candidates {
            // Edits arrive on the foreground key path. Keep that path bounded:
            // both segmentation and candidate ranking run once the input has
            // settled in `refresh_candidates`.
            (Vec::new(), self.snapshot.candidates.clone(), false, None)
        } else if code.is_empty() {
            (Vec::new(), Vec::new(), true, Some(BTreeMap::new()))
        } else if code == raw_input
            && selected_text == self.selected_text
            && self.candidates_current
        {
            let segments = self.snapshot.segments.clone();
            (segments, self.snapshot.candidates.clone(), true, None)
        } else {
            let (ranked, analysis) = self.rank_candidates(
                &code,
                next_candidate_id,
                &selection_history,
                self.analysis_cache.as_deref(),
            )?;
            analysis_update = analysis;
            #[cfg(feature = "benchmark-timings")]
            {
                self.last_candidate_timings = ranked.timings;
            }
            next_candidate_id = ranked.next_candidate_id;
            (
                ranked.segments,
                ranked.candidates,
                true,
                Some(ranked.candidate_paths),
            )
        };
        let status = if !composing {
            SnapshotStatus::Idle
        } else if code.is_empty() || candidates.is_empty() {
            SnapshotStatus::Composing
        } else {
            SnapshotStatus::CandidateVisible
        };
        let snapshot = make_snapshot(
            &selected_text,
            &draft_input,
            segments,
            candidates,
            status,
            committed.clone(),
        );
        let code_before_action =
            if should_learn_commit && committed.is_some() && self.learning_sink.is_some() {
                Some(format!("{}{}", self.selected_code, raw_input))
            } else {
                None
            };

        self.input = draft_input;
        self.selected_text = selected_text;
        self.selected_code = selected_code;
        self.selection_history = selection_history;
        self.next_candidate_id = next_candidate_id;
        self.candidates_current = candidates_current;
        if let Some(candidate_paths) = candidate_paths {
            self.candidate_paths = candidate_paths;
        }
        if exits_extension_mode {
            self.analysis_cache = None;
        } else if refresh_candidates {
            if let Some(analysis) = analysis_update {
                self.analysis_cache = Some(Arc::new(analysis));
            } else if code.is_empty()
                || self
                    .extension_resources
                    .mode_registry
                    .resolve(&code)
                    .is_some()
            {
                self.analysis_cache = None;
            }
        }
        self.input_changed();
        self.snapshot = snapshot.clone();

        record_candidate_learning(
            self.learning_sink.as_deref(),
            code_before_action,
            committed.as_ref(),
            CandidateMetadata {
                canonical_text: canonical_learning_text,
                token_path: learning_token_path,
                learning_policy: if skip_learning {
                    LearningPolicy::Skip
                } else {
                    LearningPolicy::Learn
                },
            },
            learning_selection_signals,
            permanent_learning,
            committed_is_correction,
        );

        Ok(HandleResult {
            snapshot,
            committed,
        })
    }

    pub(super) fn ensure_owner_thread(&self) -> Result<(), YivacyError> {
        if thread::current().id() != self.owner_thread {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        Ok(())
    }
}
