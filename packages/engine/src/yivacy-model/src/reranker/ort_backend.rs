//! Batched ONNX Runtime TinyLM scoring backend with bounded NLL cache.

use super::tokenizer::BpeTokenizer;
use ort::environment::Environment;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::Tensor;
use rustc_hash::FxHashMap as HashMap;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Mutex, OnceLock};
use yivacy_types::{is_cancelled, ErrorCode, YivacyError};

const MAX_SEQ_LEN: usize = 128;
pub(super) const MAX_NLL_CACHE_ENTRIES: usize = 2048;

pub const RERANKER_ONNX_FILE: &str = "yivacyime_lm.int8.onnx";
pub const RERANKER_TOKENIZER_FILE: &str = "tokenizer.json";
pub const RERANKER_WEIGHTS_FILE: &str = "reranker.json";

/// File paths required to open [`super::NeuralReranker`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NeuralRerankerPaths {
    pub onnx_path: PathBuf,
    pub tokenizer_path: PathBuf,
    pub weights_path: PathBuf,
    pub dylib_path: Option<PathBuf>,
}

impl NeuralRerankerPaths {
    #[must_use]
    pub fn from_dir(dir: impl AsRef<Path>, dylib_path: Option<PathBuf>) -> Self {
        let dir = dir.as_ref();
        Self {
            onnx_path: dir.join(RERANKER_ONNX_FILE),
            tokenizer_path: dir.join(RERANKER_TOKENIZER_FILE),
            weights_path: dir.join(RERANKER_WEIGHTS_FILE),
            dylib_path,
        }
    }
}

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

#[derive(Default)]
pub(super) struct LmScoreCache {
    entries: HashMap<String, (f32, f32)>,
    order: VecDeque<String>,
}

impl LmScoreCache {
    pub(super) fn get(&self, text: &str) -> Option<(f32, f32)> {
        self.entries.get(text).copied()
    }

    pub(super) fn insert(&mut self, text: String, score: (f32, f32)) {
        if let Some(existing) = self.entries.get_mut(&text) {
            *existing = score;
            return;
        }
        if self.entries.len() >= MAX_NLL_CACHE_ENTRIES {
            if let Some(evicted) = self.order.pop_front() {
                self.entries.remove(&evicted);
            }
        }
        self.order.push_back(text.clone());
        self.entries.insert(text, score);
    }
}

pub(crate) struct OrtLmScorer {
    session: Mutex<Session>,
    tokenizer: BpeTokenizer,
    vocab_size: usize,
    cache: Mutex<LmScoreCache>,
}

impl OrtLmScorer {
    pub(crate) fn open(
        onnx_path: &Path,
        tokenizer: BpeTokenizer,
        dylib_path: Option<&Path>,
    ) -> Result<Self, YivacyError> {
        if !onnx_path.is_file() {
            return Err(YivacyError::new(ErrorCode::Io));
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
            .commit_from_file(onnx_path)
            .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;

        validate_input_shape(&session)?;
        let vocab_size = tokenizer.vocab_size();
        Ok(Self {
            session: Mutex::new(session),
            tokenizer,
            vocab_size,
            cache: Mutex::new(LmScoreCache::default()),
        })
    }

    pub(crate) fn score_texts(
        &self,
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
            let cache = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (index, &text) in texts.iter().enumerate() {
                if let Some(cached) = cache.get(text) {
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

        let computed = self.score_uncached_batch(&uncached_texts, cancellation)?;
        {
            let mut cache = self
                .cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            for (&text, &score) in uncached_texts.iter().zip(&computed) {
                cache.insert(text.to_owned(), score);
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
        texts: &[&str],
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<(f32, f32)>> {
        if is_cancelled(cancellation) {
            return None;
        }
        let encoded: Vec<Vec<i64>> = texts
            .iter()
            .map(|text| self.tokenizer.encode_with_specials(text, MAX_SEQ_LEN))
            .collect();
        let max_len = encoded.iter().map(Vec::len).max().unwrap_or(2);
        let seq_len = max_len.clamp(2, MAX_SEQ_LEN);
        let batch_size = encoded.len();
        let mut input_data = vec![self.tokenizer.pad_id; batch_size * seq_len];
        for (row, tokens) in encoded.iter().enumerate() {
            let copy_len = tokens.len().min(seq_len);
            let offset = row * seq_len;
            input_data[offset..offset + copy_len].copy_from_slice(&tokens[..copy_len]);
        }

        if is_cancelled(cancellation) {
            return None;
        }
        let input_tensor = Tensor::from_array(([batch_size, seq_len], input_data)).ok()?;
        let mut session = self
            .session
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let outputs = session.run(ort::inputs![input_tensor]).ok()?;
        let (shape, logits) = outputs[0].try_extract_tensor::<f32>().ok()?;
        let dims: &[i64] = shape;
        if dims.len() != 3 {
            return None;
        }
        let out_batch = usize::try_from(dims[0]).ok()?;
        let out_seq = usize::try_from(dims[1]).ok()?;
        let out_vocab = usize::try_from(dims[2]).ok()?;
        if out_batch != batch_size || out_seq != seq_len || out_vocab < self.vocab_size {
            return None;
        }

        if is_cancelled(cancellation) {
            return None;
        }
        let mut scores = Vec::with_capacity(batch_size);
        for (row, tokens) in encoded.iter().enumerate() {
            let active_len = tokens.len().min(seq_len);
            if active_len < 2 {
                scores.push((0.0, 0.0));
                continue;
            }
            let mut sum_nll = 0.0f64;
            for pos in 0..(active_len - 1) {
                let target_id = usize::try_from(tokens[pos + 1]).ok()?;
                if target_id >= out_vocab {
                    return None;
                }
                let row_start = (row * out_seq + pos) * out_vocab;
                let slice = &logits[row_start..row_start + out_vocab];
                sum_nll += token_nll(slice, target_id);
            }
            let mean_nll = sum_nll / (active_len - 1) as f64;
            scores.push((mean_nll as f32, sum_nll as f32));
        }
        Some(scores)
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

fn token_nll(logits: &[f32], target_id: usize) -> f64 {
    let mut peak = f64::NEG_INFINITY;
    for &value in logits {
        let v = f64::from(value);
        if v > peak {
            peak = v;
        }
    }
    let mut exp_sum = 0.0f64;
    for &value in logits {
        exp_sum += (f64::from(value) - peak).exp();
    }
    let logsumexp = peak + exp_sum.ln();
    logsumexp - f64::from(logits[target_id])
}
