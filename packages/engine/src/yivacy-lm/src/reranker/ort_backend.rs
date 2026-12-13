//! Batched ONNX Runtime TinyLM scoring backend with bounded NLL cache.

use super::tokenizer::BpeTokenizer;
use super::CharPrediction;
use ort::environment::Environment;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::Tensor;
use rustc_hash::FxHashMap as HashMap;
use std::borrow::Borrow;
use std::collections::VecDeque;
use std::hash::{Hash, Hasher};
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};
use yivacy_types::{is_cancelled, ErrorCode, YivacyError};

const MAX_SEQ_LEN: usize = 128;
pub(super) const MAX_NLL_CACHE_ENTRIES: usize = 2048;

static ORT_ENV: OnceLock<Result<Environment, ErrorCode>> = OnceLock::new();

fn ort_environment(dylib_path: Option<&Path>) -> Result<&'static Environment, YivacyError> {
    let result = ORT_ENV.get_or_init(|| {
        let builder = match dylib_path {
            Some(path) => ort::init_from(path).map_err(|_| ErrorCode::Io)?,
            None => ort::init(),
        };
        builder.build().map_err(|_| ErrorCode::Internal)
    });
    result.as_ref().map_err(|&code| YivacyError::new(code))
}

trait CacheKey {
    fn as_pair(&self) -> (&str, &str);
}

impl CacheKey for (String, String) {
    fn as_pair(&self) -> (&str, &str) {
        (&self.0, &self.1)
    }
}

impl CacheKey for (&str, &str) {
    fn as_pair(&self) -> (&str, &str) {
        *self
    }
}

impl<'a> Borrow<dyn CacheKey + 'a> for (String, String) {
    fn borrow(&self) -> &(dyn CacheKey + 'a) {
        self
    }
}

impl PartialEq for dyn CacheKey + '_ {
    fn eq(&self, other: &Self) -> bool {
        self.as_pair() == other.as_pair()
    }
}

impl Eq for dyn CacheKey + '_ {}

impl Hash for dyn CacheKey + '_ {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.as_pair().hash(state);
    }
}

#[derive(Clone, Copy)]
struct CacheEntry {
    score: (f32, f32),
    last_used: u64,
}

#[derive(Default)]
pub(super) struct LmScoreCache {
    entries: HashMap<(String, String), CacheEntry>,
    lru_queue: VecDeque<((String, String), u64)>,
    tick: u64,
}

impl LmScoreCache {
    fn maybe_compact_queue(&mut self) {
        if self.lru_queue.len() > 2 * MAX_NLL_CACHE_ENTRIES {
            self.lru_queue.retain(|(key, stamp)| {
                self.entries
                    .get(key)
                    .is_some_and(|entry| entry.last_used == *stamp)
            });
        }
    }

    pub(super) fn get(&mut self, left_context: &str, text: &str) -> Option<(f32, f32)> {
        let lookup = (left_context, text);
        let entry = self.entries.get_mut(&lookup as &dyn CacheKey)?;
        self.tick += 1;
        let tick = self.tick;
        entry.last_used = tick;
        let score = entry.score;
        self.lru_queue
            .push_back(((left_context.to_owned(), text.to_owned()), tick));
        self.maybe_compact_queue();
        Some(score)
    }

    pub(super) fn insert(&mut self, key: (String, String), score: (f32, f32)) {
        self.tick += 1;
        let tick = self.tick;
        let entry = CacheEntry {
            score,
            last_used: tick,
        };
        if let Some(existing) = self.entries.get_mut(&key) {
            *existing = entry;
            self.lru_queue.push_back((key, tick));
            self.maybe_compact_queue();
            return;
        }
        if self.entries.len() >= MAX_NLL_CACHE_ENTRIES {
            while let Some((victim, stamp)) = self.lru_queue.pop_front() {
                if let Some(victim_entry) = self.entries.get(&victim) {
                    if victim_entry.last_used == stamp {
                        self.entries.remove(&victim);
                        break;
                    }
                }
            }
        }
        self.lru_queue.push_back((key.clone(), tick));
        self.entries.insert(key, entry);
        self.maybe_compact_queue();
    }
}

pub(crate) struct OrtLmScorer {
    session: Mutex<Session>,
    tokenizer: BpeTokenizer,
    cache: Mutex<LmScoreCache>,
    active_cancellable_run: Mutex<Option<Arc<ort::session::RunOptions>>>,
}

struct ActiveRunGuard<'a> {
    slot: &'a Mutex<Option<Arc<ort::session::RunOptions>>>,
}

impl Drop for ActiveRunGuard<'_> {
    fn drop(&mut self) {
        *self
            .slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }
}

