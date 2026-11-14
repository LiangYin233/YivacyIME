//! Candidate refresh, batch bookkeeping, and presentation supplements.

#[cfg(feature = "benchmark-timings")]
use super::engine::CandidateStageTimings;
use super::engine::Engine;
use super::extensions::{CandidateTextConverter, LearningPolicy, ModeMatch};
use super::selection::{candidate_selection_signal, selected_token_context};
use super::session::{derive_status, is_cancelled, PartialSelection, Session};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_model::RefreshedCandidate;
use yivacy_rules::OpenCcProfile;
use yivacy_types::{
    Candidate, CandidateSource, ErrorCode, HandleResult, LearningSelectionSignal, LearningToken,
    Segment, SnapshotStatus, YivacyError, MAX_COMMIT_UTF16,
};

pub(super) struct CandidateInput {
    code: String,
    selection_history: Vec<PartialSelection>,
    analysis_cache: Option<Arc<yivacy_model::SegmentationAnalysis>>,
    next_candidate_id: u32,
}

pub(super) struct CandidateComputation {
    pub(super) batch: CandidateBatch,
    analysis_cache: Option<Arc<yivacy_model::SegmentationAnalysis>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CandidateMetadata {
    pub(super) canonical_text: String,
    pub(super) token_path: Vec<LearningToken>,
    pub(super) learning_policy: LearningPolicy,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CandidateLearning {
    by_id: BTreeMap<u32, CandidateMetadata>,
    next_id: u32,
}

impl CandidateLearning {
    pub(super) fn new(next_id: u32) -> Self {
        Self {
            by_id: BTreeMap::new(),
            next_id,
        }
    }

    pub(super) fn metadata(&self, candidate_id: u32) -> Option<&CandidateMetadata> {
        self.by_id.get(&candidate_id)
    }

    pub(super) fn next_id(&self) -> u32 {
        self.next_id
    }

    fn assign(&mut self, metadata: CandidateMetadata) -> Result<u32, YivacyError> {
        let candidate_id = take_candidate_id(&mut self.next_id)?;
        self.by_id.insert(candidate_id, metadata);
        Ok(candidate_id)
    }

    pub(super) fn clear(&mut self) {
        self.by_id.clear();
    }

    pub(super) fn view<'a>(&'a self, candidates: &'a [Candidate]) -> CandidateBatchView<'a> {
        CandidateBatchView {
            candidates,
            learning: self,
        }
    }

    #[cfg(test)]
    pub(super) fn entries(&self) -> &BTreeMap<u32, CandidateMetadata> {
        &self.by_id
    }

    #[cfg(test)]
    pub(super) fn metadata_mut_for_test(
        &mut self,
        candidate_id: u32,
    ) -> Option<&mut CandidateMetadata> {
        self.by_id.get_mut(&candidate_id)
    }

    #[cfg(test)]
    pub(super) fn set_next_id_for_test(&mut self, next_id: u32) {
        self.next_id = next_id;
    }
}

pub(super) fn take_candidate_id(next_id: &mut u32) -> Result<u32, YivacyError> {
    let id = *next_id;
    *next_id = id
        .checked_add(1)
        .ok_or_else(|| YivacyError::new(ErrorCode::ResourceLimit))?;
    Ok(id)
}

/// An owned ordered candidate list and the learning data assigned to its IDs.
pub(super) struct CandidateBatch {
    #[cfg(feature = "benchmark-timings")]
    pub(super) timings: CandidateStageTimings,
    segments: Vec<Segment>,
    candidates: Vec<Candidate>,
    learning: CandidateLearning,
}

pub(super) struct CandidateBatchView<'a> {
    candidates: &'a [Candidate],
    learning: &'a CandidateLearning,
}

impl<'a> CandidateBatchView<'a> {
    pub(super) fn candidates(&self) -> &'a [Candidate] {
        self.candidates
    }

    pub(super) fn selection_learning(
        &self,
        candidate_id: u32,
        input_code_len: usize,
    ) -> Result<(&'a CandidateMetadata, LearningSelectionSignal), YivacyError> {
        let metadata = self
            .learning
            .metadata(candidate_id)
            .ok_or_else(|| YivacyError::new(ErrorCode::Internal))?;
        let signal = candidate_selection_signal(self.candidates, candidate_id, input_code_len)
            .expect("selected candidate is in the current candidate list");
        Ok((metadata, signal))
    }

    pub(super) fn next_id(&self) -> u32 {
        self.learning.next_id()
    }
}

