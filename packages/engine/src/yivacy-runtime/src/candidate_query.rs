//! Isolated candidate work prepared by the session owner and evaluated off-thread.

#[cfg(feature = "benchmark-timings")]
use crate::CandidateStageTimings;
use crate::Session;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use yivacy_types::{HandleResult, Snapshot, SnapshotStatus, YivacyError};

pub struct CandidateQuery {
    draft: Session,
    cancellation: Arc<AtomicBool>,
}

pub struct CandidateQueryResult {
    draft: Session,
    cancellation: Arc<AtomicBool>,
}

impl CandidateQuery {
    pub fn run(mut self) -> Result<Option<CandidateQueryResult>, YivacyError> {
        // This is a private query copy, not the live thread-owned session.
        self.draft.owner_thread = std::thread::current().id();
        if self
            .draft
            .refresh_candidates_cancellable(&self.cancellation)?
            .is_none()
        {
            return Ok(None);
        }
        Ok(Some(CandidateQueryResult {
            draft: self.draft,
            cancellation: self.cancellation,
        }))
    }
}

impl Session {
    pub fn candidate_query_pending(&self) -> bool {
        self.refresh_cancellation
            .as_ref()
            .is_some_and(|token| !token.load(Ordering::Acquire))
    }

    pub fn prepare_candidate_query(
        &mut self,
        cancellation: Arc<AtomicBool>,
    ) -> Result<CandidateQuery, YivacyError> {
        self.ensure_owner_thread()?;
        if let Some(previous) = self.refresh_cancellation.replace(Arc::clone(&cancellation)) {
            previous.store(true, Ordering::Release);
        }
        Ok(CandidateQuery {
            cancellation,
            draft: Session {
                instance: self.instance,
                revision: self.revision,
                refresh_cancellation: None,
                dictionary: Arc::clone(&self.dictionary),
                extension_resources: Arc::clone(&self.extension_resources),
                extension_config: self.extension_config,
                octagram_model: self.octagram_model.clone(),
                learning_sink: self.learning_sink.clone(),
                max_correction_edits: self.max_correction_edits,
                user_context_weight_percent: self.user_context_weight_percent,
                boundary_penalty_units: self.boundary_penalty_units,
                owner_thread: self.owner_thread,
                input: self.input.clone(),
                selected_text: self.selected_text.clone(),
                selected_code: self.selected_code.clone(),
                selection_history: self.selection_history.clone(),
                candidate_paths: BTreeMap::new(),
                analysis_cache: self.analysis_cache.clone(),
                next_candidate_id: self.next_candidate_id,
                candidates_current: false,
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
            },
        })
    }

    pub fn apply_candidate_query(
        &mut self,
        result: CandidateQueryResult,
    ) -> Result<Option<HandleResult>, YivacyError> {
        self.ensure_owner_thread()?;
        let Some(draft) = self.accept_candidate_query(result) else {
            return Ok(None);
        };
        self.next_candidate_id = draft.next_candidate_id;
        self.candidate_paths = draft.candidate_paths;
        self.analysis_cache = draft.analysis_cache;
        self.candidates_current = true;
        #[cfg(feature = "benchmark-timings")]
        {
            self.last_candidate_timings = draft.last_candidate_timings;
        }
        self.snapshot = draft.snapshot;
        Ok(Some(HandleResult {
            snapshot: self.snapshot.clone(),
            committed: None,
        }))
    }

    pub fn apply_candidate_query_with_suffix(
        &mut self,
        result: CandidateQueryResult,
        suffix: &str,
    ) -> Result<Option<HandleResult>, YivacyError> {
        self.ensure_owner_thread()?;
        let Some(mut draft) = self.accept_candidate_query(result) else {
            return Ok(None);
        };

        let applied = draft.commit_with_suffix(suffix)?;
        *self = draft;
        Ok(Some(applied))
    }

    fn accept_candidate_query(&mut self, result: CandidateQueryResult) -> Option<Session> {
        let CandidateQueryResult {
            mut draft,
            cancellation,
        } = result;
        if cancellation.load(Ordering::Acquire)
            || draft.instance != self.instance
            || draft.revision != self.revision
        {
            return None;
        }
        // A finished query must permit a retry even if its pending commit fails.
        self.refresh_cancellation = None;
        draft.owner_thread = self.owner_thread;
        Some(draft)
    }
}
