//! Batched ONNX Runtime TinyLM scoring backend with bounded NLL cache.

use super::CharPrediction;
use super::tokenizer::{BpeTokenizer, ScopedTokenCache, context_layout};
use ort::environment::Environment;
use ort::session::Session;
use ort::session::builder::{GraphOptimizationLevel, PrepackedWeights};
use ort::value::TensorRef;
use rustc_hash::FxHashMap as HashMap;
use sha2::{Digest, Sha256};
use std::collections::hash_map::Entry;
use std::path::Path;
use std::sync::atomic::AtomicBool;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use yivacy_types::{ErrorCode, ErrorDetail, RerankerError, YivacyError, is_cancelled};

use super::RERANKER_MAX_SEQUENCE_LENGTH;

mod cache;
mod cancellation;
mod kv;
mod math;
pub(super) use kv::Cache as PrefixCache;

#[cfg(test)]
pub(super) use cache::MAX_NLL_CACHE_ENTRIES;
pub(super) use cache::{LastLogitsCache, LmScoreCache, LmTextScore};
use cancellation::{ActiveCancellableRun, ActiveRunGuard, CancellableRunState};
#[cfg(not(test))]
use math::select_top_k;
#[cfg(test)]
pub(super) use math::{row_logsumexp, select_top_k, token_nll};

// The packed KV layout and quantization table belong to this exact v6 graph.
// Regenerate with tools/dev/pack-reranker-prefixes.py when updating the asset.
const MODEL_SHA256: [u8; 32] = [
    0xe4, 0xa3, 0xb6, 0xe1, 0x74, 0x5e, 0x83, 0x60, 0xb8, 0xfa, 0xef, 0x03, 0x51, 0xf3, 0xe0, 0x09,
    0xc2, 0x11, 0x69, 0x78, 0x1f, 0xc3, 0x00, 0xee, 0x46, 0xfc, 0x7b, 0xd8, 0xf3, 0x91, 0xc0, 0x70,
];
const MODEL_VOCAB: usize = 7320;

static ORT_ENV: OnceLock<Result<Environment, YivacyError>> = OnceLock::new();

fn reranker_error(code: ErrorCode, detail: RerankerError) -> YivacyError {
    YivacyError::with_detail(code, ErrorDetail::Reranker(detail))
}

fn verified_environment(
    onnx_bytes: &[u8],
    dylib_path: Option<&Path>,
) -> Result<&'static Environment, YivacyError> {
    if onnx_bytes.is_empty() {
        return Err(reranker_error(
            ErrorCode::CorruptPack,
            RerankerError::EmptyModel,
        ));
    }
    if Sha256::digest(onnx_bytes).as_slice() != MODEL_SHA256 {
        return Err(reranker_error(
            ErrorCode::CorruptPack,
            RerankerError::InvalidModelInput,
        ));
    }
    let result = ORT_ENV.get_or_init(|| {
        let builder = match dylib_path {
            Some(path) => ort::init_from(path)
                .map_err(|_| reranker_error(ErrorCode::Io, RerankerError::OrtDylibLoad))?,
            None => ort::init(),
        };
        builder
            .build()
            .map_err(|_| reranker_error(ErrorCode::Internal, RerankerError::OrtEnvInit))
    });
    result.as_ref().map_err(|error| *error)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct EncodedRow {
    pub(super) cand_offset: usize,
    pub(super) cand_len: usize,
    pub(super) candidate_start: usize,
    pub(super) has_eos: bool,
}

impl EncodedRow {
    // The preceding position predicts each target, including EOS when present.
    fn input_len(self) -> usize {
        self.candidate_start + self.target_count() - 1
    }

    pub(super) fn target_count(self) -> usize {
        self.cand_len + usize::from(self.has_eos)
    }
}

pub(super) struct PreparedBatch {
    pub(super) input_data: Vec<i64>,
    pub(super) seq_len: usize,
    pub(super) rows: Vec<EncodedRow>,
    pub(super) token_cache: ScopedTokenCache,
}