impl CandidateBatch {
    pub(super) fn view(&self) -> CandidateBatchView<'_> {
        self.learning.view(&self.candidates)
    }
}

impl Session {
    pub(super) fn candidate_input(
        &self,
        code: String,
        selection_history: &[PartialSelection],
    ) -> CandidateInput {
        CandidateInput {
            code,
            selection_history: selection_history.to_vec(),
            analysis_cache: self.analysis_cache.clone(),
            next_candidate_id: self.candidate_learning.next_id(),
        }
    }

    pub(super) fn apply_candidates(
        &mut self,
        result: CandidateComputation,
        status: Option<SnapshotStatus>,
    ) -> HandleResult {
        let CandidateComputation {
            batch,
            analysis_cache,
        } = result;
        let status = status.unwrap_or_else(|| {
            derive_status(
                self.input.is_empty(),
                self.selected_text.is_empty(),
                batch.candidates.is_empty(),
            )
        });
        #[cfg(feature = "benchmark-timings")]
        {
            self.last_candidate_timings = batch.timings;
        }
        let snapshot =
            yivacy_rules::measure_stage!(&mut self.last_candidate_timings, snapshot_ns, {
                super::session::make_snapshot(
                    &self.selected_text,
                    &self.input,
                    batch.segments,
                    batch.candidates,
                    status,
                    None,
                )
            });
        self.candidate_learning = batch.learning;
        self.analysis_cache = analysis_cache;
        self.candidates_current = true;
        self.publish(snapshot)
    }
}

