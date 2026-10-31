//! Isolated candidate work prepared by the session owner and evaluated off-thread.

use crate::candidates::{CandidateComputation, CandidateContext, CandidateInput};
use crate::Session;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use yivacy_types::{HandleResult, YivacyError};

pub struct CandidateQuery {
    context: CandidateContext,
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
        let Some(computation) = self
            .context
            .compute(&self.input, Some(&self.cancellation))?
        else {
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
            context: self.candidate_context(),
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
        Ok(Some(self.apply_candidates(computation, None)))
    }

    pub fn apply_candidate_query_with_suffix(
        &mut self,
        result: CandidateQueryResult,
        suffix: &str,
    ) -> Result<Option<HandleResult>, YivacyError> {
        self.ensure_owner_thread()?;
        let Some(computation) = self.accept_candidate_query(result) else {
            return Ok(None);
        };
        self.commit_computed_candidates(computation, suffix)
            .map(Some)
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
