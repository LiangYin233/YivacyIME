//! Partial and full candidate selection with commit learning signals.

use super::candidate_merge::has_annotation;
use super::extensions::{CandidateMetadata, LearningPolicy};
use super::session::{is_cancelled, make_snapshot, PartialSelection, Session};
use std::collections::BTreeMap;
#[cfg(test)]
use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;
use yivacy_dict::{DictionaryEntryView, MemoryDictionary};
use yivacy_rules::ENGINE_RULES;
use yivacy_types::{
    Candidate, CandidateSource, CommitResult, ErrorCode, HandleResult, LearningEvent,
    LearningSelectionSignal, LearningSink, LearningToken, SnapshotStatus, YivacyError,
    MAX_COMMIT_UTF16, MAX_PREEDIT_UTF16,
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
            || has_annotation(
                candidate.annotation.as_deref(),
                ENGINE_RULES.runtime.correction_annotation,
            )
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
        && !has_annotation(
            candidate.annotation.as_deref(),
            ENGINE_RULES.runtime.correction_annotation,
        )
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
            && !has_annotation(
                candidate.annotation.as_deref(),
                ENGINE_RULES.runtime.correction_annotation,
            )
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

pub(super) fn record_candidate_learning(
    sink: Option<&dyn LearningSink>,
    code: Option<String>,
    commit: Option<&CommitResult>,
    metadata: CandidateMetadata,
    selection_signals: Vec<LearningSelectionSignal>,
    permanent: bool,
    committed_is_correction: bool,
) {
    if metadata.learning_policy == LearningPolicy::Skip || committed_is_correction {
        return;
    }
    let (Some(sink), Some(code), Some(commit)) = (sink, code, commit) else {
        return;
    };
    let mut event = LearningEvent::from_commit_with_tokens(code, commit, metadata.token_path);
    event.text = metadata.canonical_text;
    event.selection_signals = selection_signals;
    event.permanent = permanent;
    let _ = sink.record(event);
}

impl Session {
    pub(super) fn candidate_metadata(
        &self,
        candidate_id: u32,
    ) -> Result<&CandidateMetadata, YivacyError> {
        self.candidate_paths
            .get(&candidate_id)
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
        let candidate = self
            .snapshot
            .candidates
            .iter()
            .find(|candidate| candidate.id == candidate_id)
            .cloned()
            .ok_or_else(|| YivacyError::new(ErrorCode::CandidateOutOfRange))?;
        let candidate_metadata = self.candidate_metadata(candidate.id)?;
        let selection_signal =
            candidate_selection_signal(&self.snapshot.candidates, candidate.id, self.input.len())
                .expect("selected candidate is in the current candidate list");
        let committed_is_correction = (candidate.source == CandidateSource::Dictionary
            && has_annotation(
                candidate.annotation.as_deref(),
                ENGINE_RULES.runtime.correction_annotation,
            ))
            || self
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
        let selected_utf16 = self.selected_text.encode_utf16().count();
        let candidate_utf16 = candidate.text.encode_utf16().count();
        let limit_exceeded = if draft_input.is_empty() {
            selected_utf16 + candidate_utf16 + commit_suffix.encode_utf16().count()
                > MAX_COMMIT_UTF16
        } else {
            selected_utf16 + candidate_utf16 + draft_input.as_string().encode_utf16().count()
                > MAX_PREEDIT_UTF16
        };
        if limit_exceeded {
            return Err(YivacyError::new(ErrorCode::ResourceLimit));
        }
        let original_code = format!("{}{}", self.selected_code, self.input.as_string());
        let mut learning_token_path: Vec<_> = self
            .selection_history
            .iter()
            .flat_map(|selection| selection.token_path.clone())
            .collect();
        learning_token_path.extend(candidate_metadata.token_path.iter().cloned());
        let mut learning_selection_signals: Vec<_> = self
            .selection_history
            .iter()
            .map(|selection| selection.selection_signal)
            .collect();
        learning_selection_signals.push(selection_signal);
        let skip_learning = candidate_metadata.learning_policy == LearningPolicy::Skip
            || self
                .selection_history
                .iter()
                .any(|selection| selection.learning_policy == LearningPolicy::Skip);
        let canonical_learning_text = format!(
            "{}{}",
            self.selection_history
                .iter()
                .map(|selection| selection.canonical_text.as_str())
                .collect::<String>(),
            candidate_metadata.canonical_text,
        );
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
                text: format!("{}{}{}", self.selected_text, candidate.text, commit_suffix),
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
                canonical_text: candidate_metadata.canonical_text.clone(),
                rendered_text: candidate.text.clone(),
                code: consumed_code,
                source: candidate.source,
                candidate_id: candidate.id,
                token_path: candidate_metadata.token_path.clone(),
                learning_policy: candidate_metadata.learning_policy,
                selection_signal,
                is_correction: candidate.source == CandidateSource::Dictionary
                    && has_annotation(
                        candidate.annotation.as_deref(),
                        ENGINE_RULES.runtime.correction_annotation,
                    ),
            });
            let suffix = draft_input.as_string();
            let ranked = if refresh {
                let (ranked, analysis) = self.rank_candidates(
                    &suffix,
                    next_candidate_id,
                    &selection_history,
                    self.analysis_cache.as_deref(),
                )?;
                analysis_update = analysis;
                Some(ranked)
            } else {
                None
            };
            #[cfg(feature = "benchmark-timings")]
            {
                if let Some(ranked) = &ranked {
                    self.last_candidate_timings = ranked.timings;
                }
            }
            let (segments, candidates, paths) = if let Some(ranked) = ranked {
                next_candidate_id = ranked.next_candidate_id;
                (ranked.segments, ranked.candidates, ranked.candidate_paths)
            } else {
                (Vec::new(), Vec::new(), BTreeMap::new())
            };
            (
                selected_text,
                selected_code,
                selection_history,
                segments,
                candidates,
                paths,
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
        self.candidates_current = commit.is_some() || refresh;
        if let Some(analysis) = analysis_update {
            self.analysis_cache = Some(std::sync::Arc::new(analysis));
        } else if self.input.is_empty() {
            self.analysis_cache = None;
        }
        self.input_changed();
        self.snapshot = snapshot.clone();

        record_candidate_learning(
            self.learning_sink.as_deref(),
            commit.as_ref().map(|_| original_code),
            commit.as_ref(),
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
            committed: commit,
        })
    }
}
