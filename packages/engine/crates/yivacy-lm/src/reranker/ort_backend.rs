//! Batched ONNX Runtime TinyLM scoring backend with bounded NLL cache.

use super::tokenizer::{context_layout, BpeTokenizer, ScopedTokenCache};
use super::CharPrediction;
use ort::environment::Environment;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::Session;
use ort::value::Tensor;
use rustc_hash::FxHashMap as HashMap;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use yivacy_types::{is_cancelled, ErrorCode, YivacyError};

use super::RERANKER_MAX_SEQUENCE_LENGTH;
pub(super) const MAX_NLL_CACHE_ENTRIES: usize = 2048;

/// Default capacity for the bounded last-position logits LRU cache.
///
/// Each entry holds one full vocabulary row (~28.6 KiB for the bundled 7320-dim
/// model), so four lazily allocated entries cap memory near 114 KiB while
/// covering repeated refreshes, backspace/retype, and short context toggles.
pub(super) const DEFAULT_LAST_LOGITS_CACHE_ENTRIES: usize = 4;

static NEXT_MODEL_ID: AtomicU64 = AtomicU64::new(1);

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

struct CacheEntry {
    key: Arc<(String, String)>,
    score: LmTextScore,
    #[cfg(feature = "evaluation-diagnostics")]
    details: crate::diagnostics::TokenLoss,
    last_used: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct LmTextScore {
    /// Mean token NLL over the candidate and its trailing EOS token.
    pub(super) mean_nll: f32,
    /// Sum of token NLLs over the candidate and its trailing EOS token.
    pub(super) sum_nll: f32,
    /// Mean token NLL over the candidate tokens only.
    pub(super) mean_nll_no_eos: f32,
    /// Sum of token NLLs over the candidate tokens only.
    pub(super) sum_nll_no_eos: f32,
    /// NLL of the trailing EOS token.
    pub(super) eos_nll: f32,
}

pub(super) struct LmScoreCache {
    indices: HashMap<Arc<(String, String)>, usize>,
    entries: Vec<CacheEntry>,
    lookup: (String, String),
    lru_queue: VecDeque<(usize, u64)>,
    tick: u64,
}

impl Default for LmScoreCache {
    fn default() -> Self {
        Self {
            indices: HashMap::default(),
            entries: Vec::new(),
            lookup: Default::default(),
            lru_queue: VecDeque::with_capacity(2 * MAX_NLL_CACHE_ENTRIES),
            tick: 0,
        }
    }
}

impl LmScoreCache {
    fn touch(&mut self, index: usize) {
        self.tick += 1;
        self.entries[index].last_used = self.tick;
        if self.lru_queue.len() == 2 * MAX_NLL_CACHE_ENTRIES {
            self.lru_queue
                .retain(|&(slot, stamp)| self.entries[slot].last_used == stamp);
        }
        self.lru_queue.push_back((index, self.tick));
    }

    pub(super) fn prepare_context(&mut self, left_context: &str) -> bool {
        if left_context.len() > self.lookup.0.capacity() {
            return false;
        }
        left_context.clone_into(&mut self.lookup.0);
        true
    }

    pub(super) fn get_with_prepared_context(&mut self, text: &str) -> Option<LmTextScore> {
        if text.len() > self.lookup.1.capacity() {
            return None;
        }
        text.clone_into(&mut self.lookup.1);
        let index = *self.indices.get(&self.lookup)?;
        self.touch(index);
        #[cfg(feature = "evaluation-diagnostics")]
        self.entries[index].details.record(
            text,
            (
                self.entries[index].score.mean_nll,
                self.entries[index].score.sum_nll,
            ),
        );
        Some(self.entries[index].score)
    }

    #[cfg(test)]
    pub(super) fn get(&mut self, left_context: &str, text: &str) -> Option<LmTextScore> {
        // Insert reserves both buffers, so any longer input is necessarily a miss.
        if !self.prepare_context(left_context) {
            return None;
        }
        self.get_with_prepared_context(text)
    }

