//! Pure candidate computation orchestration and session candidate bookkeeping.

#[cfg(feature = "benchmark-timings")]
use super::engine::CandidateStageTimings;
use super::engine::Engine;
use std::collections::{BTreeMap, HashSet};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use yivacy_extensions::{ExtensionResources, ModeMatch};
use yivacy_model::RefreshedCandidate;
use yivacy_rules::OpenCcProfile;
use yivacy_types::{
    is_cancelled, Candidate, CandidateSource, ErrorCode, LearningSelectionSignal, LearningToken,
    YivacyError,
};

pub(super) struct CandidateInput {
    pub(super) code: String,
    pub(super) context: Vec<LearningToken>,
    pub(super) octagram_context: String,
    pub(super) prior_utf16_len: usize,
    pub(super) analysis_cache: Option<Arc<yivacy_model::SegmentationAnalysis>>,
    pub(super) beam_cache: Option<Arc<yivacy_model::BeamPrefixCache>>,
    pub(super) next_candidate_id: u32,
}

pub(super) struct CandidateComputation {
    pub(super) batch: CandidateBatch,
    pub(super) analysis_cache: Option<Arc<yivacy_model::SegmentationAnalysis>>,
    pub(super) beam_cache: Option<Arc<yivacy_model::BeamPrefixCache>>,
}

/// Isolated candidate work prepared by the session owner and run by its caller.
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

    /// Executes this candidate query on the calling thread unless cancelled.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if dictionary, model, or extension evaluation fails.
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
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CandidateLearning {
    pub(super) by_id: BTreeMap<u32, CandidateMetadata>,
    pub(super) next_id: u32,
}

impl CandidateLearning {
    pub(super) fn new(next_id: u32) -> Self {
        Self {
            by_id: BTreeMap::new(),
            next_id,
        }
    }

    pub(super) fn next_id(&self) -> u32 {
        self.next_id
    }

    fn finalize_candidates(
        next_id: u32,
        pending: Vec<(Candidate, Option<CandidateMetadata>)>,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Option<(Vec<Candidate>, Self)>, YivacyError> {
        let mut learning = Self::new(next_id);
        let mut candidates = Vec::with_capacity(pending.len());
        for (mut candidate, metadata) in pending {
            if is_cancelled(cancellation) {
                return Ok(None);
            }
            let id = take_candidate_id(&mut learning.next_id)?;
            candidate.id = id;
            if let Some(metadata) = metadata {
                learning.by_id.insert(id, metadata);
            }
            candidates.push(candidate);
        }
        // A refresh cancelled after identifier assignment must not publish its
        // batch either, so the final observation sits after the last mutation.
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        Ok(Some((candidates, learning)))
    }

    pub(super) fn clear(&mut self) {
        self.by_id.clear();
    }

    pub(super) fn selection_learning(
        &self,
        candidates: &[Candidate],
        candidate_id: u32,
        input_code_len: usize,
    ) -> Result<(Option<&CandidateMetadata>, LearningSelectionSignal), YivacyError> {
        let signal = candidate_selection_signal(candidates, candidate_id, input_code_len)
            .ok_or_else(|| YivacyError::new(ErrorCode::Internal))?;
        Ok((self.by_id.get(&candidate_id), signal))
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
            && !candidate.is_correction()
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
            candidates
                .iter()
                .find(|candidate| !candidate.is_correction())
        })
        .map(|candidate| candidate.id);
    Some(LearningSelectionSignal {
        rank: u16::try_from(rank).unwrap_or(u16::MAX),
        changed_default: default_candidate_id != Some(candidate_id),
    })
}

