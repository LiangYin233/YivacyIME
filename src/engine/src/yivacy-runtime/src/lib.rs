//! Portable engine/session composition loop.

#[cfg(test)]
use std::cell::Cell;
use std::cmp::Ordering;
use std::collections::{btree_map::Entry, BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::thread::{self, ThreadId};
use yivacy_dict::{built_in_entries, MemoryDictionary};
use yivacy_input::InputBuffer;
use yivacy_pinyin::{
    canonicalize_code, has_multi_syllable_path, is_single_vowel_syllable, split_pinyin,
};
use yivacy_types::{
    Action, Candidate, CandidateSource, CommitResult, ErrorCode, HandleResult, LearningEvent,
    LearningSelectionSignal, LearningSink, LearningToken, Segment, Snapshot, SnapshotStatus,
    YivacyError,
};

use yivacy_rules::ENGINE_RULES;

#[cfg(test)]
thread_local! {
    static FORCE_SERIAL_BEAMS_FOR_TESTS: Cell<bool> = const { Cell::new(false) };
}

const RESERVED_CORRECTION_CANDIDATE_SLOTS: usize = yivacy_model::MAX_CORRECTION_CANDIDATES;
type CandidatePathKey = (u16, String);
type DictionaryContextRanks = BTreeMap<(bool, String), BTreeMap<String, (i32, Option<String>)>>;

/// Per-refresh phase timings, populated only with the `benchmark-timings` feature.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CandidateStageTimings {
    #[cfg(feature = "benchmark-timings")]
    pub analysis_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub segments_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub exact_candidates_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub direct_texts_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub normal_beam_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub abbreviation_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub prefix_recall_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub correction_beam_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub beam_overlap_ns: u64,
    #[cfg(feature = "benchmark-timings")]
    pub correction_beam_invocations: u32,
    #[cfg(feature = "benchmark-timings")]
    pub prefix_unit_candidates_ns: u64,
}

#[cfg(feature = "benchmark-timings")]
macro_rules! measure_stage {
    ($timings:expr, $field:ident, $value:expr) => {{
        let started = std::time::Instant::now();
        let value = $value;
        $timings.$field = $timings
            .$field
            .saturating_add(started.elapsed().as_nanos().min(u64::MAX as u128) as u64);
        value
    }};
}

#[cfg(not(feature = "benchmark-timings"))]
macro_rules! measure_stage {
    ($timings:expr, $field:ident, $value:expr) => {{
        $value
    }};
}

fn is_cancelled(cancellation: Option<&AtomicBool>) -> bool {
    cancellation.is_some_and(|token| token.load(AtomicOrdering::Acquire))
}

#[cfg(feature = "benchmark-timings")]
fn elapsed_ns(started: std::time::Instant) -> u64 {
    started.elapsed().as_nanos().min(u64::MAX as u128) as u64
}

const MIN_PARALLEL_BEAM_CODE_LEN: usize = 5;

fn should_run_beams_in_parallel(
    code_len: usize,
    single_final_query: bool,
    max_correction_edits: u8,
) -> bool {
    if single_final_query || code_len < MIN_PARALLEL_BEAM_CODE_LEN || max_correction_edits == 0 {
        return false;
    }

    #[cfg(test)]
    if FORCE_SERIAL_BEAMS_FOR_TESTS.with(Cell::get) {
        return false;
    }

    thread::available_parallelism().is_ok_and(|parallelism| parallelism.get() > 1)
}

#[cfg(test)]
fn with_serial_beams_for_test<T>(run: impl FnOnce() -> T) -> T {
    struct Restore(bool);

    impl Drop for Restore {
        fn drop(&mut self) {
            FORCE_SERIAL_BEAMS_FOR_TESTS.with(|force_serial| force_serial.set(self.0));
        }
    }

    let previous = FORCE_SERIAL_BEAMS_FOR_TESTS.with(|force_serial| force_serial.replace(true));
    let _restore = Restore(previous);
    run()
}

/// Process-shared immutable dictionary and full-Pinyin engine settings.
#[derive(Clone)]
pub struct Engine {
    dictionary: Arc<MemoryDictionary>,
    octagram_model: Option<Arc<yivacy_model::OctagramModel>>,
    learning_sink: Option<Arc<dyn LearningSink>>,
    max_correction_edits: u8,
    user_context_weight_percent: u8,
    boundary_penalty_units: u8,
}

impl Engine {
    /// Creates the self-contained M0 engine used by tests and first-run harnesses.
    pub fn new() -> Self {
        Self::with_dictionary(built_in_entries())
    }

    /// Creates an engine backed by the supplied immutable dictionary snapshot.
    pub fn with_dictionary(dictionary: MemoryDictionary) -> Self {
        Self {
            dictionary: Arc::new(dictionary),
            octagram_model: None,
            learning_sink: None,
            max_correction_edits: ENGINE_RULES.pinyin.default_correction_edits,
            user_context_weight_percent: ENGINE_RULES.decoder.default_user_context_weight_percent,
            boundary_penalty_units: ENGINE_RULES.decoder.default_segment_boundary_penalty_units,
        }
    }

    /// Sets the maximum number of adjacent-key substitutions per input.
    pub fn with_max_correction_edits(mut self, max_correction_edits: u8) -> Self {
        self.max_correction_edits =
            max_correction_edits.min(ENGINE_RULES.pinyin.max_correction_edits);
        self
    }

    /// Sets the advanced path scoring preferences.
    pub fn with_decode_preferences(
        mut self,
        user_context_weight_percent: u8,
        boundary_penalty_units: u8,
    ) -> Self {
        self.user_context_weight_percent =
            user_context_weight_percent.min(ENGINE_RULES.decoder.max_user_context_weight_percent);
        self.boundary_penalty_units =
            boundary_penalty_units.min(ENGINE_RULES.decoder.max_segment_boundary_penalty_units);
        self
    }

    /// Attaches an immutable Octagram model used to rerank multi-word paths.
    pub fn with_octagram_model(mut self, model: Arc<yivacy_model::OctagramModel>) -> Self {
        self.octagram_model = Some(model);
        self
    }

    /// Attaches a non-blocking commit sink used by local learning storage.
    pub fn with_learning_sink<S>(mut self, sink: Arc<S>) -> Self
    where
        S: LearningSink + 'static,
    {
        self.learning_sink = Some(sink);
        self
    }

    /// Opens the single active session, pinned to the caller thread.
    pub fn new_session(&self) -> Result<Session, YivacyError> {
        Ok(Session {
            dictionary: Arc::clone(&self.dictionary),
            octagram_model: self.octagram_model.clone(),
            learning_sink: self.learning_sink.clone(),
            max_correction_edits: self.max_correction_edits,
            user_context_weight_percent: self.user_context_weight_percent,
            boundary_penalty_units: self.boundary_penalty_units,
            owner_thread: thread::current().id(),
            input: InputBuffer::new(),
            selected_text: String::new(),
            selected_code: String::new(),
            selection_history: Vec::new(),
            candidate_paths: BTreeMap::new(),
            analysis_cache: None,
            next_candidate_id: 1,
            candidates_current: true,
            #[cfg(feature = "benchmark-timings")]
            last_candidate_timings: CandidateStageTimings::default(),
            snapshot: Snapshot {
                preedit: String::new(),
                cursor_utf16: 0,
                segments: Vec::new(),
                candidates: Vec::new(),
                status: SnapshotStatus::Idle,
                committed: None,
            },
        })
    }