impl OrtLmScorer {
    pub(crate) fn open(
        onnx_bytes: &[u8],
        tokenizer: BpeTokenizer,
        dylib_path: Option<&Path>,
    ) -> Result<Self, YivacyError> {
        if onnx_bytes.is_empty() {
            return Err(YivacyError::new(ErrorCode::CorruptPack));
        }
        let env = ort_environment(dylib_path)?;
        let intra_threads = std::thread::available_parallelism()
            .map_or(2, usize::from)
            .clamp(1, 4);
        let session = Session::builder(env)
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?
            .with_optimization_level(GraphOptimizationLevel::Level3)
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?
            .with_intra_threads(intra_threads)
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?
            .with_inter_threads(1)
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?
            .commit_from_memory(onnx_bytes)
            .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;

        validate_input_shape(&session)?;
        Ok(Self {
            session: Mutex::new(session),
            tokenizer,
            cache: Mutex::new(LmScoreCache::default()),
            active_cancellable_run: Mutex::new(None),
        })
    }

    pub(super) fn terminate_cancellable_run(&self) {
        let run_options = self
            .active_cancellable_run
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(opts) = run_options {
            let _ = opts.terminate();
        }
    }

    pub(super) fn knows_char(&self, ch: char) -> bool {
        self.tokenizer
            .token_id(ch.encode_utf8(&mut [0; 4]))
            .is_some()
    }

