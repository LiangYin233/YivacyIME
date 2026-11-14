//! Pure candidate computation, batch bookkeeping, and presentation supplements.

#[cfg(feature = "benchmark-timings")]
use super::engine::CandidateStageTimings;
use super::engine::Engine;
use super::extensions::{CandidateTextConverter, LearningPolicy, ModeMatch};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use yivacy_model::RefreshedCandidate;
use yivacy_rules::OpenCcProfile;
use yivacy_types::{
    Candidate, CandidateAttribute, CandidateSource, ErrorCode, LearningSelectionSignal,
    LearningToken, Segment, YivacyError, MAX_COMMIT_UTF16,
};

fn is_cancelled(cancellation: Option<&AtomicBool>) -> bool {
    cancellation.is_some_and(|token| token.load(Ordering::Acquire))
}

pub(super) struct CandidateInput {
    pub(super) code: String,
    pub(super) context: Vec<LearningToken>,
    pub(super) prior_utf16_len: usize,
    pub(super) prior_char_len: usize,
    pub(super) analysis_cache: Option<Arc<yivacy_model::SegmentationAnalysis>>,
    pub(super) next_candidate_id: u32,
}

pub(super) struct CandidateComputation {
    pub(super) batch: CandidateBatch,
    pub(super) analysis_cache: Option<Arc<yivacy_model::SegmentationAnalysis>>,
}

/// Isolated candidate work prepared by the session owner and evaluated off-thread.
pub struct CandidateQuery {
    engine: Engine,
    input: CandidateInput,
    instance: u64,
    revision: u64,
    cancellation: Arc<AtomicBool>,
}

/// Completed off-thread candidate work tagged with the session revision that requested it.
pub struct CandidateQueryResult {
    pub(super) computation: CandidateComputation,
    pub(super) instance: u64,
    pub(super) revision: u64,
    pub(super) cancellation: Arc<AtomicBool>,
}

impl CandidateQuery {
    pub(super) fn new(
        engine: Engine,
        input: CandidateInput,
        instance: u64,
        revision: u64,
        cancellation: Arc<AtomicBool>,
    ) -> Self {
        Self {
            engine,
            input,
            instance,
            revision,
            cancellation,
        }
    }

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

    pub(super) fn selection_learning(
        &self,
        candidates: &[Candidate],
        candidate_id: u32,
        input_code_len: usize,
    ) -> Result<(&CandidateMetadata, LearningSelectionSignal), YivacyError> {
        let metadata = self
            .metadata(candidate_id)
            .ok_or_else(|| YivacyError::new(ErrorCode::Internal))?;
        let signal = candidate_selection_signal(candidates, candidate_id, input_code_len)
            .expect("selected candidate is in the current candidate list");
        Ok((metadata, signal))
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
    pub(super) segments: Vec<Segment>,
    pub(super) candidates: Vec<Candidate>,
    pub(super) learning: CandidateLearning,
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
        let projection = OpenCcProjection {
            converter: &self.extension_resources.text_converter,
            profile: self.extension_config.opencc_profile,
        };
        let refresh_input = yivacy_model::CandidateInput {
            code: &input.code,
            context: &input.context,
            prior_utf16_len: input.prior_utf16_len,
            prior_char_len: input.prior_char_len,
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
            input.prior_utf16_len,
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