impl Engine {
    pub(super) fn resolve_mode<'a>(&self, raw_input: &'a str) -> Option<ModeMatch<'a>> {
        self.extension_resources.resolve_mode(raw_input)
    }

    fn rank_extension_candidates(
        &self,
        mode: &ModeMatch<'_>,
        code: &str,
        next_candidate_id: u32,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Option<CandidateBatch>, YivacyError> {
        let Some(mut candidates) = self.extension_resources.query_mode_candidates(
            mode,
            code,
            self.extension_config.opencc_profile,
            cancellation,
        )?
        else {
            return Ok(None);
        };
        let mut next_id = next_candidate_id;
        for candidate in &mut candidates {
            if is_cancelled(cancellation) {
                return Ok(None);
            }
            candidate.id = take_candidate_id(&mut next_id)?;
        }
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        Ok(Some(CandidateBatch {
            #[cfg(feature = "benchmark-timings")]
            timings: CandidateStageTimings::default(),
            candidates,
            learning: CandidateLearning::new(next_id),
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
                    candidates: Vec::new(),
                    learning: CandidateLearning::new(input.next_candidate_id),
                },
                analysis_cache: None,
                beam_cache: None,
            }));
        }
        let lookup_code = input.code.to_ascii_lowercase();
        if let Some(mode) = self.resolve_mode(&lookup_code) {
            let Some(batch) = self.rank_extension_candidates(
                &mode,
                &lookup_code,
                input.next_candidate_id,
                cancellation,
            )?
            else {
                return Ok(None);
            };
            return Ok(Some(CandidateComputation {
                batch,
                analysis_cache: None,
                beam_cache: None,
            }));
        }
        let projection = OpenCcProjection {
            resources: &self.extension_resources,
            profile: self.extension_config.opencc_profile,
        };
        let refresh_input = yivacy_model::CandidateInput {
            code: &lookup_code,
            context: &input.context,
            octagram_context: &input.octagram_context,
            prior_utf16_len: input.prior_utf16_len,
            parameters: &self.parameters,
            previous_analysis: input.analysis_cache.as_deref(),
            previous_beam_cache: input.beam_cache.as_deref(),
            cancellation,
        };
        let Some(output) = yivacy_model::refresh(
            self.dictionary.as_ref(),
            self.octagram_model.as_deref(),
            self.reranker_model.as_deref(),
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
        let mut pending: Vec<(Candidate, Option<CandidateMetadata>)> =
            Vec::with_capacity(output.candidates.len() + 1);
        for refreshed in output.candidates {
            let RefreshedCandidate {
                mut candidate,
                mut canonical_text,
                token_path,
            } = refreshed;
            if candidate.source == CandidateSource::Fallback
                && usize::from(candidate.consumed_code_len) == input.code.chars().count()
                && candidate.text.eq_ignore_ascii_case(&input.code)
            {
                candidate.text = input.code.clone();
                canonical_text = input.code.clone();
            }
            pending.push((
                candidate,
                Some(CandidateMetadata {
                    canonical_text,
                    token_path,
                }),
            ));
        }
        if !self.inject_presentation_candidates(
            &mut pending,
            &lookup_code,
            input.prior_utf16_len,
            cancellation,
        )? {
            return Ok(None);
        }
        let Some((candidates, learning)) =
            CandidateLearning::finalize_candidates(input.next_candidate_id, pending, cancellation)?
        else {
            return Ok(None);
        };
        Ok(Some(CandidateComputation {
            batch: CandidateBatch {
                #[cfg(feature = "benchmark-timings")]
                timings: output.timings,
                candidates,
                learning,
            },
            analysis_cache: Some(Arc::new(output.analysis)),
            beam_cache: output.beam_cache.map(Arc::new),
        }))
    }

    /// Injects presentation-only candidates ahead of identifier assignment.
    fn inject_presentation_candidates(
        &self,
        pending: &mut Vec<(Candidate, Option<CandidateMetadata>)>,
        code: &str,
        selected_utf16: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Result<bool, YivacyError> {
        let input_code_len = code.chars().count();
        let consumed_code_len = u16::try_from(input_code_len)
            .map_err(|_| YivacyError::new(ErrorCode::ResourceLimit))?;

        let top_reading = pending.first().and_then(|(cand, meta)| {
            (usize::from(cand.consumed_code_len) == input_code_len)
                .then_some(meta.as_ref())
                .flatten()
                .map(|meta| {
                    let syllable_count = meta
                        .token_path
                        .iter()
                        .map(|token| token.reading.len())
                        .sum::<usize>();
                    let joined: String = meta
                        .token_path
                        .iter()
                        .flat_map(|token| token.reading.iter())
                        .map(String::as_str)
                        .collect();
                    (syllable_count, joined)
                })
        });
        let (is_multi_syllable, linked_code) = match top_reading {
            Some((syllables, joined)) if syllables >= 2 => {
                let extra = (!joined.is_empty() && joined != code).then_some(joined);
                (true, extra)
            }
            Some(_) => (false, None),
            None => (true, None),
        };

        let mut existing_regular: HashSet<String> =
            pending.iter().map(|(c, _)| c.text.clone()).collect();
        let mut presentation = Vec::new();

        for query_code in std::iter::once(code).chain(linked_code.as_deref()) {
            let Some(symbols) = self.extension_resources.symbol_candidates(
                query_code,
                selected_utf16,
                self.extension_config,
                cancellation,
            )?
            else {
                return Ok(false);
            };
            let Some(emojis) = self.extension_resources.emoji_candidates(
                query_code,
                selected_utf16,
                self.extension_config,
                cancellation,
            )?
            else {
                return Ok(false);
            };
            for mut item in symbols.into_iter().chain(emojis) {
                if query_code != code {
                    item.consumed_code_len = consumed_code_len;
                    item.code = code.to_owned();
                }
                if existing_regular.insert(item.text.clone()) {
                    presentation.push(item);
                }
            }
        }

        if presentation.is_empty() {
            return Ok(true);
        }

        if let Some(snapshot) = self
            .learning_sink
            .as_deref()
            .and_then(|sink| sink.context_score_snapshot())
        {
            presentation.sort_by(|left, right| {
                let right_pref = snapshot
                    .phrase_bonus_q16(&right.code, &right.text)
                    .max(snapshot.word_preference_q16(&right.text));
                let left_pref = snapshot
                    .phrase_bonus_q16(&left.code, &left.text)
                    .max(snapshot.word_preference_q16(&left.text));
                right_pref.cmp(&left_pref)
            });
        }

        if is_multi_syllable {
            let front_count = presentation.len().min(2);
            let mut rest = presentation.split_off(front_count);
            let position = pending.len().min(2);
            pending.splice(
                position..position,
                presentation.into_iter().map(|candidate| (candidate, None)),
            );
            pending.extend(rest.drain(..).map(|candidate| (candidate, None)));
        } else {
            pending.extend(presentation.into_iter().map(|candidate| (candidate, None)));
        }
        Ok(true)
    }
}

/// Projects dictionary text through the host's configured conversion profile.
struct OpenCcProjection<'a> {
    resources: &'a ExtensionResources,
    profile: OpenCcProfile,
}

impl yivacy_model::CandidateTextProjection for OpenCcProjection<'_> {
    fn project(&self, text: &str) -> String {
        self.resources.convert_text(text, self.profile)
    }

    fn is_identity(&self) -> bool {
        self.profile == OpenCcProfile::Unchanged
    }
}