    pub(super) fn score_next_characters<'a>(
        &self,
        left_context: &str,
        texts: impl Iterator<Item = &'a str>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<f32>> {
        let (mut prefix, prefix_len) =
            self.tokenizer
                .encode_with_context(left_context, "", MAX_SEQ_LEN)?;
        prefix.truncate(prefix_len);
        self.with_logits(prefix, 1, prefix_len, cancellation, |logits, vocab_size| {
            let last_position = &logits[(prefix_len - 1) * vocab_size..];
            // All candidates share the softmax denominator at this position.
            texts
                .map(|text| last_position.get(self.tokenizer.token_id(text)?).copied())
                .collect()
        })
    }

    /// Predicts the `top_k` most likely next characters after `left_context`.
    pub(super) fn predict_next_characters(
        &self,
        left_context: &str,
        top_k: usize,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<CharPrediction>> {
        if top_k == 0 {
            return Some(Vec::new());
        }
        let (mut prefix, prefix_len) =
            self.tokenizer
                .encode_with_context(left_context, "", MAX_SEQ_LEN)?;
        prefix.truncate(prefix_len);
        let char_ids = self.tokenizer.cjk_char_ids();
        self.with_logits(prefix, 1, prefix_len, cancellation, |logits, vocab_size| {
            let last_position = &logits[(prefix_len - 1) * vocab_size..prefix_len * vocab_size];
            Some(select_top_k(last_position, char_ids, top_k))
        })
    }

    pub(crate) fn score_texts(
        &self,
        left_context: &str,
        texts: &[&str],
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<(f32, f32)>> {
        if is_cancelled(cancellation) {
            return None;
        }
        let mut results = vec![(0.0f32, 0.0f32); texts.len()];
        let mut uncached_indices: Vec<usize> = Vec::new();
        let mut uncached_map: HashMap<&str, usize> = HashMap::default();
        let mut uncached_texts: Vec<&str> = Vec::new();

        {
            let mut cache = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (index, &text) in texts.iter().enumerate() {
                if let Some(cached) = cache.get(left_context, text) {
                    results[index] = cached;
                } else {
                    if !uncached_map.contains_key(text) {
                        let unique_id = uncached_texts.len();
                        uncached_map.insert(text, unique_id);
                        uncached_texts.push(text);
                    }
                    uncached_indices.push(index);
                }
            }
        }

        if uncached_texts.is_empty() {
            return Some(results);
        }

        let computed = self.score_uncached_batch(left_context, &uncached_texts, cancellation)?;
        {
            let mut cache = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (&text, &score) in uncached_texts.iter().zip(&computed) {
                cache.insert((left_context.to_owned(), text.to_owned()), score);
            }
        }
        for index in uncached_indices {
            let unique_id = uncached_map[texts[index]];
            results[index] = computed[unique_id];
        }
        Some(results)
    }

    fn score_uncached_batch(
        &self,
        left_context: &str,
        texts: &[&str],
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<(f32, f32)>> {
        if is_cancelled(cancellation) {
            return None;
        }
        let context_ids =
            (!left_context.is_empty()).then(|| self.tokenizer.encode_raw(left_context));
        let encoded: Vec<(Vec<i64>, usize)> = texts
            .iter()
            .map(|text| {
                self.tokenizer
                    .encode_with_context_ids(context_ids.as_deref(), text, MAX_SEQ_LEN)
            })
            .collect::<Option<Vec<_>>>()?;
        let seq_len = encoded.iter().map(|(tokens, _)| tokens.len()).max()?;
        let batch_size = encoded.len();
        let mut input_data = vec![self.tokenizer.pad_id; batch_size * seq_len];
        for (row, (tokens, _)) in encoded.iter().enumerate() {
            let offset = row * seq_len;
            input_data[offset..offset + tokens.len()].copy_from_slice(tokens);
        }

        self.with_logits(
            input_data,
            batch_size,
            seq_len,
            cancellation,
            |logits, out_vocab| {
                let mut scores = Vec::with_capacity(batch_size);
                for (row, (tokens, start)) in encoded.iter().enumerate() {
                    // The encoder includes BOS and at least one scoring target.
                    let targets = &tokens[*start..];
                    if targets.is_empty() {
                        return None;
                    }
                    let first_prediction = row * seq_len + start - 1;
                    let mut sum_nll = 0.0f64;
                    for (offset, &target) in targets.iter().enumerate() {
                        let target_id = usize::try_from(target).ok()?;
                        if target_id >= out_vocab {
                            return None;
                        }
                        let row_start = (first_prediction + offset) * out_vocab;
                        let slice = &logits[row_start..row_start + out_vocab];
                        sum_nll += token_nll(slice, target_id)?;
                        if !sum_nll.is_finite() {
                            return None;
                        }
                    }
                    let mean_nll = sum_nll / targets.len() as f64;
                    let mean_nll = mean_nll as f32;
                    let sum_nll = sum_nll as f32;
                    if !mean_nll.is_finite() || !sum_nll.is_finite() {
                        return None;
                    }
                    scores.push((mean_nll, sum_nll));
                }
                Some(scores)
            },
        )
    }

    fn with_logits<T>(
        &self,
        input_data: Vec<i64>,
        batch_size: usize,
        seq_len: usize,
        cancellation: Option<&AtomicBool>,
        score: impl FnOnce(&[f32], usize) -> Option<T>,
    ) -> Option<T> {
        if is_cancelled(cancellation) {
            return None;
        }
        let input_tensor = Tensor::from_array(([batch_size, seq_len], input_data)).ok()?;
        let mut session = self
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if is_cancelled(cancellation) {
            return None;
        }
        let _active_run: Option<Arc<ort::session::RunOptions>>;
        let outputs = if cancellation.is_some() {
            let run_options = Arc::new(ort::session::RunOptions::new().ok()?);
            *self
                .active_cancellable_run
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) =
                Some(Arc::clone(&run_options));
            let _guard = ActiveRunGuard {
                slot: &self.active_cancellable_run,
            };
            if is_cancelled(cancellation) {
                return None;
            }
            _active_run = Some(run_options);
            let run_options = _active_run.as_deref()?;
            session
                .run_with_options(ort::inputs![input_tensor], run_options)
                .ok()?
        } else {
            session.run(ort::inputs![input_tensor]).ok()?
        };
        let output = outputs.values().next()?;
        let (shape, logits) = output.try_extract_tensor::<f32>().ok()?;
        let dims: &[i64] = shape;
        if dims.len() != 3 {
            return None;
        }
        let out_batch = usize::try_from(dims[0]).ok()?;
        let out_seq = usize::try_from(dims[1]).ok()?;
        let out_vocab = usize::try_from(dims[2]).ok()?;
        if out_batch != batch_size
            || out_seq != seq_len
            || out_vocab < self.tokenizer.min_vocab_size()
        {
            return None;
        }
        let expected_len = out_batch.checked_mul(out_seq)?.checked_mul(out_vocab)?;
        if logits.len() != expected_len || logits.iter().any(|value| !value.is_finite()) {
            return None;
        }

        if is_cancelled(cancellation) {
            return None;
        }
        score(logits, out_vocab)
    }
}

fn validate_input_shape(session: &Session) -> Result<(), YivacyError> {
    let inputs = session.inputs();
    let Some(first) = inputs.first() else {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    };
    let Some(shape) = first.dtype().tensor_shape() else {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    };
    if shape.len() != 2 || shape[1] > 0 {
        return Err(YivacyError::new(ErrorCode::UnsupportedPack));
    }
    Ok(())
}

/// Ranks `ids` by their logit in `row`, descending with token-id tie-breaks.
///
/// `ids` is iterated instead of `0..row.len()` because the model row can be
/// wider than the tokenizer vocabulary.
pub(super) fn select_top_k(
    row: &[f32],
    ids: &[(usize, char)],
    top_k: usize,
) -> Vec<CharPrediction> {
    let mut scored: Vec<(f32, usize, char)> = ids
        .iter()
        .filter_map(|&(id, ch)| row.get(id).map(|&logit| (logit, id, ch)))
        .collect();
    let descending =
        |a: &(f32, usize, char), b: &(f32, usize, char)| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1));
    if top_k < scored.len() {
        scored.select_nth_unstable_by(top_k - 1, descending);
        scored.truncate(top_k);
    }
    scored.sort_unstable_by(descending);
    scored
        .into_iter()
        .map(|(logit, _, ch)| CharPrediction { ch, logit })
        .collect()
}

pub(super) fn token_nll(logits: &[f32], target_id: usize) -> Option<f64> {
    if target_id >= logits.len() {
        return None;
    }
    let mut peak = f64::NEG_INFINITY;
    for &value in logits {
        if !value.is_finite() {
            return None;
        }
        let v = f64::from(value);
        if v > peak {
            peak = v;
        }
    }
    let mut exp_sum = 0.0f64;
    for &value in logits {
        exp_sum += (f64::from(value) - peak).exp();
    }
    if !exp_sum.is_finite() {
        return None;
    }
    let logsumexp = peak + exp_sum.ln();
    let nll = logsumexp - f64::from(logits[target_id]);
    nll.is_finite().then_some(nll)
}
