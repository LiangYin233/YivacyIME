//! Portable engine/session composition loop.

use std::cmp::Ordering;
use std::collections::{btree_map::Entry, BTreeMap};
use std::sync::Arc;
use std::thread::{self, ThreadId};
use yivacy_dict::{built_in_entries, MemoryDictionary};
use yivacy_input::InputBuffer;
use yivacy_profile::InputProfile;
use yivacy_types::{
    Action, Candidate, CandidateSource, CommitResult, ErrorCode, HandleResult, LearningEvent,
    LearningSink, Snapshot, SnapshotStatus, YivacyError,
};

const MAX_CANDIDATES_PER_SNAPSHOT: usize = 64;
const RESERVED_CORRECTION_CANDIDATE_SLOTS: usize = yivacy_model::MAX_CORRECTION_CANDIDATES;
const CORRECTION_ANNOTATION: &str = "纠错";

/// Process-shared immutable dictionary and built-in profile registry.
#[derive(Clone)]
pub struct Engine {
    dictionary: Arc<MemoryDictionary>,
    octagram_model: Option<Arc<yivacy_model::OctagramModel>>,
    learning_sink: Option<Arc<dyn LearningSink>>,
    max_correction_edits: u8,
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
            max_correction_edits: 1,
        }
    }

    /// Sets the maximum number of adjacent-key substitutions per input.
    pub fn with_max_correction_edits(mut self, max_correction_edits: u8) -> Self {
        self.max_correction_edits = max_correction_edits.min(2);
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
    pub fn new_session(&self, profile_id: &str) -> Result<Session, YivacyError> {
        let profile = InputProfile::builtin(profile_id)?;
        Ok(Session {
            dictionary: Arc::clone(&self.dictionary),
            octagram_model: self.octagram_model.clone(),
            learning_sink: self.learning_sink.clone(),
            max_correction_edits: self.max_correction_edits,
            profile,
            owner_thread: thread::current().id(),
            input: InputBuffer::new(),
            timestamp_bucket: 0,
            next_candidate_id: 1,
            candidates_current: true,
            snapshot: Snapshot {
                revision: 0,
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
    profile: InputProfile,
    owner_thread: ThreadId,
    input: InputBuffer,
    timestamp_bucket: i64,
    next_candidate_id: u32,
    candidates_current: bool,
    snapshot: Snapshot,
}

impl Session {
    /// Returns the current immutable snapshot.
    pub fn snapshot(&self) -> &Snapshot {
        &self.snapshot
    }

    /// Returns the selected profile id.
    pub fn profile_id(&self) -> &str {
        &self.profile.id
    }

    /// Returns whether the candidate list belongs to the current input.
    pub fn candidates_current(&self) -> bool {
        self.candidates_current
    }

    /// Applies one action. Stale revisions leave the session unchanged.
    pub fn handle(
        &mut self,
        expected_revision: u64,
        action: Action,
    ) -> Result<HandleResult, YivacyError> {
        self.handle_with_candidate(expected_revision, action, None, true)
    }

    /// Applies a composition edit while retaining the previous candidate list.
    /// Candidate ranking is deferred until [`Session::refresh_candidates`].
    pub fn edit(
        &mut self,
        expected_revision: u64,
        action: Action,
    ) -> Result<HandleResult, YivacyError> {
        if !matches!(action, Action::Key(_) | Action::Backspace | Action::Delete) {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        self.handle_with_candidate(expected_revision, action, None, false)
    }

    /// Recomputes the candidate list for the current input revision.
    pub fn refresh_candidates(
        &mut self,
        expected_revision: u64,
    ) -> Result<HandleResult, YivacyError> {
        self.ensure_owner_thread()?;
        if expected_revision != self.snapshot.revision {
            return Err(YivacyError::new(ErrorCode::StaleSnapshot));
        }
        if self.input.is_empty() {
            return Ok(HandleResult {
                snapshot: self.snapshot.clone(),
                committed: None,
            });
        }

        let code = self.input.as_string();
        let segments = yivacy_model::best_segments(&self.dictionary, &code)?;
        let (candidates, next_candidate_id) = self.rank_candidates(
            &code,
            self.timestamp_bucket,
            self.next_candidate_id,
        )?;
        let next_revision = self
            .snapshot
            .revision
            .checked_add(1)
            .ok_or_else(|| YivacyError::new(ErrorCode::ResourceLimit))?;
        let snapshot = Snapshot {
            revision: next_revision,
            preedit: code,
            cursor_utf16: self.input.cursor_utf16(),
            segments,
            candidates,
            status: SnapshotStatus::CandidateVisible,
            committed: None,
        };
        self.next_candidate_id = next_candidate_id;
        self.candidates_current = true;
        self.snapshot = snapshot.clone();
        Ok(HandleResult {
            snapshot,
            committed: None,
        })
    }

    /// Applies a candidate commit as one state transition.
    fn handle_with_candidate(
        &mut self,
        expected_revision: u64,
        action: Action,
        forced_candidate_id: Option<u32>,
        refresh_candidates: bool,
    ) -> Result<HandleResult, YivacyError> {
        self.ensure_owner_thread()?;
        if expected_revision != self.snapshot.revision {
            return Err(YivacyError::new(ErrorCode::StaleSnapshot));
        }
        if matches!(action, Action::Commit) && !self.candidates_current {
            return Err(YivacyError::new(ErrorCode::StaleSnapshot));
        }

        let mut draft_input = self.input.clone();
        let mut next_candidate_id = self.next_candidate_id;
        let mut committed = None;
        let mut committed_is_correction = false;
        let code_before_action = self.snapshot.preedit.clone();
        let mut timestamp_bucket = self.timestamp_bucket;

        match action {
            Action::Key(stroke) => {
                draft_input.apply(&self.profile, &Action::Key(stroke))?;
                if stroke.timestamp_ms != 0 {
                    timestamp_bucket =
                        i64::try_from(stroke.timestamp_ms / 60_000).unwrap_or(i64::MAX);
                }
            }
            Action::Backspace | Action::Delete | Action::MoveCursor { .. } => {
                draft_input.apply(&self.profile, &action)?;
            }
            Action::Cancel | Action::Reset => {
                draft_input.clear();
            }
            Action::Commit => {
                if draft_input.is_empty() {
                    return Err(YivacyError::new(ErrorCode::NoComposition));
                }
                let input_code = draft_input.as_string();
                // The window owns the highlight, so a plain commit falls back to
                // the top-ranked candidate for the code; a click-commit arrives
                // as `forced_candidate_id`.
                let selected = forced_candidate_id
                    .and_then(|candidate_id| {
                        self.snapshot.candidates.iter().find(|candidate| {
                            candidate.id == candidate_id
                                && (candidate.code == input_code
                                    || has_annotation(candidate.annotation.as_deref(), "abbrev"))
                        })
                    })
                    .or_else(|| {
                        self.snapshot.candidates.iter().find(|candidate| {
                            !has_annotation(candidate.annotation.as_deref(), CORRECTION_ANNOTATION)
                                && (candidate.code == input_code
                                    || has_annotation(candidate.annotation.as_deref(), "abbrev"))
                        })
                    });
                if let Some(selected) = selected {
                    committed_is_correction =
                        has_annotation(selected.annotation.as_deref(), CORRECTION_ANNOTATION);
                    committed = Some(CommitResult {
                        text: selected.text.clone(),
                        source: selected.source,
                        candidate_id: selected.id,
                    });
                } else {
                    committed = Some(CommitResult {
                        text: input_code,
                        source: CandidateSource::Fallback,
                        candidate_id: next_candidate_id,
                    });
                    next_candidate_id = next_candidate_id
                        .checked_add(1)
                        .ok_or_else(|| YivacyError::new(ErrorCode::ResourceLimit))?;
                }
                draft_input.clear();
            }
        }

        let code = draft_input.as_string();
        let (segments, candidates, candidates_current) = if !refresh_candidates && !code.is_empty() {
            (
                self.snapshot.segments.clone(),
                self.snapshot.candidates.clone(),
                false,
            )
        } else if code.is_empty() {
            (Vec::new(), Vec::new(), true)
        } else if code == self.snapshot.preedit && self.candidates_current {
            (
                self.snapshot.segments.clone(),
                self.snapshot.candidates.clone(),
                true,
            )
        } else {
            let segments = yivacy_model::best_segments(&self.dictionary, &code)?;
            let (candidates, next_id) =
                self.rank_candidates(&code, timestamp_bucket, next_candidate_id)?;
            next_candidate_id = next_id;
            (segments, candidates, true)
        };
        let next_revision = self
            .snapshot
            .revision
            .checked_add(1)
            .ok_or_else(|| YivacyError::new(ErrorCode::ResourceLimit))?;
        let status = if draft_input.is_empty() {
            SnapshotStatus::Idle
        } else {
            SnapshotStatus::CandidateVisible
        };
        let snapshot = Snapshot {
            revision: next_revision,
            preedit: code,
            cursor_utf16: draft_input.cursor_utf16(),
            segments,
            candidates,
            status,
            committed: committed.clone(),
        };

        self.input = draft_input;
        self.timestamp_bucket = timestamp_bucket;
        self.next_candidate_id = next_candidate_id;
        self.candidates_current = candidates_current;
        self.snapshot = snapshot.clone();

        if !committed_is_correction {
            if let (Some(sink), Some(commit)) = (&self.learning_sink, &committed) {
                let _ = sink.record(LearningEvent::from_commit(
                    &self.profile.id,
                    code_before_action,
                    commit,
                    timestamp_bucket,
                ));
            }
        }

        Ok(HandleResult {
            snapshot,
            committed,
        })
    }

    fn rank_candidates(
        &self,
        code: &str,
        timestamp_bucket: i64,
        mut next_candidate_id: u32,
    ) -> Result<(Vec<Candidate>, u32), YivacyError> {
        let mut ranked = yivacy_model::exact_candidates(
            &self.dictionary,
            code,
            MAX_CANDIDATES_PER_SNAPSHOT,
        );
        ranked.extend(yivacy_model::beam_candidates_with_octagram(
            &self.dictionary,
            code,
            64,
            MAX_CANDIDATES_PER_SNAPSHOT,
            self.octagram_model.as_deref(),
        ));
        ranked.extend(yivacy_model::abbreviation_candidates(
            &self.dictionary,
            code,
            yivacy_model::MAX_PREFIX_ENTRIES,
        ));
        let mut prefixes = yivacy_model::prefix_candidates(
            &self.dictionary,
            code,
            yivacy_model::MAX_PREFIX_ENTRIES,
        );
        let complete_code_exists = !self.dictionary.lookup(code, 1).is_empty();
        for candidate in &mut prefixes {
            candidate.score_q16 = candidate
                .score_q16
                .saturating_sub(yivacy_model::PARTIAL_PREFIX_PENALTY_Q16);
            if complete_code_exists && candidate.code != code {
                candidate.score_q16 = candidate
                    .score_q16
                    .saturating_sub(yivacy_model::COMPLETE_CODE_EXTENSION_PENALTY_Q16);
            }
        }
        ranked.extend(prefixes);
        for candidate in &mut ranked {
            if !has_annotation(candidate.annotation.as_deref(), CORRECTION_ANNOTATION) {
                if let Some(sink) = &self.learning_sink {
                    let bonus = sink.rank_bonus_q16(
                        &self.profile.id,
                        &candidate.code,
                        &candidate.text,
                        timestamp_bucket,
                    );
                    candidate.score_q16 = candidate.score_q16.saturating_add(bonus);
                    if bonus > 0
                        && (candidate.annotation.is_none()
                            || has_annotation(
                                candidate.annotation.as_deref(),
                                yivacy_model::OCTAGRAM_ANNOTATION,
                            ))
                    {
                        candidate.annotation =
                            append_annotation(candidate.annotation.as_deref(), "user");
                    }
                }
            }
        }
        ranked = merge_candidates(ranked, code, MAX_CANDIDATES_PER_SNAPSHOT);
        let corrections = yivacy_model::correction_candidates_with_context(
            &self.dictionary,
            code,
            64,
            RESERVED_CORRECTION_CANDIDATE_SLOTS,
            self.max_correction_edits,
            None,
        );
        if ranked.is_empty() {
            ranked.push(Candidate {
                id: 0,
                text: code.to_owned(),
                code: code.to_owned(),
                source: CandidateSource::Fallback,
                score_q16: i32::MIN,
                annotation: None,
            });
        }
        ranked = append_correction_candidates(ranked, corrections, MAX_CANDIDATES_PER_SNAPSHOT);
        for candidate in &mut ranked {
            candidate.id = next_candidate_id;
            next_candidate_id = next_candidate_id
                .checked_add(1)
                .ok_or_else(|| YivacyError::new(ErrorCode::ResourceLimit))?;
        }
        Ok((ranked, next_candidate_id))
    }

    /// Commits a candidate only when both the observed revision and candidate id are current.
    pub fn commit_candidate(
        &mut self,
        expected_revision: u64,
        candidate_id: u32,
    ) -> Result<HandleResult, YivacyError> {
        self.ensure_owner_thread()?;
        if expected_revision != self.snapshot.revision {
            return Err(YivacyError::new(ErrorCode::StaleSnapshot));
        }
        if !self.candidates_current {
            return Err(YivacyError::new(ErrorCode::StaleSnapshot));
        }
        if !self
            .snapshot
            .candidates
            .iter()
            .any(|candidate| candidate.id == candidate_id)
        {
            return Err(YivacyError::new(ErrorCode::StaleSnapshot));
        }
        self.handle_with_candidate(expected_revision, Action::Commit, Some(candidate_id), true)
    }

    fn ensure_owner_thread(&self) -> Result<(), YivacyError> {
        if thread::current().id() != self.owner_thread {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        Ok(())
    }
}

fn merge_candidates(candidates: Vec<Candidate>, input_code: &str, limit: usize) -> Vec<Candidate> {
    let mut merged = BTreeMap::<String, (Candidate, bool, Option<i32>)>::new();
    for candidate in candidates {
        let committable = candidate.code == input_code
            || has_annotation(candidate.annotation.as_deref(), "abbrev");
        match merged.entry(candidate.text.clone()) {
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

fn has_annotation(annotation: Option<&str>, label: &str) -> bool {
    annotation.is_some_and(|annotation| annotation.split(" · ").any(|item| item == label))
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
    let reservation = limit.min(RESERVED_CORRECTION_CANDIDATE_SLOTS);
    let corrections: Vec<_> = corrections
        .into_iter()
        .filter(|candidate| {
            !ranked
                .iter()
                .any(|existing| existing.text == candidate.text)
        })
        .take(reservation)
        .collect();
    if !corrections.is_empty() {
        ranked.truncate(limit.saturating_sub(reservation));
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
