//! TinyLM reranking for sentence and lexical candidates.

mod features;
mod ort_backend;
mod tokenizer;

use features::{LinearRerankerWeights, build_feature_rows};
use ort_backend::{LastLogitsCache, LmTextScore, OrtLmScorer};
use std::fmt;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, Weak};
use tokenizer::BpeTokenizer;
use yivacy_types::FuzzyPinyinConfig;
use yivacy_types::Q16_SCORE_UNIT;
use yivacy_types::{Candidate, YivacyError};

pub const RERANKER_MAX_SEQUENCE_LENGTH: usize = 128;

/// Candidate metadata passed to [`NeuralReranker`] for feature extraction and ranking.
#[derive(Clone, Copy, Debug)]
pub struct RerankCandidate<'a> {
    pub candidate: &'a Candidate,
    pub segment_count: usize,
    pub single_char_tokens: usize,
    pub is_exact_word: bool,
    pub reading: &'a [&'a str],
}

/// Trailing committed characters conditioned on by the neural reranker.
pub const RERANKER_CONTEXT_CHARS: usize = 24;

/// Which token likelihoods the linear reranker consumes for a scoring channel.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LinearEosPolicy {
    /// Score candidate tokens together with the trailing EOS prediction.
    Include,
    /// Score candidate tokens only, ignoring the trailing EOS prediction.
    Exclude,
    /// Exclude EOS and apply the pack's word-role guard to the lexical batch.
    ContextualLexical,
}

const TOP1_HYSTERESIS_MARGIN: f32 = 0.015;

// Compress the engine prior so large score gaps have a bounded cost.
const VARIANT_BASE_DELTA_FLOOR: f32 = -8.0;
const VARIANT_BASE_DELTA_WEIGHT: f32 = 0.65;
const VARIANT_CORRECTION_PENALTY: f32 = 0.9;
const VARIANT_EXACT_HYSTERESIS_MARGIN: f32 = 0.3;

fn variant_score(
    mean_nll_no_eos: f32,
    base_delta: f32,
    protect_exact: bool,
    is_correction: bool,
) -> f32 {
    let base_penalty =
        VARIANT_BASE_DELTA_WEIGHT * (-base_delta.max(VARIANT_BASE_DELTA_FLOOR)).ln_1p();
    -mean_nll_no_eos
        - base_penalty
        - if protect_exact && is_correction {
            VARIANT_CORRECTION_PENALTY
        } else {
            0.0
        }
}

fn restore_original_top1(order: &mut [usize]) {
    if let Some(slot) = order.iter().position(|&idx| idx == 0) {
        order[..=slot].rotate_right(1);
    }
}

/// Keep the first pass intact and spend the remaining slots on local alternatives.
/// Preserve engine order within the final batch because rank is a model feature.
fn refine_batch(texts: &[&str], leader: usize, first: usize, limit: usize) -> Vec<usize> {
    let anchor = texts[leader];
    let length = anchor.chars().count();
    let mut selected: Vec<_> = (0..first).collect();
    for (index, text) in texts.iter().enumerate().skip(first) {
        if selected.len() == limit {
            break;
        }
        if text.chars().count() == length
            && anchor
                .chars()
                .zip(text.chars())
                .filter(|(a, b)| a != b)
                .take(2)
                .count()
                == 1
        {
            selected.push(index);
        }
    }
    selected
}

fn apply_top1_hysteresis(order: &mut [usize], scores: &[f32], margin: f32) {
    if let Some(&winner) = order.first()
        && winner != 0
        && (scores[winner] - scores[0]) < margin
    {
        #[cfg(feature = "evaluation-diagnostics")]
        crate::diagnostics::update(|trace| {
            trace["hysteresis_kept_original_top1"] = (trace["batch"][0] == 1).into()
        });
        restore_original_top1(order);
    }
}

fn character_score(
    alpha: f32,
    mut score_q16: i32,
    mut logit: f32,
    rare: Option<(f64, i32)>,
) -> f32 {
    if let Some((share, base)) = rare {
        score_q16 = score_q16.min(base);
        logit = (f64::from(logit) + share.max(1e-6).ln()) as f32;
    }
    alpha * (score_q16 as f32 / Q16_SCORE_UNIT as f32 * std::f32::consts::LN_2) + logit
}

fn protect_lexical_word(
    order: &mut [usize],
    scores: &[f32],
    exact: impl Fn(usize) -> bool,
    margin: f32,
) {
    let Some(&winner) = order.first() else { return };
    if margin > 0.0
        && winner != 0
        && exact(0)
        && !exact(winner)
        && scores[winner] - scores[0] <= margin
    {
        restore_original_top1(order);
    }
}

