//! Portable engine/session composition loop.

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

/// Process-shared immutable dictionary and built-in profile registry.
#[derive(Clone)]
pub struct Engine {
    dictionary: Arc<MemoryDictionary>,
    context_model: Option<Arc<yivacy_model::ContextModel>>,
    learning_sink: Option<Arc<dyn LearningSink>>,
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
            context_model: None,
            learning_sink: None,
        }
    }

    /// Attaches a non-blocking commit sink used by local learning storage.
    pub fn with_learning_sink<S>(mut self, sink: Arc<S>) -> Self
    where
        S: LearningSink + 'static,
    {
        self.learning_sink = Some(sink);
        self
    }

    /// Opens one verified `.yvp` pack as an immutable engine snapshot.
    pub fn from_pack_file(path: &std::path::Path) -> Result<Self, YivacyError> {
        Ok(Self::with_dictionary(yivacy_pack::load_file(path)?))
    }

    /// Opens one verified `.yvp` pack and checks its profile tag.
    pub fn from_pack_file_for_profile(
        profile_id: &str,
        path: &std::path::Path,
    ) -> Result<Self, YivacyError> {
        InputProfile::builtin(profile_id)?;
        Ok(Self::with_dictionary(yivacy_pack::load_file_for_profile(
            profile_id, path,
        )?))
    }

    /// Opens the first verified pack in priority order for rollback-safe startup.
    pub fn from_pack_paths(paths: &[&std::path::Path]) -> Result<Self, YivacyError> {
        Ok(Self::with_dictionary(yivacy_pack::load_with_fallback(
            paths,
        )?))
    }

    /// Opens the first verified pack for a specific profile in priority order.
    pub fn from_pack_paths_for_profile(
        profile_id: &str,
        paths: &[&std::path::Path],
    ) -> Result<Self, YivacyError> {
        InputProfile::builtin(profile_id)?;
        Ok(Self::with_dictionary(
            yivacy_pack::load_with_fallback_for_profile(profile_id, paths)?,
        ))
    }

    /// Opens one session per TSF document context, pinned to the caller thread.
    pub fn new_session(&self, profile_id: &str) -> Result<Session, YivacyError> {
        let profile = InputProfile::builtin(profile_id)?;
        Ok(Session {
            dictionary: Arc::clone(&self.dictionary),
            context_model: self.context_model.clone(),
            learning_sink: self.learning_sink.clone(),
            profile,
            owner_thread: thread::current().id(),
            input: InputBuffer::new(),
            timestamp_bucket: 0,
            revision: 0,
            next_candidate_id: 1,
            candidates: Vec::new(),
            candidate_code: String::new(),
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
#[derive(Clone)]
pub struct Session {
    dictionary: Arc<MemoryDictionary>,
    learning_sink: Option<Arc<dyn LearningSink>>,
    context_model: Option<Arc<yivacy_model::ContextModel>>,
    profile: InputProfile,
    owner_thread: ThreadId,
    input: InputBuffer,
    timestamp_bucket: i64,
    revision: u64,
    next_candidate_id: u32,
    candidates: Vec<Candidate>,
    candidate_code: String,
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

    /// Applies one action. Stale revisions leave the session unchanged.
    pub fn handle(
        &mut self,
        expected_revision: u64,
        action: Action,
    ) -> Result<HandleResult, YivacyError> {
        self.handle_with_candidate(expected_revision, action, None)
    }

    /// Applies a candidate commit as one state transition.
    fn handle_with_candidate(
        &mut self,
        expected_revision: u64,
        action: Action,
        forced_candidate_id: Option<u32>,
    ) -> Result<HandleResult, YivacyError> {
        self.ensure_owner_thread()?;
        if expected_revision != self.revision {
            return Err(YivacyError::new(ErrorCode::StaleSnapshot));
        }

        let mut draft_input = self.input.clone();
        let mut draft_candidates = self.candidates.clone();
        let mut next_candidate_id = self.next_candidate_id;
        let mut committed = None;
        let code_before_action = self.input.as_string();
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
                draft_candidates.clear();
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
                        draft_candidates.iter().find(|candidate| {
                            candidate.id == candidate_id
                                && (candidate.code == input_code
                                    || candidate.annotation.as_deref() == Some("abbrev"))
                        })
                    })
                    .or_else(|| {
                        draft_candidates.iter().find(|candidate| {
                            candidate.code == input_code
                                || candidate.annotation.as_deref() == Some("abbrev")
                        })
                    });
                if let Some(selected) = selected {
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
                draft_candidates.clear();
            }
        }

        let code = draft_input.as_string();
        if code.is_empty() {
            draft_candidates.clear();
        }
        let mut candidate_code = self.candidate_code.clone();
        if code.is_empty() {
            candidate_code.clear();
        }
        let segments = yivacy_model::best_segments(&self.dictionary, &code)?;

        let candidate_set_matches_code = candidate_code == code;
        if !code.is_empty() && !candidate_set_matches_code {
            let mut ranked = yivacy_model::exact_candidates(
                &self.dictionary,
                &code,
                MAX_CANDIDATES_PER_SNAPSHOT,
            );
            if ranked.is_empty() {
                ranked = yivacy_model::beam_candidates_with_context(
                    &self.dictionary,
                    &code,
                    64,
                    MAX_CANDIDATES_PER_SNAPSHOT,
                    self.context_model.as_deref(),
                );
            }
            if ranked.is_empty() {
                ranked = yivacy_model::abbreviation_candidates(
                    &self.dictionary,
                    &code,
                    yivacy_model::MAX_PREFIX_ENTRIES,
                );
            }
            if ranked.is_empty() {
                ranked = yivacy_model::prefix_candidates(
                    &self.dictionary,
                    &code,
                    yivacy_model::MAX_PREFIX_ENTRIES,
                );
            }
            for candidate in &mut ranked {
                if let Some(sink) = &self.learning_sink {
                    let bonus = sink.rank_bonus_q16(
                        &self.profile.id,
                        &candidate.code,
                        &candidate.text,
                        timestamp_bucket,
                    );
                    candidate.score_q16 = candidate.score_q16.saturating_add(bonus);
                    if bonus > 0 {
                        candidate.annotation = Some("user".to_owned());
                    }
                }
            }
            ranked.sort_by(|left, right| {
                right
                    .score_q16
                    .cmp(&left.score_q16)
                    .then_with(|| right.code.chars().count().cmp(&left.code.chars().count()))
                    .then_with(|| left.text.cmp(&right.text))
                    .then_with(|| left.code.cmp(&right.code))
            });
            for candidate in &mut ranked {
                candidate.id = next_candidate_id;
                next_candidate_id = next_candidate_id
                    .checked_add(1)
                    .ok_or_else(|| YivacyError::new(ErrorCode::ResourceLimit))?;
            }
            if ranked.is_empty() {
                ranked.push(Candidate {
                    id: next_candidate_id,
                    text: code.clone(),
                    code: code.clone(),
                    source: CandidateSource::Fallback,
                    score_q16: i32::MIN,
                    annotation: None,
                });
                next_candidate_id = next_candidate_id
                    .checked_add(1)
                    .ok_or_else(|| YivacyError::new(ErrorCode::ResourceLimit))?;
            }
            draft_candidates = ranked;
            candidate_code = code.clone();
        }

        if committed.is_some() {
            draft_candidates.clear();
            candidate_code.clear();
        }
        let next_revision = self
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
            candidates: draft_candidates.clone(),
            status,
            committed: committed.clone(),
        };

        self.input = draft_input;
        self.timestamp_bucket = timestamp_bucket;
        self.candidates = draft_candidates;
        self.candidate_code = candidate_code;
        self.next_candidate_id = next_candidate_id;
        self.revision = next_revision;
        self.snapshot = snapshot.clone();

        if let (Some(sink), Some(commit)) = (&self.learning_sink, &committed) {
            let _ = sink.record(LearningEvent {
                profile_id: self.profile.id.clone(),
                code: code_before_action,
                text: commit.text.clone(),
                source: commit.source,
                timestamp_bucket,
            });
        }

        Ok(HandleResult {
            snapshot,
            committed,
        })
    }

    /// Commits a candidate only when both the observed revision and candidate id are current.
    pub fn commit_candidate(
        &mut self,
        expected_revision: u64,
        candidate_id: u32,
    ) -> Result<HandleResult, YivacyError> {
        self.ensure_owner_thread()?;
        if expected_revision != self.revision {
            return Err(YivacyError::new(ErrorCode::StaleSnapshot));
        }
        if !self
            .candidates
            .iter()
            .any(|candidate| candidate.id == candidate_id)
        {
            return Err(YivacyError::new(ErrorCode::StaleSnapshot));
        }
        self.handle_with_candidate(expected_revision, Action::Commit, Some(candidate_id))
    }

    fn ensure_owner_thread(&self) -> Result<(), YivacyError> {
        if thread::current().id() != self.owner_thread {
            return Err(YivacyError::new(ErrorCode::InvalidHandle));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