    /// Returns the number of distinct built-in candidate rows.
    pub fn dictionary_size(&self) -> usize {
        self.dictionary.candidate_count()
    }
}

impl Default for Engine {
    fn default() -> Self {
        Self::new()
    }
}

/// A single-thread-owned, deterministic input state machine.
pub struct Session {
    dictionary: Arc<MemoryDictionary>,
    octagram_model: Option<Arc<yivacy_model::OctagramModel>>,
    learning_sink: Option<Arc<dyn LearningSink>>,
    max_correction_edits: u8,
    user_context_weight_percent: u8,
    boundary_penalty_units: u8,
    owner_thread: ThreadId,
    input: InputBuffer,
    selected_text: String,
    selected_code: String,
    selection_history: Vec<PartialSelection>,
    candidate_paths: BTreeMap<u32, Vec<LearningToken>>,
    analysis_cache: Option<yivacy_model::SegmentationAnalysis>,
    next_candidate_id: u32,
    candidates_current: bool,
    #[cfg(feature = "benchmark-timings")]
    last_candidate_timings: CandidateStageTimings,
    snapshot: Snapshot,
}

#[derive(Clone, Debug)]
struct PartialSelection {
    text: String,
    code: String,
    source: CandidateSource,
    candidate_id: u32,
    token_path: Vec<LearningToken>,
    selection_signal: LearningSelectionSignal,
    is_correction: bool,
}

struct RankedCandidates {
    #[cfg(feature = "benchmark-timings")]
    timings: CandidateStageTimings,
    segments: Vec<Segment>,
    candidates: Vec<Candidate>,
    next_candidate_id: u32,
    candidate_paths: BTreeMap<u32, Vec<LearningToken>>,
}