/// One predicted next character. `logit` is the unnormalized model score at the
/// context's last position: descending order, may be negative, not a probability.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CharPrediction {
    pub ch: char,
    pub logit: f32,
}

pub(super) fn is_unified_cjk(ch: char) -> bool {
    ('\u{4e00}'..='\u{9fff}').contains(&ch)
}

/// Thread-safe, per-session bounded cache for last-position character logits.
///
/// Pass one instance per input session to prevent cross-session sharing while
/// letting repeated refreshes, backspace/retype, and next-character prediction
/// reuse the same raw logits vector.
#[derive(Default)]
pub struct CharLogitsCache {
    inner: Mutex<LastLogitsCache>,
}

impl fmt::Debug for CharLogitsCache {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CharLogitsCache")
            .finish_non_exhaustive()
    }
}

impl CharLogitsCache {
    /// Creates an empty cache with the default bounded LRU capacity.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Drops every cached logits entry and releases its backing buffers.
    pub fn clear(&self) {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    /// Number of cached contexts currently retained.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .len()
    }

    /// Whether no cached contexts are currently retained.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

struct RerankerInner {
    scorer: OrtLmScorer,
    weights: Arc<LinearRerankerWeights>,
}

/// Thread-safe, shared ONNX TinyLM + linear reranker handle.
#[derive(Clone)]
pub struct NeuralReranker {
    inner: Arc<RerankerInner>,
    host_prefixes: Option<Arc<Mutex<ort_backend::PrefixCache>>>,
}

/// Private ONNX state for the active host composition. It does not keep a
/// model alive and is never placed in a worker's shared session caches.
pub struct HostPrefixes {
    owner: Weak<RerankerInner>,
    cache: Arc<Mutex<ort_backend::PrefixCache>>,
}

impl fmt::Debug for NeuralReranker {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("NeuralReranker")
            .finish_non_exhaustive()
    }
}

impl NeuralReranker {
    /// Loads tokenizer, linear weights, and ONNX Runtime session from in-memory bytes.
    pub fn open_from_bytes(
        onnx_bytes: &[u8],
        tokenizer_bytes: &[u8],
        weights_bytes: &[u8],
        dylib_path: Option<&Path>,
    ) -> Result<Self, YivacyError> {
        Self::open_from_bytes_with_threads(
            onnx_bytes,
            tokenizer_bytes,
            weights_bytes,
            dylib_path,
            None,
        )
    }

    /// Loads tokenizer, linear weights, and ONNX Runtime session with an optional
    /// intra-op thread count override (`None` uses the runtime default).
    pub fn open_from_bytes_with_threads(
        onnx_bytes: &[u8],
        tokenizer_bytes: &[u8],
        weights_bytes: &[u8],
        dylib_path: Option<&Path>,
        intra_threads: Option<usize>,
    ) -> Result<Self, YivacyError> {
        let tokenizer = BpeTokenizer::from_bytes(tokenizer_bytes)?;
        let weights = Arc::new(LinearRerankerWeights::from_bytes(weights_bytes)?);
        let scorer = OrtLmScorer::open(onnx_bytes, tokenizer, dylib_path, intra_threads, false)?;
        Ok(Self {
            host_prefixes: None,
            inner: Arc::new(RerankerInner { scorer, weights }),
        })
    }

    /// Loads a model whose prepacked weights, tokenizer, linear weights, and score cache
    /// can be shared by sibling sessions created via [`Self::open_worker_session`].
    pub fn open_shared_from_bytes(
        onnx_bytes: &[u8],
        tokenizer_bytes: &[u8],
        weights_bytes: &[u8],
        dylib_path: Option<&Path>,
        intra_threads: Option<usize>,
    ) -> Result<Self, YivacyError> {
        let tokenizer = BpeTokenizer::from_bytes(tokenizer_bytes)?;
        let weights = Arc::new(LinearRerankerWeights::from_bytes(weights_bytes)?);
        let scorer = OrtLmScorer::open(onnx_bytes, tokenizer, dylib_path, intra_threads, true)?;
        Ok(Self {
            host_prefixes: None,
            inner: Arc::new(RerankerInner { scorer, weights }),
        })
    }

