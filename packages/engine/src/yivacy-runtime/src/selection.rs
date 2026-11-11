//! Partial and full candidate selection with commit learning signals.

use yivacy_types::CandidateAttribute;

#[cfg(test)]
use super::candidates::CandidateMetadata;
use super::candidates::{
    take_candidate_id, CandidateBatchView, CandidateComputation, CandidateLearning,
};
use super::extensions::LearningPolicy;
use super::session::{is_cancelled, make_snapshot, PartialSelection, Session};
use std::collections::BTreeMap;
#[cfg(test)]
use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;
use yivacy_dict::{DictionaryEntryView, MemoryDictionary};
use yivacy_types::{
    Candidate, CandidateSource, CommitResult, ErrorCode, HandleResult, LearningEvent,
    LearningSelectionSignal, LearningToken, SnapshotStatus, YivacyError, MAX_COMMIT_UTF16,
    MAX_PREEDIT_UTF16,
};

/// Resolves authoritative readings once per homophone bucket during a refresh.
pub(super) struct CandidateReadingCache<'a> {
    dictionary: &'a MemoryDictionary,
    buckets: BTreeMap<String, BTreeMap<&'a str, Option<DictionaryEntryView<'a>>>>,
    #[cfg(feature = "benchmark-timings")]
    pub(super) bucket_scans: u64,
    #[cfg(feature = "benchmark-timings")]
    pub(super) rows_scanned: u64,
}

impl<'a> CandidateReadingCache<'a> {
    pub(super) fn new(dictionary: &'a MemoryDictionary) -> Self {
        Self {
            dictionary,
            buckets: BTreeMap::new(),
            #[cfg(feature = "benchmark-timings")]
            bucket_scans: 0,
            #[cfg(feature = "benchmark-timings")]
            rows_scanned: 0,
        }
    }

    pub(super) fn path(
        &mut self,
        candidate: &Candidate,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<LearningToken>> {
        if candidate.source != CandidateSource::Dictionary
            || candidate
                .attributes
                .contains(&CandidateAttribute::Correction)
        {
            return Some(Vec::new());
        }
        if !self.buckets.contains_key(&candidate.code) {
            let mut readings = BTreeMap::<&str, Option<DictionaryEntryView<'a>>>::new();
            #[cfg(feature = "benchmark-timings")]
            {
                self.bucket_scans += 1;
            }
            for entry in self.dictionary.lookup(&candidate.code, usize::MAX) {
                if is_cancelled(cancellation) {
                    return None;
                }
                #[cfg(feature = "benchmark-timings")]
                {
                    self.rows_scanned += 1;
                }
                if !entry.reading_is_authoritative() {
                    continue;
                }
                readings
                    .entry(entry.text())
                    .and_modify(|current| {
                        if current
                            .as_ref()
                            .is_some_and(|existing| !existing.syllables().eq(entry.syllables()))
                        {
                            *current = None;
                        }
                    })
                    .or_insert(Some(entry));
            }
            self.buckets.insert(candidate.code.clone(), readings);
        }
        let reading = self.buckets[&candidate.code]
            .get(candidate.text.as_str())
            .and_then(Option::as_ref)
            .map(|entry| entry.syllables().map(str::to_owned).collect())
            .unwrap_or_default();
        Some(vec![LearningToken {
            code: candidate.code.clone(),
            text: candidate.text.clone(),
            reading,
        }])
    }
}

#[cfg(test)]
pub(super) fn candidate_learning_path(
    candidate: &Candidate,
    dictionary: &MemoryDictionary,
) -> Vec<LearningToken> {
    if candidate.source == CandidateSource::Dictionary
        && !candidate
            .attributes
            .contains(&CandidateAttribute::Correction)
    {
        let mut readings = dictionary
            .lookup(&candidate.code, usize::MAX)
            .filter(|entry| entry.text() == candidate.text && entry.reading_is_authoritative())
            .map(|entry| entry.syllables().map(str::to_owned).collect::<Vec<_>>())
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

pub(super) fn selected_token_context(selections: &[PartialSelection]) -> Vec<LearningToken> {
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

pub(super) fn default_commit_candidate(
    candidates: &[Candidate],
    input_code_len: usize,
) -> Option<&Candidate> {
    candidates.iter().find(|candidate| {
        usize::from(candidate.consumed_code_len) == input_code_len
            && candidate.source != CandidateSource::Generated
            && !candidate
                .attributes
                .contains(&CandidateAttribute::Correction)
    })
}

pub(super) fn candidate_selection_signal(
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
                !candidate
                    .attributes
                    .contains(&CandidateAttribute::Correction)
            })
        })
        .map(|candidate| candidate.id);
    Some(LearningSelectionSignal {
        rank: u16::try_from(rank).unwrap_or(u16::MAX),
        changed_default: default_candidate_id != Some(candidate_id),
    })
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

impl Session {
    pub(super) fn commit_default_candidate(
        &mut self,
        extension_mode: bool,
        suffix: &str,
    ) -> Result<HandleResult, YivacyError> {
        let prepared = self.prepare_default_commit(extension_mode, self.candidate_batch_view())?;
        self.finish_commit(prepared, suffix)
    }

    fn candidate_batch_view(&self) -> CandidateBatchView<'_> {
        self.candidate_learning.view(&self.snapshot.candidates)
    }