impl Session {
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
        self.handle_with_candidate(action, true)
    }

    /// Applies a composition edit while retaining the previous candidate list.
    /// Candidate ranking and segmentation are deferred until
    /// [`Session::refresh_candidates`].
    pub fn edit(&mut self, action: Action) -> Result<HandleResult, YivacyError> {
        if !matches!(
            action,
            Action::Key(_) | Action::InsertText(_) | Action::Backspace | Action::Delete
        ) {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        self.handle_with_candidate(action, false)
    }

    /// Recomputes the candidate list for the current input.
    pub fn refresh_candidates(&mut self) -> Result<HandleResult, YivacyError> {
        let cancellation = AtomicBool::new(false);
        self.refresh_candidates_cancellable(&cancellation)?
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
            let canonical_code = canonicalize_code(&code);
            let single_final_query = !code.contains('\'')
                && split_pinyin(&canonical_code).is_some_and(|syllables| {
                    syllables.len() == 1 && is_single_vowel_syllable(&syllables[0])
                });
            let correction_edits = if single_final_query {
                0
            } else {
                self.max_correction_edits
            };
            #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_mut))]
            let mut timings = CandidateStageTimings::default();
            let Some(analysis) = measure_stage!(&mut timings, analysis_ns, {
                yivacy_model::SegmentationAnalysis::new_incremental_cancellable(
                    &self.dictionary,
                    &code,
                    correction_edits,
                    self.analysis_cache.as_ref(),
                    cancellation,
                )
            }) else {
                return Ok(None);
            };
            let Some(ranked) = self.rank_candidates_inner(
                &code,
                self.next_candidate_id,
                &self.selection_history,
                Some(&analysis),
                Some(cancellation),
                timings,
            )?
            else {
                return Ok(None);
            };
            analysis_update = Some(analysis);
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
        } else {
            SnapshotStatus::CandidateVisible
        };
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
        if let Some(analysis) = analysis_update {
            self.analysis_cache = Some(analysis);
        } else if code.is_empty() {
            self.analysis_cache = None;
        }
        self.candidates_current = true;
        self.snapshot = snapshot.clone();
        Ok(Some(HandleResult {
            snapshot,
            committed: None,
        }))
    }

    /// Applies a candidate commit as one state transition.
    fn handle_with_candidate(
        &mut self,
        action: Action,
        refresh_candidates: bool,
    ) -> Result<HandleResult, YivacyError> {
        self.ensure_owner_thread()?;
        let cursor_only = matches!(&action, Action::MoveCursor { .. });
        if matches!(action, Action::Commit) && !self.candidates_current {
            return Err(YivacyError::new(ErrorCode::CandidateOutOfRange));
        }
        let should_learn_commit = !matches!(&action, Action::CommitText(_));

        let mut draft_input = self.input.clone();
        let mut selected_text = self.selected_text.clone();
        let mut selected_code = self.selected_code.clone();
        let mut selection_history = self.selection_history.clone();
        let mut learning_selection_signals: Vec<_> = selection_history
            .iter()
            .map(|selection| selection.selection_signal)
            .collect();
        let mut next_candidate_id = self.next_candidate_id;
        let mut committed = None;
        let mut committed_is_correction = false;
        let mut permanent_learning = false;
        let mut learning_token_path = Vec::new();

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
                        if selected_text.ends_with(&selection.text)
                            && selected_code.ends_with(&selection.code)
                        {
                            selected_text
                                .truncate(selected_text.len().saturating_sub(selection.text.len()));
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
                permanent_learning = !selection_history.is_empty();
                let input_code = draft_input.as_string();
                // Enter picks the first non-correction candidate that consumes
                // all remaining input, including a single-character candidate.
                let selected =
                    default_commit_candidate(&self.snapshot.candidates, draft_input.len());
                if let Some(selected) = selected {
                    learning_selection_signals.push(
                        candidate_selection_signal(
                            &self.snapshot.candidates,
                            selected.id,
                            draft_input.len(),
                        )
                        .expect("default candidate is in the current candidate list"),
                    );
                    committed_is_correction = has_annotation(
                        selected.annotation.as_deref(),
                        ENGINE_RULES.runtime.correction_annotation,
                    );
                    committed_is_correction |= selection_history
                        .iter()
                        .any(|selection| selection.is_correction);
                    if !committed_is_correction {
                        learning_token_path.extend(
                            selection_history
                                .iter()
                                .flat_map(|selection| selection.token_path.clone()),
                        );
                        learning_token_path.extend(
                            self.candidate_paths
                                .get(&selected.id)
                                .cloned()
                                .unwrap_or_else(|| {
                                    candidate_learning_path(selected, &self.dictionary)
                                }),
                        );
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
            > yivacy_pinyin::MAX_CODE_LENGTH
        {
            return Err(YivacyError::new(ErrorCode::InputTooLong));
        }

        let code = draft_input.as_string();
        let composing = !code.is_empty() || !selected_text.is_empty();
        let mut analysis_update = None;
        let (segments, candidates, candidates_current, candidate_paths) = if !composing {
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
        } else if code == self.input.as_string()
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
                self.analysis_cache.as_ref(),
            )?;
            analysis_update = Some(analysis);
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
        } else if code.is_empty() {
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
        let code_before_action = if should_learn_commit
            && !committed_is_correction
            && committed.is_some()
            && self.learning_sink.is_some()
        {
            Some(format!("{}{}", self.selected_code, self.input.as_string()))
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
        if refresh_candidates {
            if let Some(analysis) = analysis_update {
                self.analysis_cache = Some(analysis);
            } else if code.is_empty() {
                self.analysis_cache = None;
            }
        }
        self.snapshot = snapshot.clone();

        if let (Some(sink), Some(commit), Some(code_before_action)) =
            (&self.learning_sink, &committed, code_before_action)
        {
            let mut event = LearningEvent::from_commit_with_tokens(
                code_before_action,
                commit,
                learning_token_path,
            );
            event.selection_signals = learning_selection_signals;
            event.permanent = permanent_learning && !committed_is_correction;
            let _ = sink.record(event);
        }

        Ok(HandleResult {
            snapshot,
            committed,
        })
    }

    fn rank_candidates(
        &self,
        code: &str,
        next_candidate_id: u32,
        prior_selections: &[PartialSelection],
        previous_analysis: Option<&yivacy_model::SegmentationAnalysis>,
    ) -> Result<(RankedCandidates, yivacy_model::SegmentationAnalysis), YivacyError> {
        let canonical_code = canonicalize_code(code);
        let correction_edits = if !code.contains('\'')
            && split_pinyin(&canonical_code).is_some_and(|syllables| {
                syllables.len() == 1 && is_single_vowel_syllable(&syllables[0])
            }) {
            0
        } else {
            self.max_correction_edits
        };
        #[cfg_attr(not(feature = "benchmark-timings"), allow(unused_mut))]
        let mut timings = CandidateStageTimings::default();
        let analysis = measure_stage!(&mut timings, analysis_ns, {
            yivacy_model::SegmentationAnalysis::new_incremental(
                &self.dictionary,
                code,
                correction_edits,
                previous_analysis,
            )
        });
        let ranked = self
            .rank_candidates_inner(
                code,
                next_candidate_id,
                prior_selections,
                Some(&analysis),
                None,
                timings,
            )?
            .ok_or_else(|| YivacyError::new(ErrorCode::Internal))?;
        Ok((ranked, analysis))
    }

    fn rank_candidates_inner(
        &self,
        code: &str,
        mut next_candidate_id: u32,
        prior_selections: &[PartialSelection],
        analysis: Option<&yivacy_model::SegmentationAnalysis>,
        cancellation: Option<&AtomicBool>,
        #[cfg_attr(
            not(feature = "benchmark-timings"),
            allow(unused_mut, unused_variables)
        )]
        mut timings: CandidateStageTimings,
    ) -> Result<Option<RankedCandidates>, YivacyError> {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let canonical_code = canonicalize_code(code);
        let single_final_query = !code.contains('\'')
            && split_pinyin(&canonical_code).is_some_and(|syllables| {
                syllables.len() == 1 && is_single_vowel_syllable(&syllables[0])
            });
        let owned_analysis = if analysis.is_none() {
            let correction_edits = if single_final_query {
                0
            } else {
                self.max_correction_edits
            };
            measure_stage!(&mut timings, analysis_ns, {
                match cancellation {
                    Some(token) => yivacy_model::SegmentationAnalysis::new_cancellable(
                        &self.dictionary,
                        code,
                        correction_edits,
                        token,
                    ),
                    None => Some(yivacy_model::SegmentationAnalysis::new(
                        &self.dictionary,
                        code,
                        correction_edits,
                    )),
                }
            })
        } else {
            None
        };
        let Some(analysis) = analysis.or(owned_analysis.as_ref()) else {
            return Ok(None);
        };
        let Some(segments) = measure_stage!(&mut timings, segments_ns, {
            yivacy_model::best_segments_with_analysis_settings(
                analysis,
                self.boundary_penalty_units,
                cancellation,
            )?
        }) else {
            return Ok(None);
        };
        let user_context_snapshot = self
            .learning_sink
            .as_ref()
            .and_then(|sink| sink.context_score_snapshot());
        let user_context_for_ranking = user_context_snapshot
            .as_deref()
            .filter(|snapshot| snapshot.has_ranking_data());
        let initial_context = selected_token_context(prior_selections);
        let legacy_code = yivacy_pinyin::legacy_alias_code(&canonical_code);
        let multi_syllable_query = code.contains('\'') || has_multi_syllable_path(code);
        let input_code_len = code.chars().count();
        let flattened_code_len = code.chars().filter(|character| *character != '\'').count();
        let beam_settings = yivacy_model::BeamSearchSettings::new(
            ENGINE_RULES.runtime.beam_width,
            yivacy_model::MAX_CANDIDATES,
        )
        .with_context_settings(
            self.user_context_weight_percent,
            self.boundary_penalty_units,
            yivacy_model::MAX_PATHS_PER_CONTEXT,
        );
        let mut dictionary_context_ranks = DictionaryContextRanks::new();
        let mut rank_dictionary_candidate = |candidate: &mut Candidate| {
            apply_dictionary_context_rank(
                candidate,
                &self.dictionary,
                &mut dictionary_context_ranks,
                beam_settings,
                self.octagram_model.as_deref(),
                &initial_context,
                user_context_for_ranking,
                input_code_len,
                cancellation,
            );
            if user_context_snapshot.is_none() {
                self.apply_legacy_learning_bonus(
                    candidate,
                    code,
                    &canonical_code,
                    legacy_code.as_deref(),
                );
            }
            if multi_syllable_query {
                apply_multi_syllable_length_discount(candidate);
            }
            apply_incomplete_code_penalty(candidate, input_code_len);
        };
        let Some(mut exact_candidates) = measure_stage!(&mut timings, exact_candidates_ns, {
            yivacy_model::exact_candidates_with_analysis(
                &self.dictionary,
                analysis,
                yivacy_model::MAX_CANDIDATES,
                &mut rank_dictionary_candidate,
                cancellation,
            )
        }) else {
            return Ok(None);
        };
        // Direct texts are used to recognize decoded candidates already covered by exact lookup.
        let direct_texts = measure_stage!(&mut timings, direct_texts_ns, {
            yivacy_model::exact_texts_with_analysis(&self.dictionary, analysis)
        });
        let best_complete_score = exact_candidates
            .iter()
            .filter(|candidate| !has_annotation(candidate.annotation.as_deref(), "abbrev"))
            .map(|candidate| candidate.score_q16)
            .max();
        let ranking_context = CandidateRankingContext {
            dictionary: &self.dictionary,
            analysis,
            direct_texts: &direct_texts,
            canonical_code: &canonical_code,
            raw_code: code,
            legacy_code: legacy_code.as_deref(),
            user_context: user_context_for_ranking,
            legacy_learning_sink: user_context_snapshot
                .is_none()
                .then_some(self.learning_sink.as_deref())
                .flatten(),
            multi_syllable_query,
            flattened_code_len,
            best_complete_score,
        };
        let mut beam_score_cache = yivacy_model::BeamScoreCache::default();
        let mut parallel_corrections = None;
        let decoded_sentences = if should_run_beams_in_parallel(
            flattened_code_len,
            single_final_query,
            self.max_correction_edits,
        ) {
            #[cfg(feature = "benchmark-timings")]
            {
                timings.correction_beam_invocations =
                    timings.correction_beam_invocations.saturating_add(1);
            }
            #[cfg(feature = "benchmark-timings")]
            let scope_started = std::time::Instant::now();
            let (normal_result, normal_ns, correction_result, correction_ns) = thread::scope(
                |scope| {
                    let correction = scope.spawn(|| {
                        #[cfg(feature = "benchmark-timings")]
                        let started = std::time::Instant::now();
                        let mut score_cache = yivacy_model::BeamScoreCache::default();
                        let result =
                            yivacy_model::correction_candidates_with_user_context_analysis_cached(
                                &self.dictionary,
                                analysis,
                                yivacy_model::BeamSearchSettings {
                                    limit: RESERVED_CORRECTION_CANDIDATE_SLOTS,
                                    ..beam_settings
                                },
                                self.max_correction_edits,
                                self.octagram_model.as_deref(),
                                &initial_context,
                                user_context_for_ranking,
                                cancellation,
                                &mut score_cache,
                            );
                        #[cfg(feature = "benchmark-timings")]
                        let elapsed = elapsed_ns(started);
                        #[cfg(not(feature = "benchmark-timings"))]
                        let elapsed = 0;
                        (result, elapsed)
                    });
                    #[cfg(feature = "benchmark-timings")]
                    let normal_started = std::time::Instant::now();
                    let mut score_cache = yivacy_model::BeamScoreCache::default();
                    let normal_result = match cancellation {
                        Some(token) => {
                            yivacy_model::beam_candidates_with_user_context_analysis_cancellable_cached(
                                &self.dictionary,
                                analysis,
                                beam_settings,
                                self.octagram_model.as_deref(),
                                &initial_context,
                                user_context_for_ranking,
                                token,
                                &mut score_cache,
                            )
                        }
                        None => Some(
                            yivacy_model::beam_candidates_with_user_context_analysis_cached(
                                &self.dictionary,
                                analysis,
                                beam_settings,
                                self.octagram_model.as_deref(),
                                &initial_context,
                                user_context_for_ranking,
                                &mut score_cache,
                            ),
                        ),
                    };
                    #[cfg(feature = "benchmark-timings")]
                    let normal_elapsed = elapsed_ns(normal_started);
                    #[cfg(not(feature = "benchmark-timings"))]
                    let normal_elapsed = 0;
                    let (correction_result, correction_elapsed) = correction
                        .join()
                        .expect("correction beam worker should not panic");
                    (
                        normal_result,
                        normal_elapsed,
                        correction_result,
                        correction_elapsed,
                    )
                },
            );
            #[cfg(feature = "benchmark-timings")]
            {
                let scope_ns = elapsed_ns(scope_started);
                timings.normal_beam_ns = timings.normal_beam_ns.saturating_add(normal_ns);
                timings.correction_beam_ns =
                    timings.correction_beam_ns.saturating_add(correction_ns);
                timings.beam_overlap_ns = timings.beam_overlap_ns.saturating_add(
                    normal_ns
                        .saturating_add(correction_ns)
                        .saturating_sub(scope_ns),
                );
            }
            #[cfg(not(feature = "benchmark-timings"))]
            let _ = (normal_ns, correction_ns);
            let Some(candidates) = correction_result else {
                return Ok(None);
            };
            parallel_corrections = Some(candidates);
            normal_result
        } else {
            measure_stage!(&mut timings, normal_beam_ns, {
                match cancellation {
                    Some(token) => {
                        yivacy_model::beam_candidates_with_user_context_analysis_cancellable_cached(
                            &self.dictionary,
                            analysis,
                            beam_settings,
                            self.octagram_model.as_deref(),
                            &initial_context,
                            user_context_for_ranking,
                            token,
                            &mut beam_score_cache,
                        )
                    }
                    None => Some(
                        yivacy_model::beam_candidates_with_user_context_analysis_cached(
                            &self.dictionary,
                            analysis,
                            beam_settings,
                            self.octagram_model.as_deref(),
                            &initial_context,
                            user_context_for_ranking,
                            &mut beam_score_cache,
                        ),
                    ),
                }
            })
        };
        let Some(decoded_sentences) = decoded_sentences else {
            return Ok(None);
        };
        let (mut decoded_paths, mut supplemental_candidates) =
            merge_decoded_beam_results(decoded_sentences, &ranking_context, &mut exact_candidates);
        let Some(abbreviations) = measure_stage!(&mut timings, abbreviation_ns, {
            match cancellation {
                Some(token) => yivacy_model::abbreviation_candidates_cancellable(
                    &self.dictionary,
                    code,
                    yivacy_model::MAX_PREFIX_ENTRIES,
                    token,
                ),
                None => Some(yivacy_model::abbreviation_candidates(
                    &self.dictionary,
                    code,
                    yivacy_model::MAX_PREFIX_ENTRIES,
                )),
            }
        }) else {
            return Ok(None);
        };
        for candidate in &abbreviations {
            let key = candidate_path_key(candidate);
            let token_path = candidate_learning_path(candidate, &self.dictionary);
            if !token_path.is_empty() {
                decoded_paths.entry(key).or_insert(token_path);
            }
        }
        supplemental_candidates.extend(abbreviations);
        let Some(mut prefixes) = measure_stage!(&mut timings, prefix_recall_ns, {
            match cancellation {
                Some(token) => yivacy_model::prefix_candidates_with_analysis_cancellable(
                    &self.dictionary,
                    analysis,
                    yivacy_model::MAX_PREFIX_ENTRIES,
                    token,
                ),
                None => Some(yivacy_model::prefix_candidates_with_analysis(
                    &self.dictionary,
                    analysis,
                    yivacy_model::MAX_PREFIX_ENTRIES,
                )),
            }
        }) else {
            return Ok(None);
        };
        let complete_code_exists = exact_candidates
            .iter()
            .any(|candidate| !has_annotation(candidate.annotation.as_deref(), "abbrev"));
        for candidate in &mut prefixes {
            rank_dictionary_candidate(candidate);
            candidate.score_q16 = candidate
                .score_q16
                .saturating_sub(yivacy_model::PARTIAL_PREFIX_PENALTY_Q16);
            if complete_code_exists && candidate.code.chars().count() > flattened_code_len {
                candidate.score_q16 = candidate
                    .score_q16
                    .saturating_sub(yivacy_model::COMPLETE_CODE_EXTENSION_PENALTY_Q16);
            }
            if analysis.candidate_match_kind(&self.dictionary, candidate, None)
                == yivacy_model::CandidateMatchKind::PrefixCompletion
            {
                let has_learning_preference =
                    candidate_has_learning_preference(candidate, None, &ranking_context);
                cap_completion_score(
                    candidate,
                    flattened_code_len,
                    best_complete_score,
                    has_learning_preference,
                );
            }
        }
        if multi_syllable_query {
            for candidate in supplemental_candidates.iter_mut() {
                if is_cancelled(cancellation) {
                    return Ok(None);
                }
                apply_multi_syllable_length_discount(candidate);
            }
        }
        supplemental_candidates.extend(prefixes);
        let input_code_len = analysis.code().chars().count();
        supplemental_candidates.retain(|candidate| {
            usize::from(candidate.consumed_code_len) != input_code_len
                || !direct_texts.contains(candidate.text.as_str())
        });
        if single_final_query {
            exact_candidates.retain(|candidate| {
                !has_annotation(candidate.annotation.as_deref(), "abbrev")
                    || candidate_has_learning_preference(
                        candidate,
                        decoded_paths
                            .get(&candidate_path_key(candidate))
                            .map(Vec::as_slice),
                        &ranking_context,
                    )
            });
            supplemental_candidates.retain(|candidate| {
                candidate_has_learning_preference(
                    candidate,
                    decoded_paths
                        .get(&candidate_path_key(candidate))
                        .map(Vec::as_slice),
                    &ranking_context,
                )
            });
        }
        if let Some(best_full_pinyin_score) = supplemental_candidates
            .iter()
            .filter(|candidate| {
                candidate.code == canonical_code
                    && analysis.candidate_match_kind(
                        &self.dictionary,
                        candidate,
                        decoded_paths
                            .get(&candidate_path_key(candidate))
                            .map(Vec::as_slice),
                    ) == yivacy_model::CandidateMatchKind::FullSpelling
            })
            .map(|candidate| candidate.score_q16)
            .max()
        {
            for candidate in &mut supplemental_candidates {
                let match_kind = analysis.candidate_match_kind(
                    &self.dictionary,
                    candidate,
                    decoded_paths
                        .get(&candidate_path_key(candidate))
                        .map(Vec::as_slice),
                );
                if matches!(
                    match_kind,
                    yivacy_model::CandidateMatchKind::PrefixCompletion
                        | yivacy_model::CandidateMatchKind::Abbreviation
                ) {
                    candidate.score_q16 = candidate
                        .score_q16
                        .min(best_full_pinyin_score.saturating_sub(1));
                }
            }
        }
        let mut corrections = if single_final_query {
            Vec::new()
        } else if let Some(candidates) = parallel_corrections {
            candidates
        } else {
            #[cfg(feature = "benchmark-timings")]
            {
                timings.correction_beam_invocations =
                    timings.correction_beam_invocations.saturating_add(1);
            }
            let Some(candidates) = measure_stage!(&mut timings, correction_beam_ns, {
                yivacy_model::correction_candidates_with_user_context_analysis_cached(
                    &self.dictionary,
                    analysis,
                    yivacy_model::BeamSearchSettings {
                        limit: RESERVED_CORRECTION_CANDIDATE_SLOTS,
                        ..beam_settings
                    },
                    self.max_correction_edits,
                    self.octagram_model.as_deref(),
                    &initial_context,
                    user_context_for_ranking,
                    cancellation,
                    &mut beam_score_cache,
                )
            }) else {
                return Ok(None);
            };
            candidates
        };
        if multi_syllable_query {
            for candidate in &mut corrections {
                if is_cancelled(cancellation) {
                    return Ok(None);
                }
                apply_multi_syllable_length_discount(candidate);
            }
        }
        if exact_candidates.is_empty() && supplemental_candidates.is_empty() {
            supplemental_candidates.push(Candidate {
                id: 0,
                text: code.to_owned(),
                consumed_code_len: u16::try_from(code.chars().count()).unwrap_or(u16::MAX),
                code: code.to_owned(),
                source: CandidateSource::Fallback,
                score_q16: i32::MIN,
                annotation: None,
            });
        }
        let mut partial_candidates = Vec::new();
        if !single_final_query {
            let Some(candidates) = measure_stage!(&mut timings, prefix_unit_candidates_ns, {
                yivacy_model::prefix_unit_candidates_with_ranking(
                    &self.dictionary,
                    analysis,
                    yivacy_model::MAX_CANDIDATES,
                    &mut rank_dictionary_candidate,
                    cancellation,
                )
            }) else {
                return Ok(None);
            };
            partial_candidates = candidates;
        }
        let mut all_candidates = exact_candidates;
        all_candidates.extend(supplemental_candidates);
        all_candidates.extend(partial_candidates);
        let (mut ranked_corrections, regular_candidates): (Vec<_>, Vec<_>) =
            all_candidates.into_iter().partition(|candidate| {
                has_annotation(
                    candidate.annotation.as_deref(),
                    ENGINE_RULES.runtime.correction_annotation,
                )
            });
        ranked_corrections.extend(corrections);
        let mut regular = merge_candidates(
            regular_candidates,
            &canonical_code,
            yivacy_model::MAX_CANDIDATES,
        );
        // Keep the best complete decode ahead of partial suggestions.
        let input_len = analysis.code().chars().count();
        if let Some(index) = regular.iter().position(|candidate| {
            candidate.source == CandidateSource::Dictionary
                && usize::from(candidate.consumed_code_len) == input_len
                && matches!(
                    analysis.candidate_match_kind(
                        &self.dictionary,
                        candidate,
                        decoded_paths
                            .get(&candidate_path_key(candidate))
                            .map(Vec::as_slice),
                    ),
                    yivacy_model::CandidateMatchKind::FullSpelling
                        | yivacy_model::CandidateMatchKind::Abbreviation
                )
        }) {
            regular[..=index].rotate_right(1);
        }
        let corrections = merge_candidates(
            ranked_corrections,
            &canonical_code,
            yivacy_model::MAX_CANDIDATES,
        );
        let mut ranked =
            append_correction_candidates(regular, corrections, yivacy_model::MAX_CANDIDATES);
        let mut candidate_paths = BTreeMap::new();
        for candidate in &mut ranked {
            if is_cancelled(cancellation) {
                return Ok(None);
            }
            candidate.id = next_candidate_id;
            if !has_annotation(
                candidate.annotation.as_deref(),
                ENGINE_RULES.runtime.correction_annotation,
            ) && candidate.source == CandidateSource::Dictionary
            {
                let token_path = decoded_paths
                    .get(&candidate_path_key(candidate))
                    .cloned()
                    .unwrap_or_else(|| candidate_learning_path(candidate, &self.dictionary));
                if !token_path.is_empty() {
                    candidate_paths.insert(candidate.id, token_path);
                }
            }
            next_candidate_id = next_candidate_id
                .checked_add(1)
                .ok_or_else(|| YivacyError::new(ErrorCode::ResourceLimit))?;
        }
        Ok(Some(RankedCandidates {
            #[cfg(feature = "benchmark-timings")]
            timings,
            segments,
            candidates: ranked,
            next_candidate_id,
            candidate_paths,
        }))
    }

    // Older embedders can supply a scalar preference without a score snapshot.
    // Snapshot-backed stores already contribute inside the decoder.
    fn apply_legacy_learning_bonus(
        &self,
        candidate: &mut Candidate,
        raw_code: &str,
        canonical_code: &str,
        legacy_code: Option<&str>,
    ) {
        let Some(sink) = &self.learning_sink else {
            return;
        };
        let mut bonus = sink.rank_bonus_q16(&candidate.code, &candidate.text);
        for alias in [Some(raw_code), Some(canonical_code), legacy_code]
            .into_iter()
            .flatten()
        {
            bonus = bonus.max(sink.rank_bonus_q16(alias, &candidate.text));
        }
        if bonus > 0 {
            candidate.score_q16 = candidate.score_q16.saturating_add(bonus);
        }
    }

    /// Selects a candidate only when it is in the current selectable list.
    /// Partial selections stay in the composition; full-span selections commit.
    pub fn commit_candidate(&mut self, candidate_id: u32) -> Result<HandleResult, YivacyError> {
        self.ensure_owner_thread()?;
        if !self.candidates_current {
            return Err(YivacyError::new(ErrorCode::CandidateOutOfRange));
        }
        let candidate = self
            .snapshot
            .candidates
            .iter()
            .find(|candidate| candidate.id == candidate_id)
            .cloned()
            .ok_or_else(|| YivacyError::new(ErrorCode::CandidateOutOfRange))?;
        let selection_signal =
            candidate_selection_signal(&self.snapshot.candidates, candidate.id, self.input.len())
                .expect("selected candidate is in the current candidate list");
        let candidate_token_path = self
            .candidate_paths
            .get(&candidate.id)
            .cloned()
            .unwrap_or_else(|| candidate_learning_path(&candidate, &self.dictionary));
        let committed_is_correction = has_annotation(
            candidate.annotation.as_deref(),
            ENGINE_RULES.runtime.correction_annotation,
        ) || self
            .selection_history
            .iter()
            .any(|selection| selection.is_correction);
        let remaining_len = self.input.len();
        let consumed_len = usize::from(candidate.consumed_code_len);
        let permanent_learning = consumed_len == remaining_len
            && !self.selection_history.is_empty()
            && !committed_is_correction;
        if consumed_len == 0 || consumed_len > remaining_len {
            return Err(YivacyError::new(ErrorCode::CandidateOutOfRange));
        }

        let mut draft_input = self.input.clone();
        let consumed_code = draft_input
            .consume_prefix(consumed_len)
            .ok_or_else(|| YivacyError::new(ErrorCode::CandidateOutOfRange))?;
        let original_code = format!("{}{}", self.selected_code, self.input.as_string());
        let mut learning_token_path: Vec<_> = self
            .selection_history
            .iter()
            .flat_map(|selection| selection.token_path.clone())
            .collect();
        learning_token_path.extend(candidate_token_path.clone());
        let mut learning_selection_signals: Vec<_> = self
            .selection_history
            .iter()
            .map(|selection| selection.selection_signal)
            .collect();
        learning_selection_signals.push(selection_signal);
        let mut next_candidate_id = self.next_candidate_id;
        let mut analysis_update = None;
        let (
            selected_text,
            selected_code,
            selection_history,
            segments,
            candidates,
            candidate_paths,
            status,
            commit,
        ) = if consumed_len == remaining_len {
            let commit = CommitResult {
                text: format!("{}{}", self.selected_text, candidate.text),
                source: candidate.source,
                candidate_id: candidate.id,
            };
            (
                String::new(),
                String::new(),
                Vec::new(),
                Vec::new(),
                Vec::new(),
                BTreeMap::new(),
                SnapshotStatus::Idle,
                Some(commit),
            )
        } else {
            let mut selected_text = self.selected_text.clone();
            selected_text.push_str(&candidate.text);
            let mut selected_code = self.selected_code.clone();
            selected_code.push_str(&consumed_code);
            let mut selection_history = self.selection_history.clone();
            selection_history.push(PartialSelection {
                text: candidate.text.clone(),
                code: consumed_code,
                source: candidate.source,
                candidate_id: candidate.id,
                token_path: candidate_token_path.clone(),
                selection_signal,
                is_correction: has_annotation(
                    candidate.annotation.as_deref(),
                    ENGINE_RULES.runtime.correction_annotation,
                ),
            });
            let suffix = draft_input.as_string();
            let (ranked, analysis) = self.rank_candidates(
                &suffix,
                next_candidate_id,
                &selection_history,
                self.analysis_cache.as_ref(),
            )?;
            analysis_update = Some(analysis);
            #[cfg(feature = "benchmark-timings")]
            {
                self.last_candidate_timings = ranked.timings;
            }
            next_candidate_id = ranked.next_candidate_id;
            (
                selected_text,
                selected_code,
                selection_history,
                ranked.segments,
                ranked.candidates,
                ranked.candidate_paths,
                SnapshotStatus::CandidateVisible,
                None,
            )
        };
        let snapshot = make_snapshot(
            &selected_text,
            &draft_input,
            segments,
            candidates,
            status,
            commit.clone(),
        );
        self.input = draft_input;
        self.selected_text = selected_text;
        self.selected_code = selected_code;
        self.selection_history = selection_history;
        self.candidate_paths = candidate_paths;
        self.next_candidate_id = next_candidate_id;
        self.candidates_current = true;
        if let Some(analysis) = analysis_update {
            self.analysis_cache = Some(analysis);
        } else if self.input.is_empty() {
            self.analysis_cache = None;
        }
        self.snapshot = snapshot.clone();

        if let Some(commit) = &commit {
            if !committed_is_correction {
                if let Some(sink) = &self.learning_sink {
                    let mut event = LearningEvent::from_commit_with_tokens(
                        original_code,
                        commit,
                        learning_token_path,
                    );
                    event.selection_signals = learning_selection_signals;
                    event.permanent = permanent_learning;
                    let _ = sink.record(event);
                }
            }
        }

        Ok(HandleResult {
            snapshot,
            committed: commit,
        })
    }

    fn ensure_owner_thread(&self) -> Result<(), YivacyError> {
        if thread::current().id() != self.owner_thread {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        Ok(())
    }
}

struct CandidateRankingContext<'a> {
    dictionary: &'a MemoryDictionary,
    analysis: &'a yivacy_model::SegmentationAnalysis,
    direct_texts: &'a BTreeSet<String>,
    canonical_code: &'a str,
    raw_code: &'a str,
    legacy_code: Option<&'a str>,
    user_context: Option<&'a dyn yivacy_types::ContextScoreSnapshot>,
    legacy_learning_sink: Option<&'a dyn LearningSink>,
    multi_syllable_query: bool,
    flattened_code_len: usize,
    best_complete_score: Option<i32>,
}