    /// Opens an independent inference session sharing this model's tokenizer, linear
    /// weights, score cache, and (when opened with [`Self::open_shared_from_bytes`])
    /// prepacked weights container.
    pub fn open_worker_session(
        &self,
        onnx_bytes: &[u8],
        dylib_path: Option<&Path>,
        intra_threads: Option<usize>,
    ) -> Result<Self, YivacyError> {
        let scorer = self
            .inner
            .scorer
            .open_worker(onnx_bytes, dylib_path, intra_threads)?;
        Ok(Self {
            host_prefixes: None,
            inner: Arc::new(RerankerInner {
                scorer,
                weights: Arc::clone(&self.inner.weights),
            }),
        })
    }

    /// Fork a composition snapshot. Only immutable tensors are shared with
    /// the last successful refresh, so a cancelled query cannot publish writes.
    #[must_use]
    pub fn for_host_refresh(&self, previous: Option<&HostPrefixes>) -> (Self, HostPrefixes) {
        let owner = Arc::downgrade(&self.inner);
        let prefixes = previous
            .filter(|state| state.owner.ptr_eq(&owner))
            .map_or_else(ort_backend::PrefixCache::reusable, |state| {
                state
                    .cache
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone()
            });
        let cache = Arc::new(Mutex::new(prefixes));
        let model = Self {
            inner: Arc::clone(&self.inner),
            host_prefixes: Some(Arc::clone(&cache)),
        };
        (model, HostPrefixes { owner, cache })
    }

