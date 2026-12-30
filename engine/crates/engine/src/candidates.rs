//! Pure candidate computation orchestration and session candidate bookkeeping.

#[cfg(feature = "benchmark-timings")]
use super::engine::CandidateStageTimings;
use super::engine::Engine;
use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use yivacy_extensions::ExtensionTrigger;
use yivacy_rules::OpenCcProfile;
use yivacy_types::{
    Candidate, CandidateAttribute, CandidateMetadata, CandidateSource, ErrorCode, LearningToken,
    YivacyError, is_cancelled,
};

pub(super) struct CandidateInput {
    pub(super) private_input: bool,
    pub(super) code: String,
    pub(super) context: Vec<LearningToken>,
    pub(super) octagram_context: String,
    pub(super) user_context_word: Option<String>,
    pub(super) reranker_context: yivacy_lm::TextScoringContext<String>,
    pub(super) char_logits_cache: Arc<yivacy_lm::CharLogitsCache>,
    pub(super) prior_utf16_len: usize,
    pub(super) refresh_cache: Option<Arc<yivacy_model::RefreshCache>>,
    pub(super) next_candidate_id: u32,
    pub(super) allow_extension: bool,
}

pub(super) struct CandidateComputation {
    #[cfg(feature = "benchmark-timings")]
    pub(super) timings: CandidateStageTimings,
    pub(super) candidates: Vec<Candidate>,
    pub(super) learning: CandidateLearning,
    pub(super) refresh_cache: Option<Arc<yivacy_model::RefreshCache>>,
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