/// Only the model and session-safe sentence scores are shared by workers.
struct Model {
    tokenizer: BpeTokenizer,
    cache: Mutex<LmScoreCache>,
    levels: OnceLock<math::Levels>,
    prepacked_weights: Option<PrepackedWeights>,
}

pub(crate) struct OrtLmScorer {
    session: Mutex<Session>,
    model: Arc<Model>,
    prefixes: Mutex<PrefixCache>,
    last_logits_cache: Mutex<LastLogitsCache>,
    cancellable_run: Mutex<CancellableRunState>,
    #[cfg(test)]
    onnx_calls: AtomicU64,
}

impl OrtLmScorer {
    pub(crate) fn open(
        onnx_bytes: &[u8],
        tokenizer: BpeTokenizer,
        dylib_path: Option<&Path>,
        intra_threads: Option<usize>,
        shared: bool,
    ) -> Result<Self, YivacyError> {
        if tokenizer.min_vocab_size() > MODEL_VOCAB {
            return Err(reranker_error(
                ErrorCode::UnsupportedPack,
                RerankerError::UnsupportedModelInput,
            ));
        }
        let env = verified_environment(onnx_bytes, dylib_path)?;
        let model = Arc::new(Model {
            tokenizer,
            cache: Mutex::default(),
            levels: OnceLock::new(),
            prepacked_weights: shared.then(PrepackedWeights::new),
        });
        Self::from_model(model, env, onnx_bytes, intra_threads)
    }

    pub(crate) fn open_worker(
        &self,
        onnx_bytes: &[u8],
        dylib_path: Option<&Path>,
        intra_threads: Option<usize>,
    ) -> Result<Self, YivacyError> {
        let env = verified_environment(onnx_bytes, dylib_path)?;
        Self::from_model(Arc::clone(&self.model), env, onnx_bytes, intra_threads)
    }

    fn from_model(
        model: Arc<Model>,
        env: &'static Environment,
        onnx_bytes: &[u8],
        intra_threads: Option<usize>,
    ) -> Result<Self, YivacyError> {
        let intra_threads = intra_threads.map_or_else(
            || {
                std::thread::available_parallelism()
                    .map_or(2, usize::from)
                    .clamp(1, 4)
            },
            |threads| threads.max(1),
        );
        fn session_create_err<T>(_: T) -> YivacyError {
            reranker_error(ErrorCode::Internal, RerankerError::OrtSessionCreate)
        }
        let mut builder = Session::builder(env)
            .map_err(session_create_err)?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(session_create_err)?
            .with_intra_threads(intra_threads)
            .map_err(session_create_err)?
            .with_inter_threads(1)
            .map_err(session_create_err)?
            // Input batch and sequence dimensions vary on every refresh.
            .with_memory_pattern(false)
            .map_err(session_create_err)?;
        if let Some(weights) = &model.prepacked_weights {
            builder = builder
                .with_prepacked_weights(weights)
                .map_err(session_create_err)?;
        }
        let session = builder
            .commit_from_memory(onnx_bytes)
            .map_err(|_| reranker_error(ErrorCode::CorruptPack, RerankerError::OrtSessionCreate))?;
        Ok(Self {
            session: Mutex::new(session),
            model,
            prefixes: Mutex::new(PrefixCache::reusable()),
            last_logits_cache: Mutex::default(),
            cancellable_run: Mutex::default(),
            #[cfg(test)]
            onnx_calls: AtomicU64::new(0),
        })
    }

