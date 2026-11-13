//! Isolated candidate work prepared by the session owner and evaluated off-thread.

use crate::candidates::{CandidateComputation, CandidateInput};
use crate::{Engine, Session};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use yivacy_types::{HandleResult, YivacyError};

pub struct CandidateQuery {
    engine: Engine,
    input: CandidateInput,
    instance: u64,
    revision: u64,
    cancellation: Arc<AtomicBool>,
}

pub struct CandidateQueryResult {
    computation: CandidateComputation,
    instance: u64,
    revision: u64,
    cancellation: Arc<AtomicBool>,
}

impl CandidateQuery {
    pub fn run(self) -> Result<Option<CandidateQueryResult>, YivacyError> {
        let Some(computation) = self.engine.compute(&self.input, Some(&self.cancellation))? else {
            return Ok(None);
        };
        Ok(Some(CandidateQueryResult {
            computation,
            instance: self.instance,
            revision: self.revision,
            cancellation: self.cancellation,
        }))
    }
}

impl Session {
    pub fn prepare_candidate_query(
        &mut self,
        cancellation: Arc<AtomicBool>,
    ) -> Result<CandidateQuery, YivacyError> {
        self.ensure_owner_thread()?;
        if let Some(previous) = self.refresh_cancellation.replace(Arc::clone(&cancellation)) {
            previous.store(true, Ordering::Release);
        }
        Ok(CandidateQuery {
            engine: self.engine.clone(),
            input: self.candidate_input(self.input.as_string(), &self.selection_history),
            instance: self.instance,
            revision: self.revision,
            cancellation,
        })
    }

    pub fn apply_candidate_query(
        &mut self,
        result: CandidateQueryResult,
    ) -> Result<Option<HandleResult>, YivacyError> {
        self.ensure_owner_thread()?;
        let Some(computation) = self.accept_candidate_query(result) else {
            return Ok(None);
        };
        Ok(Some(self.finish_candidate_computation(computation)?))
    }

    pub(super) fn finish_candidate_computation(
        &mut self,
        computation: CandidateComputation,
    ) -> Result<HandleResult, YivacyError> {
        let Some(text) = self.pending_text.take() else {
            return Ok(self.apply_candidates(computation, None));
        };
        match self.commit_computed_candidates(computation, &text) {
            Ok(applied) => Ok(applied),
            Err(error) => {
                if error.code() != yivacy_types::ErrorCode::ResourceLimit {
                    self.pending_text = Some(text);
                }
                Err(error)
            }
        }
    }

    fn accept_candidate_query(
        &mut self,
        result: CandidateQueryResult,
    ) -> Option<CandidateComputation> {
        if result.cancellation.load(Ordering::Acquire)
            || result.instance != self.instance
            || result.revision != self.revision
        {
            return None;
        }
        // A finished query must permit a retry even if its pending commit fails.
        self.refresh_cancellation = None;
        Some(result.computation)
    }
}