    fn prepare_default_commit(
        &self,
        extension_mode: bool,
        view: CandidateBatchView<'_>,
    ) -> Result<PreparedCommit, YivacyError> {
        if self.input.is_empty() && self.selected_text.is_empty() {
            return Err(YivacyError::new(ErrorCode::NoComposition));
        }
        let candidate = if extension_mode {
            view.candidates().first()
        } else {
            default_commit_candidate(view.candidates(), self.input.len())
        };
        let selection = if let Some(candidate) = candidate {
            CommitSelection::Candidate(candidate)
        } else if self.input.is_empty() {
            CommitSelection::SelectedText
        } else {
            CommitSelection::RawInput
        };
        self.prepare_commit(selection, view)
    }

    pub(super) fn commit_computed_candidates(
        &mut self,
        computation: CandidateComputation,
        suffix: &str,
    ) -> Result<HandleResult, YivacyError> {
        let extension_mode = self.is_extension_mode();
        let view = computation.batch.view();
        if extension_mode && view.candidates().is_empty() {
            return Ok(self.apply_candidates(computation, None));
        }
        let prepared = self.prepare_default_commit(extension_mode, view)?;
        let result = self.finish_commit(prepared, suffix)?;
        #[cfg(feature = "benchmark-timings")]
        {
            self.last_candidate_timings = computation.batch.timings;
        }
        Ok(result)
    }

    pub(super) fn commit_literal_text(
        &mut self,
        text: String,
        suffix: &str,
    ) -> Result<HandleResult, YivacyError> {
        if text.is_empty() {
            return Err(YivacyError::new(ErrorCode::InvalidInput));
        }
        let prepared = self.prepare_commit(
            CommitSelection::LiteralText(text),
            self.candidate_batch_view(),
        )?;
        self.finish_commit(prepared, suffix)
    }

    fn prepare_commit(
        &self,
        selection: CommitSelection<'_>,
        view: CandidateBatchView<'_>,
    ) -> Result<PreparedCommit, YivacyError> {
        let mut next_candidate_id = view.next_id();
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
        let history_correction = self.selection_history.iter().any(|step| step.is_correction);
        let mut is_correction = false;
        let mut token_path = Vec::new();
        let commit = match selection {
            CommitSelection::Candidate(candidate) => {
                let (metadata, signal) = view.selection_learning(candidate.id, self.input.len())?;
                selection_signals.push(signal);
                skip_learning |= metadata.learning_policy == LearningPolicy::Skip;
                canonical_text.push_str(&metadata.canonical_text);
                is_correction = (candidate.source == CandidateSource::Dictionary
                    && candidate
                        .attributes
                        .contains(&CandidateAttribute::Correction))
                    || history_correction;
                if !is_correction {
                    token_path.extend(
                        self.selection_history
                            .iter()
                            .flat_map(|step| step.token_path.iter().cloned())
                            .chain(metadata.token_path.iter().cloned()),
                    );
                }
                CommitResult {
                    text: format!("{}{}", self.selected_text, candidate.text),
                    source: candidate.source,
                    candidate_id: candidate.id,
                }
            }
            CommitSelection::SelectedText => {
                is_correction = history_correction;
                if !is_correction {
                    token_path.extend(
                        self.selection_history
                            .iter()
                            .flat_map(|step| step.token_path.iter().cloned()),
                    );
                }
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
        self.candidate_learning = CandidateLearning::new(prepared.next_candidate_id);
        self.analysis_cache = None;
        self.candidates_current = true;
        let committed = Some(prepared.commit);
        let snapshot = make_snapshot(
            &self.selected_text,
            &self.input,
            Vec::new(),
            Vec::new(),
            SnapshotStatus::Idle,
            committed.clone(),
        );
        self.input_changed();
        // This snapshot carries `committed`, so it is assigned directly rather
        // than through `publish()`, which always reports no commit.
        self.snapshot = snapshot.clone();
        if let (Some(sink), Some(event)) = (
            self.engine.learning_sink.as_deref(),
            prepared.learning_event,
        ) {
            let _ = sink.record(event);
        }
        Ok(HandleResult {
            snapshot,
            committed,
        })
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
    pub fn select_candidate_deferred_with_suffix(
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
        let view = self.candidate_batch_view();
        let candidate = view
            .candidates()
            .iter()
            .find(|candidate| candidate.id == candidate_id)
            .ok_or_else(|| YivacyError::new(ErrorCode::CandidateOutOfRange))?;
        let remaining_len = self.input.len();
        let consumed_len = usize::from(candidate.consumed_code_len);
        if consumed_len == 0 || consumed_len > remaining_len {
            return Err(YivacyError::new(ErrorCode::CandidateOutOfRange));
        }

        if consumed_len == remaining_len {
            let prepared = self.prepare_commit(CommitSelection::Candidate(candidate), view)?;
            return self.finish_commit(prepared, commit_suffix);
        }

        let (candidate_metadata, selection_signal) =
            view.selection_learning(candidate.id, remaining_len)?;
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
        self.input = draft_input;
        self.selected_text = selected_text;
        self.selected_code = selected_code;
        self.selection_history = selection_history;
        self.input_changed();
        if let Some(result) = computation {
            return Ok(self.apply_candidates(result, Some(SnapshotStatus::CandidateVisible)));
        }
        let snapshot = make_snapshot(
            &self.selected_text,
            &self.input,
            Vec::new(),
            Vec::new(),
            SnapshotStatus::CandidateVisible,
            None,
        );
        self.candidate_learning.clear();
        self.candidates_current = false;
        Ok(self.publish(snapshot))
    }
}