    #[cfg(test)]
    pub(super) fn cache_for_test(&self) -> std::sync::MutexGuard<'_, LmScoreCache> {
        self.model.cache.lock().unwrap()
    }

    #[cfg(test)]
    pub(super) fn last_logits_cache_for_test(&self) -> std::sync::MutexGuard<'_, LastLogitsCache> {
        self.last_logits_cache.lock().unwrap()
    }

    #[cfg(test)]
    pub(super) fn normalizer_stats(&self) -> (usize, usize) {
        self.prefixes.lock().unwrap().normalizer_stats()
    }

    #[cfg(test)]
    pub(super) fn onnx_call_count(&self) -> u64 {
        self.onnx_calls.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(super) fn reset_onnx_call_count(&self) {
        self.onnx_calls.store(0, Ordering::Relaxed);
    }

    pub(super) fn terminate_cancellable_run_for(&self, target: &Arc<AtomicBool>) {
        let mut state = self
            .cancellable_run
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target_addr = Arc::as_ptr(target) as usize;
        if let Some(active) = state.active.as_mut()
            && active.token_addr == target_addr
            && !active.terminated
        {
            active.terminated = true;
            let _ = active.run_options.terminate();
        }
    }

    pub(super) fn knows_char(&self, ch: char) -> bool {
        self.model
            .tokenizer
            .token_id(ch.encode_utf8(&mut [0; 4]))
            .is_some()
    }

    fn with_last_position_logits<T>(
        &self,
        context: super::TextScoringContext<&str>,
        cache: Option<&Mutex<LastLogitsCache>>,
        cancellation: Option<&AtomicBool>,
        score: impl FnOnce(&[f32]) -> Option<T>,
    ) -> Option<T> {
        if is_cancelled(cancellation) {
            return None;
        }
        let use_cache = matches!(context, super::TextScoringContext::Session(_));
        let mut prefix_buf = [0i64; 1 + super::RERANKER_CONTEXT_CHARS];
        let prefix_len = self.model.tokenizer.encode_context_prefix_into(
            context.text(),
            RERANKER_MAX_SEQUENCE_LENGTH,
            &mut prefix_buf,
        );
        let prefix = &prefix_buf[..prefix_len];
        let target_cache = cache.unwrap_or(&self.last_logits_cache);
        let lock_cache = || {
            target_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        if use_cache && let Some(last_position) = lock_cache().get(prefix) {
            return score(last_position);
        }
        self.with_logits(prefix, 1, prefix_len, cancellation, |logits, vocab_size| {
            let last_position = &logits[(prefix_len - 1) * vocab_size..prefix_len * vocab_size];
            if last_position.iter().any(|value| !value.is_finite()) {
                return None;
            }
            if use_cache {
                lock_cache().insert(Box::from(prefix), last_position);
            }
            score(last_position)
        })
    }

    pub(super) fn score_next_characters<'a>(
        &self,
        context: super::TextScoringContext<&str>,
        texts: impl Iterator<Item = &'a str>,
        cache: Option<&Mutex<LastLogitsCache>>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<f32>> {
        self.with_last_position_logits(context, cache, cancellation, |last_position| {
            // All candidates share the softmax denominator at this position.
            let mut scores = Vec::with_capacity(texts.size_hint().0);
            for text in texts {
                scores.push(*last_position.get(self.model.tokenizer.token_id(text)?)?);
            }
            Some(scores)
        })
    }

    /// Predicts the `top_k` most likely next characters after `context`.
    pub(super) fn predict_next_characters(
        &self,
        context: super::TextScoringContext<&str>,
        top_k: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<CharPrediction>> {
        if top_k == 0 {
            return Some(Vec::new());
        }
        let char_ids = self.model.tokenizer.cjk_char_ids();
        self.with_last_position_logits(context, None, cancellation, |last_position| {
            Some(select_top_k(last_position, char_ids, top_k))
        })
    }

    pub(crate) fn score_texts(
        &self,
        context: super::TextScoringContext<&str>,
        texts: &[&str],
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<LmTextScore>> {
        self.score_pass(context, texts, cancellation, &mut PrefixCache::default())
    }

    pub(super) fn score_pass(
        &self,
        context: super::TextScoringContext<&str>,
        texts: &[&str],
        cancellation: Option<&AtomicBool>,
        transient: &mut PrefixCache,
    ) -> Option<Vec<LmTextScore>> {
        if is_cancelled(cancellation) {
            return None;
        }
        if texts.is_empty() {
            return Some(Vec::new());
        }
        let (left_context, use_shared_cache) = match context {
            super::TextScoringContext::Session(text) => (text, true),
            super::TextScoringContext::Host(text) => (text, false),
        };
        let lock_cache = || {
            self.model
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };

        let mut results = vec![LmTextScore::default(); texts.len()];
        let mut uncached_texts = Vec::new();
        let mut uncached_indices = Vec::new();
        let mut uncached_map = HashMap::default();
        {
            let mut cache = use_shared_cache.then(lock_cache);
            let slot = cache
                .as_ref()
                .and_then(|cache| cache.prepare_context(left_context));
            for (index, &text) in texts.iter().enumerate() {
                let unique_idx = match uncached_map.entry(text) {
                    Entry::Occupied(entry) => *entry.get(),
                    Entry::Vacant(entry) => {
                        if let (Some(cache), Some(slot)) = (&mut cache, slot)
                            && let Some(score) = cache.get_with_prepared_context(slot, text)
                        {
                            results[index] = score;
                            continue;
                        }
                        uncached_texts.push(text);
                        *entry.insert(uncached_texts.len() - 1)
                    }
                };
                uncached_indices.push((index, unique_idx));
            }
        }
        if uncached_texts.is_empty() {
            return Some(results);
        }

        #[cfg(feature = "evaluation-diagnostics")]
        let mut details = Vec::new();
        let computed = self.score_uncached_batch(
            context,
            &uncached_texts,
            cancellation,
            transient,
            #[cfg(feature = "evaluation-diagnostics")]
            &mut details,
        )?;
        if is_cancelled(cancellation) {
            return None;
        }
        if let Some(mut cache) = use_shared_cache.then(lock_cache) {
            let ctx_slot = cache.get_or_create_context(left_context);
            #[cfg(feature = "evaluation-diagnostics")]
            for ((&text, &score), loss) in uncached_texts.iter().zip(&computed).zip(details) {
                cache.insert_in_context(ctx_slot, text, score, loss);
                loss.record(text, (score.mean_nll, score.sum_nll));
            }
            #[cfg(not(feature = "evaluation-diagnostics"))]
            for (&text, &score) in uncached_texts.iter().zip(&computed) {
                cache.insert_in_context(ctx_slot, text, score);
            }
        } else {
            #[cfg(feature = "evaluation-diagnostics")]
            for ((&text, &score), loss) in uncached_texts.iter().zip(&computed).zip(details) {
                loss.record(text, (score.mean_nll, score.sum_nll));
            }
        }
        for (index, unique_idx) in uncached_indices {
            results[index] = computed[unique_idx];
        }
        Some(results)
    }

    pub(super) fn prepare_batch(
        &self,
        left_context: &str,
        texts: &[&str],
        cancellation: Option<&AtomicBool>,
    ) -> Option<PreparedBatch> {
        if is_cancelled(cancellation) {
            return None;
        }
        let estimated_tokens: usize = texts.iter().map(|t| t.chars().count()).sum();
        let mut token_cache = ScopedTokenCache::with_token_capacity(estimated_tokens);
        let mut context_buf = [0i64; super::RERANKER_CONTEXT_CHARS];
        let context_ids = (!left_context.is_empty()).then(|| {
            let count = self.model.tokenizer.encode_context_tail_into(
                left_context,
                super::RERANKER_CONTEXT_CHARS,
                &mut context_buf,
                token_cache.scratch_mut(),
            );
            &context_buf[..count]
        });

        let mut rows = Vec::with_capacity(texts.len());
        let mut seq_len = 0usize;
        for &text in texts {
            if is_cancelled(cancellation) {
                return None;
            }
            let (cand_offset, cand_len) =
                token_cache.encode_candidate_unique(&self.model.tokenizer, text);
            let (_context_len, candidate_start, has_eos) =
                context_layout(context_ids, cand_len, RERANKER_MAX_SEQUENCE_LENGTH)?;
            let row = EncodedRow {
                cand_offset,
                cand_len,
                candidate_start,
                has_eos,
            };
            seq_len = seq_len.max(row.input_len());
            rows.push(row);
        }
        let batch_size = rows.len();
        if batch_size == 0 || is_cancelled(cancellation) {
            return None;
        }
        let context_slice = context_ids.unwrap_or(&[]);
        let mut input_data = vec![self.model.tokenizer.pad_id; batch_size * seq_len];
        for (row_idx, row) in rows.iter().enumerate() {
            let offset = row_idx * seq_len;
            let dst = &mut input_data[offset..offset + row.input_len()];
            dst[0] = self.model.tokenizer.bos_id;
            let context_len = row.candidate_start - 1;
            dst[1..row.candidate_start]
                .copy_from_slice(&context_slice[context_slice.len() - context_len..]);
            let candidate_input = &mut dst[row.candidate_start..];
            candidate_input
                .copy_from_slice(token_cache.tokens(row.cand_offset, candidate_input.len()));
        }
        Some(PreparedBatch {
            input_data,
            seq_len,
            rows,
            token_cache,
        })
    }

    pub(super) fn score_uncached_batch(
        &self,
        context: super::TextScoringContext<&str>,
        texts: &[&str],
        cancellation: Option<&AtomicBool>,
        transient: &mut PrefixCache,
        #[cfg(feature = "evaluation-diagnostics")] details: &mut Vec<crate::diagnostics::TokenLoss>,
    ) -> Option<Vec<LmTextScore>> {
        if is_cancelled(cancellation) {
            return None;
        }
        let PreparedBatch {
            input_data,
            seq_len,
            rows,
            token_cache,
        } = self.prepare_batch(context.text(), texts, cancellation)?;

        // Packed attention is quadratic in the number of distinct prefixes.
        // Bound each eight-head f32 attention tensor to 8 MiB even if none match.
        const MAX_POSITIONS: usize = 512;
        let rows_per_run = MAX_POSITIONS / seq_len;
        let mut scores = Vec::with_capacity(rows.len());
        // KV packing deduplicates every causal prefix, including whole rows.
        // Keep the original row order and restart offsets at each chunk.
        for (rows, input_data) in rows
            .chunks(rows_per_run)
            .zip(input_data.chunks(rows_per_run * seq_len))
        {
            let mut persistent =
                matches!(context, super::TextScoringContext::Session(_)).then(|| {
                    self.prefixes
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                });
            persistent.as_deref_mut().unwrap_or(transient).score(
                self,
                input_data,
                seq_len,
                rows,
                cancellation,
                |logits| {
                    for (row_index, row) in rows.iter().enumerate() {
                        if is_cancelled(cancellation) {
                            return None;
                        }
                        // The encoder includes BOS and at least one scoring target.
                        let target_count = row.target_count();
                        if target_count == 0 {
                            return None;
                        }
                        let start = row_index * seq_len;
                        let first_prediction = start + row.candidate_start - 1;
                        let cand_tokens = token_cache.tokens(row.cand_offset, row.cand_len);
                        let mut sum_nll = 0.0f64;
                        let mut sum_nll_no_eos = 0.0f64;
                        let mut count_no_eos = 0usize;
                        let mut eos = None;
                        let targets = cand_tokens
                            .iter()
                            .copied()
                            .chain(row.has_eos.then_some(self.model.tokenizer.eos_id));
                        for (offset, target) in targets.enumerate() {
                            let target_id = usize::try_from(target).ok()?;
                            let position = first_prediction + offset;
                            let loss = logits.logsumexp(position)?
                                - f64::from(logits.value(position, target_id)?);
                            sum_nll += loss;
                            let is_eos = row.has_eos && offset + 1 == target_count;
                            if is_eos {
                                eos = Some(loss);
                            } else {
                                sum_nll_no_eos += loss;
                                count_no_eos += 1;
                            }
                            if !sum_nll.is_finite() {
                                return None;
                            }
                        }
                        #[cfg(feature = "evaluation-diagnostics")]
                        details.push(crate::diagnostics::TokenLoss::new(
                            sum_nll,
                            target_count,
                            eos,
                        ));
                        let mean_nll = sum_nll / target_count as f64;
                        let mean_nll = mean_nll as f32;
                        let sum_nll = sum_nll as f32;
                        let mean_nll_no_eos = if count_no_eos > 0 {
                            (sum_nll_no_eos / count_no_eos as f64) as f32
                        } else {
                            mean_nll
                        };
                        let sum_nll_no_eos = sum_nll_no_eos as f32;
                        let eos_nll = eos.unwrap_or_default() as f32;
                        if !mean_nll.is_finite()
                            || !sum_nll.is_finite()
                            || !mean_nll_no_eos.is_finite()
                            || !sum_nll_no_eos.is_finite()
                            || !eos_nll.is_finite()
                        {
                            return None;
                        }
                        scores.push(LmTextScore {
                            mean_nll,
                            sum_nll,
                            mean_nll_no_eos,
                            sum_nll_no_eos,
                            eos_nll,
                        });
                    }
                    if is_cancelled(cancellation) {
                        return None;
                    }
                    Some(())
                },
            )?;
        }
        Some(scores)
    }

    pub(super) fn with_logits<T>(
        &self,
        input_data: &[i64],
        batch_size: usize,
        seq_len: usize,
        cancellation: Option<&AtomicBool>,
        score: impl FnOnce(&[f32], usize) -> Option<T>,
    ) -> Option<T> {
        self.run_model(
            input_data,
            batch_size,
            seq_len,
            None,
            cancellation,
            |outputs| {
                let output = outputs.get("logits")?;
                let (shape, logits) = output.try_extract_tensor::<f32>().ok()?;
                if shape[..] != [batch_size as i64, seq_len as i64, MODEL_VOCAB as i64] {
                    return None;
                }
                score(logits, MODEL_VOCAB)
            },
        )
    }

    fn run_model<T>(
        &self,
        input_data: &[i64],
        batch_size: usize,
        seq_len: usize,
        query: Option<&kv::Query>,
        cancellation: Option<&AtomicBool>,
        score: impl FnOnce(&ort::session::SessionOutputs<'_>) -> Option<T>,
    ) -> Option<T> {
        if is_cancelled(cancellation) {
            return None;
        }
        let input_tensor = TensorRef::from_array_view(([batch_size, seq_len], input_data)).ok()?;
        let mut inputs = ort::inputs!["input_ids" => input_tensor];
        if let Some(q) = query {
            inputs.extend(ort::inputs![
                "query_pos" => TensorRef::from_array_view(([seq_len], q.positions.as_slice())).ok()?,
                "paths" => TensorRef::from_array_view(([seq_len, q.width], q.paths.as_slice())).ok()?,
                "previous" => TensorRef::from_array_view(([16, 8, q.past_len(), 64], q.past.as_slice())).ok()?
            ]);
        }
        let mut session = self
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if is_cancelled(cancellation) {
            return None;
        }
        let mut _active_guard: Option<ActiveRunGuard<'_>> = None;
        #[cfg(test)]
        self.onnx_calls.fetch_add(1, Ordering::Relaxed);
        let outputs = if let Some(cancel) = cancellation {
            let guard = {
                let mut state = self
                    .cancellable_run
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let run_options = match state.reusable_run_options.take() {
                    Some(opts) => opts,
                    None => Arc::new(ort::session::RunOptions::new().ok()?),
                };
                // Check cancellation while holding the lock so a concurrent cancel
                // either sets this flag before we observe it or terminates `active`.
                if is_cancelled(Some(cancel)) {
                    state.reusable_run_options = Some(run_options);
                    return None;
                }
                state.active = Some(ActiveCancellableRun {
                    token_addr: std::ptr::from_ref(cancel) as usize,
                    run_options: Arc::clone(&run_options),
                    terminated: false,
                });
                ActiveRunGuard {
                    state: &self.cancellable_run,
                    run_options: Some(run_options),
                }
            };
            _active_guard = Some(guard);
            let run_options = _active_guard
                .as_ref()
                .and_then(|guard| guard.run_options.as_deref())?;
            session.run_with_options(inputs, run_options).ok()?
        } else {
            session.run(inputs).ok()?
        };
        if is_cancelled(cancellation) {
            return None;
        }
        score(&outputs)
    }
}