    pub(super) fn insert(&mut self, key: (String, String), score: LmTextScore) -> usize {
        if let Some(&index) = self.indices.get(&key) {
            self.entries[index].score = score;
            self.touch(index);
            return index;
        }
        self.lookup.0.clear();
        self.lookup.1.clear();
        self.lookup.0.reserve(key.0.len());
        self.lookup.1.reserve(key.1.len());
        let key = Arc::new(key);
        let entry = CacheEntry {
            key: Arc::clone(&key),
            score,
            #[cfg(feature = "evaluation-diagnostics")]
            details: Default::default(),
            last_used: 0,
        };
        let index = if self.entries.len() == MAX_NLL_CACHE_ENTRIES {
            let victim = loop {
                let (slot, stamp) = self
                    .lru_queue
                    .pop_front()
                    .expect("full cache has a live entry");
                if self.entries[slot].last_used == stamp {
                    break slot;
                }
            };
            self.indices.remove(self.entries[victim].key.as_ref());
            self.entries[victim] = entry;
            victim
        } else {
            self.entries.push(entry);
            self.entries.len() - 1
        };
        self.indices.insert(key, index);
        self.touch(index);
        index
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) enum ContextSource {
    Session,
    Host,
}

impl From<super::TextScoringContext<&str>> for ContextSource {
    fn from(context: super::TextScoringContext<&str>) -> Self {
        match context {
            super::TextScoringContext::Session(_) => Self::Session,
            super::TextScoringContext::Host(_) => Self::Host,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(super) struct SpecialTokens {
    pub(super) pad_id: i64,
    pub(super) unk_id: i64,
    pub(super) bos_id: i64,
    pub(super) eos_id: i64,
}

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
pub(super) struct LastLogitsCacheKey {
    pub(super) model_id: u64,
    pub(super) context_source: ContextSource,
    pub(super) special_tokens: SpecialTokens,
    pub(super) prefix_tokens: Box<[i64]>,
}

impl LastLogitsCacheKey {
    fn matches(
        &self,
        model_id: u64,
        context_source: ContextSource,
        special_tokens: SpecialTokens,
        prefix_tokens: &[i64],
    ) -> bool {
        self.model_id == model_id
            && self.context_source == context_source
            && self.special_tokens == special_tokens
            && self.prefix_tokens.as_ref() == prefix_tokens
    }
}

struct LastLogitsEntry {
    key: LastLogitsCacheKey,
    logits: Vec<f32>,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct LastLogitsCacheStats {
    pub(super) hits: u64,
    pub(super) misses: u64,
    pub(super) evictions: u64,
    pub(super) bypasses: u64,
    pub(super) entries: usize,
}

/// Bounded in-memory LRU cache for last-position raw logits vectors.
///
/// Entries are ordered from least-recently-used (`entries[0]`) to
/// most-recently-used (`entries.last()`). Lookups borrow the stored slice
/// directly without cloning the logits vector.
pub(super) struct LastLogitsCache {
    max_entries: usize,
    generation: u64,
    entries: Vec<LastLogitsEntry>,
    #[cfg(test)]
    stats: LastLogitsCacheStats,
}

impl Default for LastLogitsCache {
    fn default() -> Self {
        Self::with_capacity(DEFAULT_LAST_LOGITS_CACHE_ENTRIES)
    }
}

impl LastLogitsCache {
    pub(super) fn with_capacity(max_entries: usize) -> Self {
        Self {
            max_entries,
            generation: 0,
            entries: Vec::new(),
            #[cfg(test)]
            stats: LastLogitsCacheStats::default(),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(super) fn generation(&self) -> u64 {
        self.generation
    }

    pub(super) fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.entries.clear();
        self.entries.shrink_to_fit();
        #[cfg(test)]
        {
            self.stats.entries = 0;
        }
    }

    #[cfg(test)]
    pub(super) fn record_bypass(&mut self) {
        self.stats.bypasses += 1;
    }

    #[cfg(test)]
    pub(super) fn stats(&self) -> LastLogitsCacheStats {
        LastLogitsCacheStats {
            entries: self.entries.len(),
            ..self.stats
        }
    }

    #[cfg(test)]
    pub(super) fn reset_stats(&mut self) {
        self.stats = LastLogitsCacheStats {
            entries: self.entries.len(),
            ..Default::default()
        };
    }

    #[cfg(test)]
    pub(super) fn allocated_bytes(&self) -> usize {
        let vec_shell = self.entries.capacity() * std::mem::size_of::<LastLogitsEntry>();
        let payloads: usize = self
            .entries
            .iter()
            .map(|entry| {
                entry.logits.capacity() * std::mem::size_of::<f32>()
                    + entry.key.prefix_tokens.len() * std::mem::size_of::<i64>()
            })
            .sum();
        vec_shell + payloads
    }

    /// Looks up `key` parts without allocating and promotes a hit to MRU.
    /// Returns the borrowed logits slice on hit, or `None` on miss.
    pub(super) fn get(
        &mut self,
        model_id: u64,
        context_source: ContextSource,
        special_tokens: SpecialTokens,
        prefix_tokens: &[i64],
    ) -> Option<&[f32]> {
        let pos = self.entries.iter().rposition(|entry| {
            entry
                .key
                .matches(model_id, context_source, special_tokens, prefix_tokens)
        });
        let Some(pos) = pos else {
            #[cfg(test)]
            {
                self.stats.misses += 1;
            }
            return None;
        };
        let last = self.entries.len() - 1;
        if pos != last {
            self.entries[pos..].rotate_left(1);
        }
        #[cfg(test)]
        {
            self.stats.hits += 1;
        }
        Some(
            self.entries
                .last()
                .expect("matched cache entry must exist")
                .logits
                .as_slice(),
        )
    }

    pub(super) fn insert(
        &mut self,
        expected_generation: u64,
        key: LastLogitsCacheKey,
        logits: &[f32],
    ) {
        if expected_generation != self.generation || self.max_entries == 0 {
            return;
        }
        // Drop entries produced by an earlier model instance when switching models.
        if self
            .entries
            .iter()
            .any(|entry| entry.key.model_id != key.model_id)
        {
            self.entries.clear();
        }
        if let Some(pos) = self.entries.iter().rposition(|entry| entry.key == key) {
            let target = &mut self.entries[pos].logits;
            copy_logits_into(target, logits);
            let last = self.entries.len() - 1;
            if pos != last {
                self.entries[pos..].rotate_left(1);
            }
            #[cfg(test)]
            {
                self.stats.entries = self.entries.len();
            }
            return;
        }
        if self.entries.len() < self.max_entries {
            self.entries.push(LastLogitsEntry {
                key,
                logits: logits.to_vec(),
            });
        } else {
            let victim = &mut self.entries[0];
            victim.key = key;
            copy_logits_into(&mut victim.logits, logits);
            if self.entries.len() > 1 {
                self.entries.rotate_left(1);
            }
            #[cfg(test)]
            {
                self.stats.evictions += 1;
            }
        }
        #[cfg(test)]
        {
            self.stats.entries = self.entries.len();
        }
    }
}

fn copy_logits_into(dest: &mut Vec<f32>, src: &[f32]) {
    if dest.len() == src.len() {
        dest.copy_from_slice(src);
    } else {
        dest.clear();
        dest.extend_from_slice(src);
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct EncodedRow {
    pub(super) cand_offset: usize,
    pub(super) cand_len: usize,
    pub(super) candidate_start: usize,
    pub(super) has_eos: bool,
}

impl EncodedRow {
    pub(super) fn total_len(self) -> usize {
        self.candidate_start + self.cand_len + usize::from(self.has_eos)
    }

    pub(super) fn target_count(self) -> usize {
        self.cand_len + usize::from(self.has_eos)
    }
}

pub(super) struct PreparedBatch<'a> {
    pub(super) input_data: Vec<i64>,
    pub(super) batch_size: usize,
    pub(super) seq_len: usize,
    pub(super) rows: Vec<EncodedRow>,
    pub(super) token_cache: ScopedTokenCache<'a>,
}

pub(crate) struct OrtLmScorer {
    model_id: u64,
    session: Mutex<Session>,
    tokenizer: BpeTokenizer,
    cache: Mutex<LmScoreCache>,
    last_logits_cache: Mutex<LastLogitsCache>,
    active_cancellable_run: Mutex<Option<Arc<ort::session::RunOptions>>>,
    #[cfg(test)]
    onnx_calls: AtomicU64,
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
            model_id: NEXT_MODEL_ID.fetch_add(1, Ordering::Relaxed),
            session: Mutex::new(session),
            tokenizer,
            cache: Mutex::new(LmScoreCache::default()),
            last_logits_cache: Mutex::new(LastLogitsCache::default()),
            active_cancellable_run: Mutex::new(None),
            #[cfg(test)]
            onnx_calls: AtomicU64::new(0),
        })
    }

    #[cfg(test)]
    pub(super) fn cache_for_test(&self) -> std::sync::MutexGuard<'_, LmScoreCache> {
        self.cache.lock().unwrap()
    }

    #[cfg(test)]
    pub(super) fn last_logits_cache_for_test(&self) -> std::sync::MutexGuard<'_, LastLogitsCache> {
        self.last_logits_cache.lock().unwrap()
    }

    #[cfg(test)]
    pub(super) fn onnx_call_count(&self) -> u64 {
        self.onnx_calls.load(Ordering::Relaxed)
    }

    #[cfg(test)]
    pub(super) fn reset_onnx_call_count(&self) {
        self.onnx_calls.store(0, Ordering::Relaxed);
    }

    #[cfg(test)]
    pub(super) fn model_id(&self) -> u64 {
        self.model_id
    }

    fn special_tokens(&self) -> SpecialTokens {
        SpecialTokens {
            pad_id: self.tokenizer.pad_id,
            unk_id: self.tokenizer.unk_id,
            bos_id: self.tokenizer.bos_id,
            eos_id: self.tokenizer.eos_id,
        }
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
        let context_source = ContextSource::from(context);
        let use_cache = context_source == ContextSource::Session;
        let mut prefix_buf = [0i64; 1 + super::RERANKER_CONTEXT_CHARS];
        let prefix_len = self.tokenizer.encode_context_prefix_into(
            context.text(),
            RERANKER_MAX_SEQUENCE_LENGTH,
            &mut prefix_buf,
        )?;
        let prefix = &prefix_buf[..prefix_len];
        let special_tokens = self.special_tokens();
        let target_cache = cache.unwrap_or(&self.last_logits_cache);
        let lock_cache = || {
            target_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        let captured_generation = if use_cache {
            let mut guard = lock_cache();
            if let Some(last_position) =
                guard.get(self.model_id, context_source, special_tokens, prefix)
            {
                return score(last_position);
            }
            guard.generation()
        } else {
            #[cfg(test)]
            lock_cache().record_bypass();
            0
        };
        let cache_key = use_cache.then(|| LastLogitsCacheKey {
            model_id: self.model_id,
            context_source,
            special_tokens,
            prefix_tokens: Box::from(prefix),
        });
        self.with_logits(
            prefix.to_vec(),
            1,
            prefix_len,
            cancellation,
            |logits, vocab_size| {
                let last_position = &logits[(prefix_len - 1) * vocab_size..prefix_len * vocab_size];
                if let Some(key) = cache_key {
                    lock_cache().insert(captured_generation, key, last_position);
                }
                score(last_position)
            },
        )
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
                scores.push(*last_position.get(self.tokenizer.token_id(text)?)?);
            }
            Some(scores)
        })
    }