    /// Returns the session revision captured by this query.
    #[must_use]
    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Returns whether this query's cancellation flag has already been set.
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        is_cancelled(Some(&self.cancellation))
    }

    /// Returns the cooperative cancellation token bound to this query.
    #[must_use]
    pub fn cancellation_token(&self) -> &Arc<AtomicBool> {
        &self.cancellation
    }

    /// Executes this candidate query on the calling thread unless cancelled.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if dictionary, model, or extension evaluation fails.
    pub fn run(self) -> Result<Option<CandidateQueryResult>, YivacyError> {
        if self.is_cancelled() {
            return Ok(None);
        }
        let Some(computation) = self.engine.compute(&self.input, Some(&self.cancellation))? else {
            return Ok(None);
        };
        if self.is_cancelled() {
            return Ok(None);
        }
        Ok(Some(CandidateQueryResult {
            computation,
            instance: self.instance,
            revision: self.revision,
            cancellation: self.cancellation,
        }))
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
enum CandidatePayloads {
    Empty,
    Dictionary(Vec<Option<CandidateMetadata>>),
    ModeOptions(Vec<String>),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct CandidateLearning {
    base_id: u32,
    next_id: u32,
    payloads: CandidatePayloads,
}

fn assign_ids<T>(
    next_id: &mut u32,
    items: impl IntoIterator<Item = T>,
    cancellation: Option<&AtomicBool>,
    mut assign: impl FnMut(T, u32),
) -> Result<bool, YivacyError> {
    for item in items {
        if is_cancelled(cancellation) {
            return Ok(false);
        }
        assign(item, take_candidate_id(next_id)?);
    }
    // Cancellation after the last mutation must also prevent publication.
    Ok(!is_cancelled(cancellation))
}

impl CandidateLearning {
    pub(super) fn new(next_id: u32) -> Self {
        Self {
            base_id: next_id,
            next_id,
            payloads: CandidatePayloads::Empty,
        }
    }

    pub(super) fn next_id(&self) -> u32 {
        self.next_id
    }

    fn slot(&self, candidate_id: u32) -> Option<usize> {
        usize::try_from(candidate_id.checked_sub(self.base_id)?).ok()
    }

    /// Returns the decoded metadata recorded for `candidate_id`.
    pub(super) fn metadata(&self, candidate_id: u32) -> Option<&CandidateMetadata> {
        let CandidatePayloads::Dictionary(entries) = &self.payloads else {
            return None;
        };
        entries.get(self.slot(candidate_id)?)?.as_ref()
    }

    /// Returns the extension mode selector recorded for `candidate_id`.
    pub(super) fn mode_option(&self, candidate_id: u32) -> Option<&str> {
        let CandidatePayloads::ModeOptions(options) = &self.payloads else {
            return None;
        };
        options.get(self.slot(candidate_id)?).map(String::as_str)
    }

    fn finalize_candidates(
        next_id: u32,
        pending: Vec<(Candidate, Option<CandidateMetadata>)>,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Option<(Vec<Candidate>, Self)>, YivacyError> {
        let mut learning = Self::new(next_id);
        let mut entries = Vec::with_capacity(pending.len());
        let mut candidates = Vec::with_capacity(pending.len());
        if !assign_ids(
            &mut learning.next_id,
            pending,
            cancellation,
            |(mut candidate, metadata), id| {
                candidate.id = id;
                entries.push(metadata);
                candidates.push(candidate);
            },
        )? {
            return Ok(None);
        }
        learning.payloads = CandidatePayloads::Dictionary(entries);
        Ok(Some((candidates, learning)))
    }

    pub(super) fn clear(&mut self) {
        self.payloads = CandidatePayloads::Empty;
    }

    pub(super) fn selection_learning(
        &self,
        candidates: &[Candidate],
        candidate_id: u32,
        input_code_len: usize,
    ) -> Result<(Option<&CandidateMetadata>, bool), YivacyError> {
        let changed_default = selection_changed_default(candidates, candidate_id, input_code_len)
            .ok_or_else(|| YivacyError::new(ErrorCode::Internal))?;
        Ok((self.metadata(candidate_id), changed_default))
    }
}

pub(super) fn take_candidate_id(next_id: &mut u32) -> Result<u32, YivacyError> {
    let id = *next_id;
    *next_id = id
        .checked_add(1)
        .ok_or_else(|| YivacyError::new(ErrorCode::ResourceLimit))?;
    Ok(id)
}

/// The first candidate selected by a physical commit without a current highlight.
pub(super) fn first_selectable_candidate(
    candidates: &[Candidate],
    extension_mode: bool,
) -> Option<&Candidate> {
    candidates
        .iter()
        .find(|candidate| extension_mode || candidate.source != CandidateSource::Generated)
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

pub(super) fn selection_changed_default(
    candidates: &[Candidate],
    candidate_id: u32,
    input_code_len: usize,
) -> Option<bool> {
    if !candidates
        .iter()
        .any(|candidate| candidate.id == candidate_id)
    {
        return None;
    }
    let default_candidate_id = default_commit_candidate(candidates, input_code_len)
        .or_else(|| {
            candidates
                .iter()
                .find(|candidate| !candidate.is_correction())
        })
        .map(|candidate| candidate.id);
    Some(default_candidate_id != Some(candidate_id))
}

/// Stably moves every pinned candidate to the front, leaving the rest in order.
fn promote_pinned(candidates: &mut [Candidate]) {
    if !candidates
        .iter()
        .any(|candidate| candidate.has_attribute(CandidateAttribute::Pinned))
    {
        return;
    }
    candidates.sort_by_key(|candidate| !candidate.has_attribute(CandidateAttribute::Pinned));
}

impl Engine {
    pub(super) fn resolve_extension<'a>(&self, raw_input: &'a str) -> Option<ExtensionTrigger<'a>> {
        if !self.extension_modes_enabled {
            return None;
        }
        self.extension_resources.resolve_trigger(raw_input)
    }

    fn extension_computation(
        &self,
        trigger: &ExtensionTrigger<'_>,
        code: &str,
        next_candidate_id: u32,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Option<CandidateComputation>, YivacyError> {
        match trigger {
            ExtensionTrigger::Selecting {
                selector_prefix, ..
            } => {
                self.mode_option_computation(selector_prefix, code, next_candidate_id, cancellation)
            }
            ExtensionTrigger::Mode {
                selector, query, ..
            } => {
                let Some(candidates) = self.extension_resources.query_mode_candidates(
                    selector,
                    query,
                    code,
                    self.extension_config.opencc_profile,
                    cancellation,
                )?
                else {
                    return Ok(None);
                };
                self.assign_extension_ids(candidates, next_candidate_id, cancellation)
            }
        }
    }

    fn assign_extension_ids(
        &self,
        mut candidates: Vec<Candidate>,
        next_candidate_id: u32,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Option<CandidateComputation>, YivacyError> {
        let mut next_id = next_candidate_id;
        if !assign_ids(
            &mut next_id,
            &mut candidates,
            cancellation,
            |candidate, id| {
                candidate.id = id;
            },
        )? {
            return Ok(None);
        }
        Ok(Some(CandidateComputation {
            #[cfg(feature = "benchmark-timings")]
            timings: CandidateStageTimings::default(),
            candidates,
            learning: CandidateLearning::new(next_id),
            refresh_cache: None,
        }))
    }

    fn mode_option_computation(
        &self,
        prefix: &str,
        code: &str,
        next_candidate_id: u32,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Option<CandidateComputation>, YivacyError> {
        let Some(options) = self.extension_resources.mode_option_candidates(
            prefix,
            code,
            self.extension_config.opencc_profile,
            cancellation,
        )?
        else {
            return Ok(None);
        };
        let mut learning = CandidateLearning::new(next_candidate_id);
        let mut selectors = Vec::with_capacity(options.len());
        let mut candidates = Vec::with_capacity(options.len());
        if !assign_ids(
            &mut learning.next_id,
            options,
            cancellation,
            |(mut candidate, selector), id| {
                candidate.id = id;
                selectors.push(selector);
                candidates.push(candidate);
            },
        )? {
            return Ok(None);
        }
        learning.payloads = CandidatePayloads::ModeOptions(selectors);
        Ok(Some(CandidateComputation {
            #[cfg(feature = "benchmark-timings")]
            timings: CandidateStageTimings::default(),
            candidates,
            learning,
            refresh_cache: None,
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
                #[cfg(feature = "benchmark-timings")]
                timings: CandidateStageTimings::default(),
                candidates: Vec::new(),
                learning: CandidateLearning::new(input.next_candidate_id),
                refresh_cache: None,
            }));
        }
        let lookup_code = input.code.to_ascii_lowercase();
        if input.allow_extension
            && let Some(trigger) = self.resolve_extension(&lookup_code)
        {
            return self.extension_computation(
                &trigger,
                &lookup_code,
                input.next_candidate_id,
                cancellation,
            );
        }
        let convert = |text: &str| {
            self.extension_resources
                .convert_text(text, self.extension_config.opencc_profile)
        };
        let projection = (self.extension_config.opencc_profile != OpenCcProfile::Unchanged)
            .then_some(&convert as &dyn Fn(&str) -> String);
        let refresh_input = yivacy_model::CandidateInput {
            code: &lookup_code,
            context: &input.context,
            octagram_context: &input.octagram_context,
            user_context_word: input.user_context_word.as_deref(),
            reranker_context: input.reranker_context.as_deref(),
            char_logits_cache: Some(&input.char_logits_cache),
            prior_utf16_len: input.prior_utf16_len,
            parameters: &self.parameters,
            previous_cache: input.refresh_cache.as_deref(),
            cancellation,
        };
        let user_context_snapshot = self
            .learning_sink
            .as_deref()
            .filter(|_| !input.private_input)
            .and_then(|sink| sink.context_score_snapshot());
        let Some(output) = yivacy_model::refresh(
            self.dictionary.as_ref(),
            self.octagram_model.as_deref(),
            self.reranker_model.as_deref(),
            user_context_snapshot.as_deref(),
            &refresh_input,
            projection,
        )?
        else {
            return Ok(None);
        };
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let mut pending: Vec<(Candidate, Option<CandidateMetadata>)> =
            Vec::with_capacity(output.candidates.len() + 1);
        for (mut candidate, mut metadata) in output.candidates {
            if candidate.source == CandidateSource::Fallback
                && usize::from(candidate.consumed_code_len) == input.code.chars().count()
                && candidate.text.eq_ignore_ascii_case(&input.code)
            {
                candidate.text = input.code.clone();
                metadata.canonical_text = input.code.clone();
            }
            pending.push((candidate, Some(metadata)));
        }
        if !self.inject_presentation_candidates(
            &mut pending,
            &lookup_code,
            input.prior_utf16_len,
            cancellation,
        )? {
            return Ok(None);
        }
        let Some((mut candidates, learning)) =
            CandidateLearning::finalize_candidates(input.next_candidate_id, pending, cancellation)?
        else {
            return Ok(None);
        };
        if user_context_snapshot.is_some() {
            promote_pinned(&mut candidates);
        }
        Ok(Some(CandidateComputation {
            #[cfg(feature = "benchmark-timings")]
            timings: output.timings,
            candidates,
            learning,
            refresh_cache: Some(Arc::new(output.cache)),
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
        if !self.extension_config.emoji_enabled && !self.extension_config.symbol_enabled {
            return Ok(true);
        }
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

        let mut presentation = Vec::new();
        let mut existing_regular: Option<HashSet<&str>> = None;

        for query_code in std::iter::once(code).chain(linked_code.as_deref()) {
            let Some(items) = self.extension_resources.presentation_candidates(
                query_code,
                selected_utf16,
                self.extension_config,
                cancellation,
            )?
            else {
                return Ok(false);
            };
            if items.is_empty() {
                continue;
            }
            let seen = existing_regular
                .get_or_insert_with(|| pending.iter().map(|(c, _)| c.text.as_str()).collect());
            for mut item in items {
                if query_code != code {
                    item.consumed_code_len = consumed_code_len;
                    item.code = code.to_owned();
                }
                if seen.contains(item.text.as_str())
                    || presentation.iter().any(|p: &Candidate| p.text == item.text)
                {
                    continue;
                }
                presentation.push(item);
            }
        }

        if presentation.is_empty() {
            return Ok(true);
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

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(candidates);
}