    fn score_texts(
        &self,
        context: TextScoringContext<&str>,
        texts: &[&str],
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<LmTextScore>> {
        if let (TextScoringContext::Host(_), Some(cache)) = (context, &self.host_prefixes) {
            let mut prefixes = cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.inner
                .scorer
                .score_pass(context, texts, cancellation, &mut prefixes)
        } else {
            self.inner.scorer.score_texts(context, texts, cancellation)
        }
    }

    /// Computes the reranked order of `candidates` (returns `None` if cancelled).
    ///
    /// `order[i]` is the input position that belongs in slot `i`; the caller
    /// owns the candidates and applies the permutation.
    pub fn rerank_order<'a>(
        &self,
        code: &str,
        left_context: impl Into<TextScoringContext<&'a str>>,
        candidates: &[RerankCandidate<'_>],
        fuzzy: FuzzyPinyinConfig,
        eos_policy: LinearEosPolicy,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<usize>> {
        if candidates.len() < 2 {
            return Some((0..candidates.len()).collect());
        }
        let texts: Vec<&str> = candidates
            .iter()
            .map(|input| input.candidate.text.as_str())
            .collect();
        let lm_scores = self.score_texts(left_context.into(), &texts, cancellation)?;
        let (mut order, linear_scores) =
            self.linear_order(code, candidates, &lm_scores, fuzzy, eos_policy)?;
        #[cfg(feature = "evaluation-diagnostics")]
        crate::diagnostics::scores("rerank_score", &linear_scores);
        apply_top1_hysteresis(&mut order, &linear_scores, TOP1_HYSTERESIS_MARGIN);
        if eos_policy == LinearEosPolicy::ContextualLexical {
            protect_lexical_word(
                &mut order,
                &linear_scores,
                |i| candidates[i].is_exact_word,
                self.inner
                    .weights
                    .contextual
                    .lexical_exact_word_overturn_min_delta,
            );
        }
        Some(order)
    }

    /// Scores a bounded subset of a crowded sentence pool. The returned order
    /// is relative to the returned pool indices, in their original order.
    pub fn rerank_adaptive(
        &self,
        code: &str,
        context: TextScoringContext<&str>,
        pool: &[RerankCandidate<'_>],
        fuzzy: FuzzyPinyinConfig,
        limit: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Option<(Vec<usize>, Vec<usize>)> {
        let limit = limit.min(pool.len());
        // Use at most a third of the inference budget for the second pass.
        // Unrelated tails do not justify another model call.
        let first = limit - limit / 3;
        let texts: Vec<_> = pool.iter().map(|row| row.candidate.text.as_str()).collect();
        let mut scores = self.score_texts(context, &texts[..first], cancellation)?;
        let (preview, initial) = self.linear_order(
            code,
            &pool[..first],
            &scores,
            fuzzy,
            LinearEosPolicy::Include,
        )?;
        let indices = refine_batch(&texts, *preview.first()?, first, limit);
        let (mut order, combined) = if indices.len() == first {
            (preview, initial)
        } else {
            let tail: Vec<_> = indices[first..].iter().map(|&i| texts[i]).collect();
            scores.extend(self.score_texts(context, &tail, cancellation)?);
            let batch: Vec<_> = indices.iter().map(|&i| pool[i]).collect();
            self.linear_order(code, &batch, &scores, fuzzy, LinearEosPolicy::Include)?
        };
        #[cfg(feature = "evaluation-diagnostics")]
        crate::diagnostics::scores("rerank_score", &combined);
        apply_top1_hysteresis(&mut order, &combined, TOP1_HYSTERESIS_MARGIN);
        Some((indices, order))
    }

    fn linear_order(
        &self,
        code: &str,
        candidates: &[RerankCandidate<'_>],
        lm_scores: &[LmTextScore],
        fuzzy: FuzzyPinyinConfig,
        eos_policy: LinearEosPolicy,
    ) -> Option<(Vec<usize>, Vec<f32>)> {
        let feature_rows = build_feature_rows(code, candidates, lm_scores, fuzzy, eos_policy);
        let linear_scores: Vec<f32> = feature_rows
            .iter()
            .map(|row| self.inner.weights.score(row))
            .collect::<Option<Vec<_>>>()?;
        #[cfg(feature = "evaluation-diagnostics")]
        {
            let texts: Vec<&str> = candidates
                .iter()
                .map(|input| input.candidate.text.as_str())
                .collect();
            let lm_tuples: Vec<_> = lm_scores
                .iter()
                .map(|score| {
                    (
                        score.mean_nll,
                        score.sum_nll,
                        score.mean_nll_no_eos,
                        score.sum_nll_no_eos,
                        score.eos_nll,
                    )
                })
                .collect();
            crate::diagnostics::linear_features(
                &texts,
                &feature_rows,
                &linear_scores,
                &lm_tuples,
                match eos_policy {
                    LinearEosPolicy::Include => "include",
                    LinearEosPolicy::Exclude | LinearEosPolicy::ContextualLexical => "exclude",
                },
            );
        }
        let order = features::stable_rank_indices(&linear_scores)?;
        Some((order, linear_scores))
    }

    /// Reranks ambiguous/variant candidates (abbreviations, corrections, and exact matches).
    ///
    /// When `exact_spelling` is `Some((code, fuzzy))` and at least two exact non-variant
    /// candidates are present, their relative order is refined with the linear model.
    pub fn rerank_variants<'a>(
        &self,
        exact_spelling: Option<(&str, FuzzyPinyinConfig)>,
        context: impl Into<TextScoringContext<&'a str>>,
        candidates: &[RerankCandidate<'_>],
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<usize>> {
        if candidates.len() < 2 {
            return Some((0..candidates.len()).collect());
        }
        let texts: Vec<_> = candidates
            .iter()
            .map(|input| input.candidate.text.as_str())
            .collect();
        let scores = self.score_texts(context.into(), &texts, cancellation)?;
        let is_exact = |index: usize| {
            let candidate = candidates[index].candidate;
            !candidate.is_abbreviation() && !candidate.is_correction()
        };
        let protect_exact = (0..candidates.len()).any(is_exact);
        let abbreviated_input =
            !protect_exact && candidates.iter().any(|row| !row.candidate.is_correction());
        let max_base_score = candidates
            .iter()
            .map(|input| input.candidate.score_q16)
            .max()
            .unwrap_or(0);
        let combined: Vec<_> = candidates
            .iter()
            .zip(scores.iter().copied())
            .map(|(input, score)| {
                let candidate = input.candidate;
                let mut base_delta = (i64::from(candidate.score_q16) - i64::from(max_base_score))
                    as f32
                    / Q16_SCORE_UNIT as f32;
                // The decoder charges each edit (including keyboard distance
                // and omitted letters) over the whole path. Compare that cost
                // to mean token loss on the same per-syllable scale.
                if !abbreviated_input && candidate.is_correction() && !candidate.is_abbreviation() {
                    base_delta /= input.reading.len().max(1) as f32;
                }
                variant_score(
                    score.mean_nll_no_eos,
                    base_delta,
                    protect_exact,
                    candidate.is_correction(),
                )
            })
            .collect();
        #[cfg(feature = "evaluation-diagnostics")]
        crate::diagnostics::scores("rerank_score", &combined);
        let mut order = features::stable_rank_indices(&combined)?;
        if let Some((code, fuzzy)) = exact_spelling {
            let indices: Vec<_> = (0..candidates.len())
                .filter(|&index| is_exact(index))
                .collect();
            if indices.len() >= 2 {
                let exact: Vec<_> = indices.iter().map(|&index| candidates[index]).collect();
                let lm: Vec<_> = indices.iter().map(|&index| scores[index]).collect();
                let (ranked, linear) =
                    self.linear_order(code, &exact, &lm, fuzzy, LinearEosPolicy::Include)?;
                #[cfg(not(feature = "evaluation-diagnostics"))]
                let _ = linear;
                #[cfg(feature = "evaluation-diagnostics")]
                crate::diagnostics::update(|trace| {
                    for (&index, &score) in indices.iter().zip(&linear) {
                        trace["scores"][index]["variant_exact_linear_score"] = score.into();
                    }
                });
                for (slot, index) in order.iter_mut().filter(|slot| is_exact(**slot)).zip(ranked) {
                    *slot = indices[index];
                }
            }
        }
        if exact_spelling.is_none() && is_exact(0) {
            // Exact candidates cannot use the linear spelling model at this length;
            // keep the engine incumbent unless the neural margin is substantial.
            apply_top1_hysteresis(&mut order, &combined, VARIANT_EXACT_HYSTERESIS_MARGIN);
        }
        Some(order)
    }

    /// Whether every character is Han text covered by the bundled vocabulary.
    #[must_use]
    pub fn supports_lexical_text(&self, text: &str) -> bool {
        text.chars()
            .all(|ch| is_unified_cjk(ch) && self.inner.scorer.knows_char(ch))
    }

    /// Share cutoff for the dictionary index; zero avoids building it for legacy packs.
    pub fn rare_reading_threshold(&self) -> f64 {
        self.inner
            .weights
            .contextual
            .char_rare_reading_share_threshold
    }

    /// Ranks single-character candidates using one prediction after the shared left context.
    ///
    /// Candidates must each consist of one vocabulary character. When `cache` is
    /// provided, [`TextScoringContext::Session`] reuses and updates it while
    /// [`TextScoringContext::Host`] bypasses it without reading or writing.
    /// Returns `None` if inference fails or the refresh is cancelled.
    pub fn rerank_characters<'a>(
        &self,
        left_context: impl Into<TextScoringContext<&'a str>>,
        candidates: &[(&Candidate, Option<(f64, i32)>)],
        cache: Option<&CharLogitsCache>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<usize>> {
        let texts = candidates
            .iter()
            .map(|(candidate, _)| candidate.text.as_str());
        let logits = self.inner.scorer.score_next_characters(
            left_context.into(),
            texts,
            cache.map(|cache| &cache.inner),
            cancellation,
        )?;
        #[cfg(feature = "evaluation-diagnostics")]
        crate::diagnostics::scores("char_logit", &logits);
        let scores: Vec<f32> = candidates
            .iter()
            .zip(logits)
            .map(|((candidate, rare), logit)| {
                character_score(
                    self.inner.weights.contextual.char_prior_weight,
                    candidate.score_q16,
                    logit,
                    *rare,
                )
            })
            .collect();
        #[cfg(feature = "evaluation-diagnostics")]
        crate::diagnostics::scores("rerank_score", &scores);
        features::stable_rank_indices(&scores)
    }

    /// Signals an in-flight cancellable ONNX Runtime inference bound to `token` to terminate early.
    pub fn terminate_cancellable_run_for(&self, token: &Arc<AtomicBool>) {
        self.inner.scorer.terminate_cancellable_run_for(token);
    }

    /// Predicts the `top_k` most likely next characters after `left_context`.
    ///
    /// Returns `None` if inference fails or the prediction is cancelled.
    pub fn predict_next<'a>(
        &self,
        left_context: impl Into<TextScoringContext<&'a str>>,
        top_k: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<CharPrediction>> {
        self.inner
            .scorer
            .predict_next_characters(left_context.into(), top_k, cancellation)
    }
}

/// Model conditioning text, with its shared-cache policy.
#[derive(Clone, Copy)]
pub enum TextScoringContext<T> {
    Session(T),
    Host(T),
}

impl TextScoringContext<String> {
    #[must_use]
    pub fn as_deref(&self) -> TextScoringContext<&str> {
        match self {
            Self::Session(text) => TextScoringContext::Session(text),
            Self::Host(text) => TextScoringContext::Host(text),
        }
    }
}

impl<'a> TextScoringContext<&'a str> {
    #[must_use]
    pub const fn text(self) -> &'a str {
        match self {
            Self::Session(text) | Self::Host(text) => text,
        }
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.text().is_empty()
    }
}

impl<'a> From<&'a str> for TextScoringContext<&'a str> {
    fn from(text: &'a str) -> Self {
        Self::Session(text)
    }
}

#[cfg(test)]
mod tests {
    include!("reranker/tests.rs");
    yivacy_tests!(reranker);
}