    /// Predicts the `top_k` most likely next characters after `context`.
    pub(super) fn predict_next_characters(
        &self,
        context: super::TextScoringContext<&str>,
        top_k: usize,
        cache: Option<&Mutex<LastLogitsCache>>,
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<CharPrediction>> {
        if top_k == 0 {
            return Some(Vec::new());
        }
        let char_ids = self.tokenizer.cjk_char_ids();
        self.with_last_position_logits(context, cache, cancellation, |last_position| {
            Some(select_top_k(last_position, char_ids, top_k))
        })
    }

    pub(crate) fn score_texts(
        &self,
        context: super::TextScoringContext<&str>,
        texts: &[&str],
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<LmTextScore>> {
        if is_cancelled(cancellation) {
            return None;
        }
        let (left_context, use_shared_cache) = match context {
            super::TextScoringContext::Session(text) => (text, true),
            super::TextScoringContext::Host(text) => (text, false),
        };
        let lock_cache = || {
            self.cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        let mut results = vec![LmTextScore::default(); texts.len()];
        let mut uncached_indices = Vec::new();
        let mut uncached_map: HashMap<&str, usize> = HashMap::default();
        let mut uncached_texts: Vec<&str> = Vec::new();

        {
            let mut cache = use_shared_cache.then(lock_cache);
            let context_ready = cache
                .as_mut()
                .is_some_and(|cache| cache.prepare_context(left_context));
            for (index, &text) in texts.iter().enumerate() {
                if let Some(cached) = cache
                    .as_mut()
                    .filter(|_| context_ready)
                    .and_then(|cache| cache.get_with_prepared_context(text))
                {
                    results[index] = cached;
                } else {
                    if uncached_texts.is_empty() {
                        let remaining = texts.len() - index;
                        uncached_indices.reserve(remaining);
                        uncached_map.reserve(remaining);
                        uncached_texts.reserve(remaining);
                    }
                    let unique_idx = *uncached_map.entry(text).or_insert_with(|| {
                        let unique_id = uncached_texts.len();
                        uncached_texts.push(text);
                        unique_id
                    });
                    uncached_indices.push((index, unique_idx));
                }
            }
        }

        if uncached_texts.is_empty() {
            return Some(results);
        }

        #[cfg(feature = "evaluation-diagnostics")]
        let mut details = Vec::new();
        let computed = self.score_uncached_batch_unique(
            left_context,
            &uncached_texts,
            cancellation,
            #[cfg(feature = "evaluation-diagnostics")]
            &mut details,
        )?;
        if let Some(mut cache) = use_shared_cache.then(lock_cache) {
            for (row, (&text, &score)) in uncached_texts.iter().zip(&computed).enumerate() {
                let index = cache.insert((left_context.to_owned(), text.to_owned()), score);
                #[cfg(feature = "evaluation-diagnostics")]
                {
                    let loss = details[row];
                    cache.entries[index].details = loss;
                    loss.record(text, (score.mean_nll, score.sum_nll));
                }
                #[cfg(not(feature = "evaluation-diagnostics"))]
                let _ = (row, index);
            }
        }
        for (index, unique_idx) in uncached_indices {
            results[index] = computed[unique_idx];
        }
        Some(results)
    }

    #[cfg(test)]
    pub(super) fn tokenizer(&self) -> &BpeTokenizer {
        &self.tokenizer
    }

    pub(super) fn prepare_batch<'a>(
        &self,
        left_context: &str,
        texts: &[&'a str],
        deduplicate: bool,
    ) -> Option<PreparedBatch<'a>> {
        let estimated_tokens: usize = texts.iter().map(|t| t.chars().count()).sum();
        let mut token_cache = if deduplicate {
            ScopedTokenCache::with_capacity(texts.len(), estimated_tokens)
        } else {
            ScopedTokenCache::with_token_capacity(estimated_tokens)
        };
        let mut context_buf = [0i64; super::RERANKER_CONTEXT_CHARS];
        let context_ids = (!left_context.is_empty()).then(|| {
            let count = self.tokenizer.encode_context_tail_into(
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
            let (cand_offset, cand_len) = if deduplicate {
                token_cache.encode_candidate(&self.tokenizer, text)
            } else {
                token_cache.encode_candidate_unique(&self.tokenizer, text)
            };
            let (_context_len, candidate_start, has_eos) =
                context_layout(context_ids, cand_len, RERANKER_MAX_SEQUENCE_LENGTH)?;
            let row = EncodedRow {
                cand_offset,
                cand_len,
                candidate_start,
                has_eos,
            };
            seq_len = seq_len.max(row.total_len());
            rows.push(row);
        }
        let batch_size = rows.len();
        if batch_size == 0 {
            return None;
        }
        let context_slice = context_ids.unwrap_or(&[]);
        let mut input_data = vec![self.tokenizer.pad_id; batch_size * seq_len];
        for (row_idx, row) in rows.iter().enumerate() {
            let offset = row_idx * seq_len;
            let dst = &mut input_data[offset..offset + row.total_len()];
            dst[0] = self.tokenizer.bos_id;
            let context_len = row.candidate_start - 1;
            dst[1..row.candidate_start]
                .copy_from_slice(&context_slice[context_slice.len() - context_len..]);
            let cand_end = row.candidate_start + row.cand_len;
            dst[row.candidate_start..cand_end]
                .copy_from_slice(token_cache.tokens(row.cand_offset, row.cand_len));
            if row.has_eos {
                dst[cand_end] = self.tokenizer.eos_id;
            }
        }
        Some(PreparedBatch {
            input_data,
            batch_size,
            seq_len,
            rows,
            token_cache,
        })
    }

    #[cfg(test)]
    pub(super) fn score_uncached_batch(
        &self,
        left_context: &str,
        texts: &[&str],
        cancellation: Option<&AtomicBool>,
        #[cfg(feature = "evaluation-diagnostics")] details: &mut Vec<crate::diagnostics::TokenLoss>,
    ) -> Option<Vec<LmTextScore>> {
        self.score_uncached_batch_impl(
            left_context,
            texts,
            true,
            cancellation,
            #[cfg(feature = "evaluation-diagnostics")]
            details,
        )
    }

    fn score_uncached_batch_unique(
        &self,
        left_context: &str,
        texts: &[&str],
        cancellation: Option<&AtomicBool>,
        #[cfg(feature = "evaluation-diagnostics")] details: &mut Vec<crate::diagnostics::TokenLoss>,
    ) -> Option<Vec<LmTextScore>> {
        self.score_uncached_batch_impl(
            left_context,
            texts,
            false,
            cancellation,
            #[cfg(feature = "evaluation-diagnostics")]
            details,
        )
    }

    fn score_uncached_batch_impl(
        &self,
        left_context: &str,
        texts: &[&str],
        deduplicate: bool,
        cancellation: Option<&AtomicBool>,
        #[cfg(feature = "evaluation-diagnostics")] details: &mut Vec<crate::diagnostics::TokenLoss>,
    ) -> Option<Vec<LmTextScore>> {
        if is_cancelled(cancellation) {
            return None;
        }
        let PreparedBatch {
            input_data,
            batch_size,
            seq_len,
            rows,
            token_cache,
        } = self.prepare_batch(left_context, texts, deduplicate)?;

        self.with_logits(
            input_data,
            batch_size,
            seq_len,
            cancellation,
            |logits, out_vocab| {
                let mut scores = Vec::with_capacity(batch_size);
                for (row_idx, row) in rows.iter().enumerate() {
                    // The encoder includes BOS and at least one scoring target.
                    let target_count = row.target_count();
                    if target_count == 0 {
                        return None;
                    }
                    let first_prediction = row_idx * seq_len + row.candidate_start - 1;
                    let cand_tokens = token_cache.tokens(row.cand_offset, row.cand_len);
                    let mut sum_nll = 0.0f64;
                    let mut sum_nll_no_eos = 0.0f64;
                    let mut count_no_eos = 0usize;
                    let mut eos = None;
                    let targets = cand_tokens
                        .iter()
                        .copied()
                        .chain(row.has_eos.then_some(self.tokenizer.eos_id));
                    for (offset, target) in targets.enumerate() {
                        let target_id = usize::try_from(target).ok()?;
                        if target_id >= out_vocab {
                            return None;
                        }
                        let row_start = (first_prediction + offset) * out_vocab;
                        let slice = &logits[row_start..row_start + out_vocab];
                        let loss = token_nll(slice, target_id)?;
                        sum_nll += loss;
                        let is_eos = offset + 1 == target_count && target == self.tokenizer.eos_id;
                        if !is_eos {
                            sum_nll_no_eos += loss;
                            count_no_eos += 1;
                        }
                        if is_eos {
                            eos = Some(loss);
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
        #[cfg(test)]
        self.onnx_calls.fetch_add(1, Ordering::Relaxed);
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