fn merge_decoded_beam_results(
    decoded_sentences: Vec<yivacy_model::DecodedCandidate>,
    context: &CandidateRankingContext<'_>,
    exact_candidates: &mut Vec<Candidate>,
) -> (
    BTreeMap<CandidatePathKey, Vec<LearningToken>>,
    Vec<Candidate>,
) {
    let mut decoded_paths = BTreeMap::<CandidatePathKey, Vec<LearningToken>>::new();
    let mut supplemental = Vec::with_capacity(decoded_sentences.len());
    for decoded in decoded_sentences {
        if context
            .direct_texts
            .contains(decoded.candidate.text.as_str())
            || decoded.token_path.len() == 1
        {
            let mut decoded_candidate = decoded.candidate;
            if let [token] = decoded.token_path.as_slice() {
                decoded_candidate.code = token.code.clone();
            }
            if context.multi_syllable_query {
                apply_multi_syllable_length_discount(&mut decoded_candidate);
            }
            if context.analysis.candidate_match_kind(
                context.dictionary,
                &decoded_candidate,
                Some(&decoded.token_path),
            ) == yivacy_model::CandidateMatchKind::PrefixCompletion
            {
                let has_learning_preference = candidate_has_learning_preference(
                    &decoded_candidate,
                    Some(&decoded.token_path),
                    context,
                );
                cap_completion_score(
                    &mut decoded_candidate,
                    context.flattened_code_len,
                    context.best_complete_score,
                    has_learning_preference,
                );
            }
            if let Some(target) = exact_candidates.iter_mut().find(|candidate| {
                candidate_path_key(candidate) == candidate_path_key(&decoded_candidate)
            }) {
                let decoded_wins = candidate_order(&decoded_candidate, target) == Ordering::Less;
                if decoded_wins {
                    *target = decoded_candidate.clone();
                }
                if candidate_order(&decoded_candidate, target) != Ordering::Greater
                    && !decoded.token_path.is_empty()
                {
                    decoded_paths.insert(candidate_path_key(target), decoded.token_path);
                }
            } else {
                let key = candidate_path_key(&decoded_candidate);
                if let Some(index) = exact_candidates
                    .iter()
                    .position(|item| candidate_path_key(item) == key)
                {
                    if candidate_order(&decoded_candidate, &exact_candidates[index])
                        == Ordering::Less
                    {
                        exact_candidates[index] = decoded_candidate;
                        if !decoded.token_path.is_empty() {
                            decoded_paths.insert(key, decoded.token_path);
                        }
                    }
                } else {
                    exact_candidates.push(decoded_candidate);
                    if !decoded.token_path.is_empty() {
                        decoded_paths.insert(key, decoded.token_path);
                    }
                }
            }
        } else {
            let candidate = decoded.candidate;
            let key = candidate_path_key(&candidate);
            if let Some(index) = supplemental
                .iter()
                .position(|existing| candidate_path_key(existing) == key)
            {
                if candidate_order(&candidate, &supplemental[index]) == Ordering::Less {
                    supplemental[index] = candidate;
                    if !decoded.token_path.is_empty() {
                        decoded_paths.insert(key, decoded.token_path);
                    }
                }
            } else {
                supplemental.push(candidate);
                if !decoded.token_path.is_empty() {
                    decoded_paths.insert(key, decoded.token_path);
                }
            }
        }
    }
    (decoded_paths, supplemental)
}