impl Engine {
    pub(super) fn resolve_mode<'a>(&self, raw_input: &'a str) -> Option<ModeMatch<'a>> {
        self.extension_resources.mode_registry.resolve(raw_input)
    }

    fn rank_extension_candidates(
        &self,
        mode: &ModeMatch<'_>,
        code: &str,
        next_candidate_id: u32,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Option<CandidateBatch>, YivacyError> {
        let uncancelled = AtomicBool::new(false);
        let cancellation = cancellation.unwrap_or(&uncancelled);
        let results = self
            .extension_resources
            .mode_registry
            .query(mode, cancellation)?;
        if is_cancelled(Some(cancellation)) {
            return Ok(None);
        }
        let consumed_code_len = u16::try_from(code.chars().count())
            .map_err(|_| YivacyError::new(ErrorCode::ResourceLimit))?;
        let mut seen = BTreeSet::new();
        let mut candidates = Vec::new();
        let mut learning = CandidateLearning::new(next_candidate_id);
        let profile = self.extension_config.opencc_profile;
        let converter = &self.extension_resources.text_converter;
        for result in results {
            if is_cancelled(Some(cancellation)) {
                return Ok(None);
            }
            let text = converter.convert(&result.text, profile);
            if text.is_empty()
                || text.encode_utf16().count() > MAX_COMMIT_UTF16
                || !seen.insert(text.clone())
            {
                continue;
            }
            let annotation = result
                .annotation
                .map(|annotation| converter.convert(&annotation, profile));
            let candidate_id = learning.assign(CandidateMetadata {
                canonical_text: text.clone(),
                token_path: Vec::new(),
                learning_policy: LearningPolicy::Skip,
            })?;
            let candidate = Candidate {
                id: candidate_id,
                text,
                consumed_code_len,
                code: code.to_owned(),
                source: CandidateSource::Generated,
                score_q16: 0,
                attributes: Vec::new(),
                annotation,
            };
            candidates.push(candidate);
        }
        Ok(Some(CandidateBatch {
            #[cfg(feature = "benchmark-timings")]
            timings: CandidateStageTimings::default(),
            segments: Vec::new(),
            candidates,
            learning,
        }))
    }

    pub(super) fn compute(
        &self,
        input: &CandidateInput,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Option<CandidateComputation>, YivacyError> {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        if input.code.is_empty() {
            return Ok(Some(CandidateComputation {
                batch: CandidateBatch {
                    #[cfg(feature = "benchmark-timings")]
                    timings: CandidateStageTimings::default(),
                    segments: Vec::new(),
                    candidates: Vec::new(),
                    learning: CandidateLearning::new(input.next_candidate_id),
                },
                analysis_cache: None,
            }));
        }
        if let Some(mode) = self.resolve_mode(&input.code) {
            let Some(batch) = self.rank_extension_candidates(
                &mode,
                &input.code,
                input.next_candidate_id,
                cancellation,
            )?
            else {
                return Ok(None);
            };
            return Ok(Some(CandidateComputation {
                batch,
                analysis_cache: None,
            }));
        }
        let context = selected_token_context(&input.selection_history);
        let prior_utf16_len: usize = input
            .selection_history
            .iter()
            .map(|selection| selection.rendered_text.encode_utf16().count())
            .sum();
        let prior_char_len: usize = input
            .selection_history
            .iter()
            .map(|selection| selection.rendered_text.chars().count())
            .sum();
        let projection = OpenCcProjection {
            converter: &self.extension_resources.text_converter,
            profile: self.extension_config.opencc_profile,
        };
        let refresh_input = yivacy_model::CandidateInput {
            code: &input.code,
            context: &context,
            prior_utf16_len,
            prior_char_len,
            parameters: &self.parameters,
            previous_analysis: input.analysis_cache.as_deref(),
            cancellation,
        };
        let Some(output) = yivacy_model::refresh(
            self.dictionary.as_ref(),
            self.octagram_model.as_deref(),
            self.learning_sink.as_deref(),
            &refresh_input,
            &projection,
        )?
        else {
            return Ok(None);
        };
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let mut pending: Vec<(Candidate, CandidateMetadata)> =
            Vec::with_capacity(output.candidates.len() + 1);
        for refreshed in output.candidates {
            let RefreshedCandidate {
                candidate,
                canonical_text,
                token_path,
            } = refreshed;
            pending.push((
                candidate,
                CandidateMetadata {
                    canonical_text,
                    token_path,
                    learning_policy: LearningPolicy::Learn,
                },
            ));
        }
        if !self.inject_presentation_candidates(
            &mut pending,
            &input.code,
            prior_utf16_len,
            cancellation,
        )? {
            return Ok(None);
        }
        let mut learning = CandidateLearning::new(input.next_candidate_id);
        let mut candidates = Vec::with_capacity(pending.len());
        for (mut candidate, metadata) in pending {
            candidate.id = learning.assign(metadata)?;
            candidates.push(candidate);
        }
        // A refresh cancelled after identifier assignment must not publish its
        // batch either, so the final observation sits after the last mutation.
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        Ok(Some(CandidateComputation {
            batch: CandidateBatch {
                #[cfg(feature = "benchmark-timings")]
                timings: output.timings,
                segments: output.segments,
                candidates,
                learning,
            },
            analysis_cache: Some(Arc::new(output.analysis)),
        }))
    }

    /// Injects presentation-only candidates ahead of identifier assignment.
    fn inject_presentation_candidates(
        &self,
        pending: &mut Vec<(Candidate, CandidateMetadata)>,
        code: &str,
        selected_utf16: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Result<bool, YivacyError> {
        if !self.extension_config.emoji_enabled {
            return Ok(true);
        }
        let input_code_len = code.chars().count();
        let mut emoji_candidates = Vec::new();
        for value in self
            .extension_resources
            .emoji_table
            .lookup(code)
            .iter()
            .filter(|value| selected_utf16 + value.emoji.encode_utf16().count() <= MAX_COMMIT_UTF16)
        {
            if is_cancelled(cancellation) {
                return Ok(false);
            }
            emoji_candidates.push((
                Candidate {
                    id: 0,
                    text: value.emoji.clone(),
                    consumed_code_len: u16::try_from(input_code_len)
                        .map_err(|_| YivacyError::new(ErrorCode::ResourceLimit))?,
                    code: code.to_owned(),
                    source: CandidateSource::Generated,
                    score_q16: 0,
                    attributes: Vec::new(),
                    annotation: value.label.clone(),
                },
                CandidateMetadata {
                    canonical_text: value.emoji.clone(),
                    token_path: Vec::new(),
                    learning_policy: LearningPolicy::Skip,
                },
            ));
        }
        if !emoji_candidates.is_empty() {
            pending.retain(|(candidate, _)| {
                usize::from(candidate.consumed_code_len) != input_code_len
                    || !emoji_candidates
                        .iter()
                        .any(|(emoji, _)| emoji.text == candidate.text)
            });
            let position = pending.len().min(2);
            pending.splice(position..position, emoji_candidates);
        }
        Ok(true)
    }
}

/// Projects dictionary text through the host's configured conversion profile.
struct OpenCcProjection<'a> {
    converter: &'a CandidateTextConverter,
    profile: OpenCcProfile,
}

impl yivacy_model::CandidateTextProjection for OpenCcProjection<'_> {
    fn project(&self, text: &str) -> String {
        self.converter.convert(text, self.profile)
    }
}