fn merge_candidates(candidates: Vec<Candidate>, input_code: &str, limit: usize) -> Vec<Candidate> {
    let mut merged = BTreeMap::<(u16, String), (Candidate, bool, Option<i32>)>::new();
    for candidate in candidates {
        let committable = candidate.code == input_code
            || has_annotation(candidate.annotation.as_deref(), "abbrev");
        let identity = (candidate.consumed_code_len, candidate.text.clone());
        match merged.entry(identity) {
            Entry::Occupied(mut entry) => {
                let (current, can_commit, gram_score) = entry.get_mut();
                *can_commit |= committable;
                if has_annotation(
                    candidate.annotation.as_deref(),
                    yivacy_model::OCTAGRAM_ANNOTATION,
                ) {
                    *gram_score = Some(
                        gram_score
                            .map_or(candidate.score_q16, |score| score.max(candidate.score_q16)),
                    );
                }
                if candidate_order(&candidate, current) == Ordering::Less {
                    *current = candidate;
                }
            }
            Entry::Vacant(entry) => {
                let gram_score = has_annotation(
                    candidate.annotation.as_deref(),
                    yivacy_model::OCTAGRAM_ANNOTATION,
                )
                .then_some(candidate.score_q16);
                entry.insert((candidate, committable, gram_score));
            }
        }
    }

    let mut result: Vec<_> = merged
        .into_values()
        .map(|(mut candidate, committable, gram_score)| {
            if committable {
                candidate.code = input_code.to_owned();
            }
            if gram_score.is_some_and(|score| score >= candidate.score_q16) {
                candidate.annotation = append_annotation(
                    candidate.annotation.as_deref(),
                    yivacy_model::OCTAGRAM_ANNOTATION,
                );
            }
            candidate
        })
        .collect();
    result.sort_by(candidate_order);
    result.truncate(limit);
    result
}

fn candidate_path_key(candidate: &Candidate) -> CandidatePathKey {
    (candidate.consumed_code_len, candidate.text.clone())
}

fn candidate_learning_path(
    candidate: &Candidate,
    dictionary: &MemoryDictionary,
) -> Vec<LearningToken> {
    if candidate.source == CandidateSource::Dictionary
        && !has_annotation(
            candidate.annotation.as_deref(),
            ENGINE_RULES.runtime.correction_annotation,
        )
    {
        let mut readings = dictionary
            .lookup(&candidate.code, usize::MAX)
            .iter()
            .filter(|entry| entry.text == candidate.text && entry.reading_is_authoritative)
            .map(|entry| entry.syllables.clone())
            .collect::<BTreeSet<_>>();
        let reading = if readings.len() == 1 {
            readings.pop_first().unwrap_or_default()
        } else {
            Vec::new()
        };
        vec![LearningToken {
            code: candidate.code.clone(),
            text: candidate.text.clone(),
            reading,
        }]
    } else {
        Vec::new()
    }
}

fn apply_dictionary_context_rank(
    candidate: &mut Candidate,
    dictionary: &MemoryDictionary,
    cache: &mut DictionaryContextRanks,
    search: yivacy_model::BeamSearchSettings,
    octagram: Option<&yivacy_model::OctagramModel>,
    initial_context: &[LearningToken],
    user_context: Option<&dyn yivacy_types::ContextScoreSnapshot>,
    input_code_len: usize,
    cancellation: Option<&AtomicBool>,
) {
    if initial_context.is_empty() && user_context.is_none() {
        return;
    }
    let ends_input = usize::from(candidate.consumed_code_len) >= input_code_len;
    // The same homophone bucket is visited by exact and prefix recall. Score
    // it once instead of rescanning every row for every visible text.
    let cache_key = (ends_input, candidate.code.clone());
    let ranks = cache.entry(cache_key).or_insert_with(|| {
        let mut ranks = BTreeMap::<String, (i32, Option<String>)>::new();
        for entry in dictionary.lookup(&candidate.code, usize::MAX) {
            if is_cancelled(cancellation) {
                break;
            }
            let score = yivacy_model::score_dictionary_entry_with_context(
                dictionary,
                entry,
                ends_input,
                search,
                octagram,
                initial_context,
                user_context,
            );
            ranks
                .entry(entry.text.clone())
                .and_modify(|current| {
                    if score.0 > current.0 {
                        *current = score.clone();
                    }
                })
                .or_insert(score);
        }
        ranks
    });
    if let Some((context_adjustment, annotation)) = ranks.get(&candidate.text) {
        candidate.score_q16 = candidate.score_q16.saturating_add(*context_adjustment);
        if let Some(annotation) = annotation {
            for label in annotation.split(" · ").filter(|label| !label.is_empty()) {
                candidate.annotation = append_annotation(candidate.annotation.as_deref(), label);
            }
        }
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

fn apply_multi_syllable_length_discount(candidate: &mut Candidate) {
    let extra_characters = candidate.text.chars().count().saturating_sub(1).min(8);
    let penalty = i32::try_from(extra_characters)
        .unwrap_or(i32::MAX)
        .saturating_mul(ENGINE_RULES.runtime.multi_syllable_length_discount_q16);
    candidate.score_q16 = candidate.score_q16.saturating_sub(penalty);
}

fn apply_incomplete_code_penalty(candidate: &mut Candidate, input_code_len: usize) {
    let uncovered = input_code_len.saturating_sub(usize::from(candidate.consumed_code_len));
    let penalty = i32::try_from(uncovered)
        .unwrap_or(i32::MAX)
        .saturating_mul(ENGINE_RULES.runtime.incomplete_code_penalty_q16);
    candidate.score_q16 = candidate.score_q16.saturating_sub(penalty);
}

fn has_annotation(annotation: Option<&str>, label: &str) -> bool {
    annotation.is_some_and(|annotation| annotation.split(" · ").any(|item| item == label))
}

fn default_commit_candidate(candidates: &[Candidate], input_code_len: usize) -> Option<&Candidate> {
    candidates.iter().find(|candidate| {
        usize::from(candidate.consumed_code_len) == input_code_len
            && !has_annotation(
                candidate.annotation.as_deref(),
                ENGINE_RULES.runtime.correction_annotation,
            )
    })
}

fn candidate_selection_signal(
    candidates: &[Candidate],
    candidate_id: u32,
    input_code_len: usize,
) -> Option<LearningSelectionSignal> {
    let rank = candidates
        .iter()
        .position(|candidate| candidate.id == candidate_id)?
        .saturating_add(1);
    let default_candidate_id = default_commit_candidate(candidates, input_code_len)
        .or_else(|| {
            candidates.iter().find(|candidate| {
                !has_annotation(
                    candidate.annotation.as_deref(),
                    ENGINE_RULES.runtime.correction_annotation,
                )
            })
        })
        .map(|candidate| candidate.id);
    Some(LearningSelectionSignal {
        rank: u16::try_from(rank).unwrap_or(u16::MAX),
        changed_default: default_candidate_id != Some(candidate_id),
    })
}

fn cap_completion_score(
    candidate: &mut Candidate,
    typed_letters: usize,
    complete_score: Option<i32>,
    has_learning_preference: bool,
) {
    if candidate.code.chars().count() > typed_letters && !has_learning_preference {
        if let Some(score) = complete_score {
            candidate.score_q16 = candidate.score_q16.min(score.saturating_sub(1));
        }
    }
}

fn candidate_has_learning_preference(
    candidate: &Candidate,
    token_path: Option<&[LearningToken]>,
    context: &CandidateRankingContext<'_>,
) -> bool {
    if let Some(model) = context.user_context {
        if model.phrase_bonus_q16(&candidate.code, &candidate.text) > 0
            || model.word_preference_q16(&candidate.text) > 0
            || model.is_permanent_phrase(&candidate.code, &candidate.text)
        {
            return true;
        }
        return token_path.is_some_and(|tokens| {
            tokens.iter().any(|token| {
                model.word_preference_q16(&token.text) > 0
                    || model.phrase_bonus_q16(&token.code, &token.text) > 0
                    || model.is_permanent_phrase(&token.code, &token.text)
            })
        });
    }

    let Some(sink) = context.legacy_learning_sink else {
        return false;
    };
    let candidate_codes = [
        Some(candidate.code.as_str()),
        Some(context.raw_code),
        Some(context.canonical_code),
        context.legacy_code,
    ];
    if candidate_codes
        .into_iter()
        .flatten()
        .any(|code| sink.rank_bonus_q16(code, &candidate.text) > 0)
    {
        return true;
    }
    token_path.is_some_and(|tokens| {
        tokens.iter().any(|token| {
            sink.rank_bonus_q16(&token.code, &token.text) > 0
                || candidate_codes
                    .into_iter()
                    .flatten()
                    .any(|code| sink.rank_bonus_q16(code, &token.text) > 0)
        })
    })
}

fn make_snapshot(
    selected_text: &str,
    input: &InputBuffer,
    mut segments: Vec<yivacy_types::Segment>,
    candidates: Vec<Candidate>,
    status: SnapshotStatus,
    committed: Option<CommitResult>,
) -> Snapshot {
    let selected_utf16 = u32::try_from(selected_text.encode_utf16().count()).unwrap_or(u32::MAX);
    let segment_offset = u16::try_from(selected_text.chars().count()).unwrap_or(u16::MAX);
    for segment in &mut segments {
        segment.start = segment.start.saturating_add(segment_offset);
        segment.end = segment.end.saturating_add(segment_offset);
    }
    Snapshot {
        preedit: format!("{}{}", selected_text, input.as_string()),
        cursor_utf16: selected_utf16.saturating_add(input.cursor_utf16()),
        segments,
        candidates,
        status,
        committed,
    }
}

fn append_annotation(annotation: Option<&str>, label: &str) -> Option<String> {
    let mut labels = annotation
        .unwrap_or_default()
        .split(" · ")
        .filter(|item| !item.is_empty())
        .collect::<Vec<_>>();
    if !labels.contains(&label) {
        labels.push(label);
    }
    labels.sort_unstable();
    Some(labels.join(" · "))
}

fn append_correction_candidates(
    mut ranked: Vec<Candidate>,
    corrections: Vec<Candidate>,
    limit: usize,
) -> Vec<Candidate> {
    let normal_reservation = ranked.len().min(limit).min(2);
    let reservation = limit
        .saturating_sub(normal_reservation)
        .min(RESERVED_CORRECTION_CANDIDATE_SLOTS);
    let corrections: Vec<_> = corrections
        .into_iter()
        .filter(|candidate| {
            !ranked
                .iter()
                .any(|existing| candidate_path_key(existing) == candidate_path_key(candidate))
        })
        .take(reservation)
        .collect();
    if !corrections.is_empty() {
        ranked.truncate(limit.saturating_sub(corrections.len()));
        ranked.extend(corrections);
    } else {
        ranked.truncate(limit);
    }
    ranked
}

fn candidate_order(left: &Candidate, right: &Candidate) -> Ordering {
    right
        .score_q16
        .cmp(&left.score_q16)
        .then_with(|| right.code.chars().count().cmp(&left.code.chars().count()))
        .then_with(|| left.text.cmp(&right.text))
        .then_with(|| left.code.cmp(&right.code))
        .then_with(|| left.annotation.cmp(&right.annotation))
}

#[cfg(test)]
mod tests;
