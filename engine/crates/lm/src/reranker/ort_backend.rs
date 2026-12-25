//! Batched ONNX Runtime TinyLM scoring backend with bounded NLL cache.

use super::CharPrediction;
use super::tokenizer::{BpeTokenizer, ScopedTokenCache, context_layout};
use ort::environment::Environment;
use ort::session::Session;
use ort::session::builder::{GraphOptimizationLevel, PrepackedWeights};
use ort::value::Tensor;
use rustc_hash::{FxBuildHasher, FxHashMap as HashMap};
use std::collections::{HashMap as StdHashMap, VecDeque};
use std::hash::BuildHasher;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use yivacy_types::{ErrorCode, YivacyError, is_cancelled};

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

struct ContextSlot<S> {
    key: Arc<str>,
    scores: StdHashMap<Arc<str>, usize, S>,
}

struct CacheEntry {
    ctx_slot: usize,
    text: Arc<str>,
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

/// Bounded LRU score cache keyed by `(left_context, text)` without allocating on lookup.
///
/// Grouping entries by `left_context` hashes the context once per batch rather than
/// once per candidate while keeping exact string equality for both context and candidate.
pub(super) struct LmScoreCache<S = FxBuildHasher> {
    contexts: StdHashMap<Arc<str>, usize, S>,
    context_slots: Vec<Option<ContextSlot<S>>>,
    free_context_slots: Vec<usize>,
    entries: Vec<CacheEntry>,
    lru_queue: VecDeque<(usize, u64)>,
    tick: u64,
    hash_builder: S,
}

impl Default for LmScoreCache<FxBuildHasher> {
    fn default() -> Self {
        Self::new_with_hasher(FxBuildHasher)
    }
}

impl<S: BuildHasher + Clone> LmScoreCache<S> {
    fn new_with_hasher(hash_builder: S) -> Self {
        Self {
            contexts: StdHashMap::with_hasher(hash_builder.clone()),
            context_slots: Vec::new(),
            free_context_slots: Vec::new(),
            entries: Vec::new(),
            lru_queue: VecDeque::with_capacity(2 * MAX_NLL_CACHE_ENTRIES),
            tick: 0,
            hash_builder,
        }
    }

    #[cfg(test)]
    pub(super) fn with_hasher(hash_builder: S) -> Self {
        Self::new_with_hasher(hash_builder)
    }

    #[cfg(test)]
    pub(super) fn live_context_count(&self) -> usize {
        self.contexts.len()
    }

    #[cfg(test)]
    pub(super) fn entry_count(&self) -> usize {
        self.entries.len()
    }

    fn touch(&mut self, index: usize) {
        self.tick += 1;
        self.entries[index].last_used = self.tick;
        if self.lru_queue.len() == 2 * MAX_NLL_CACHE_ENTRIES {
            self.lru_queue
                .retain(|&(slot, stamp)| self.entries[slot].last_used == stamp);
        }
        self.lru_queue.push_back((index, self.tick));
    }

    pub(super) fn prepare_context(&self, left_context: &str) -> Option<usize> {
        if self.contexts.is_empty() {
            return None;
        }
        self.contexts.get(left_context).copied()
    }

    pub(super) fn get_with_prepared_context(
        &mut self,
        ctx_slot: usize,
        text: &str,
    ) -> Option<LmTextScore> {
        let index = *self.context_slots[ctx_slot]
            .as_ref()
            .expect("prepared context slot must be live")
            .scores
            .get(text)?;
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
        let ctx_slot = self.prepare_context(left_context)?;
        self.get_with_prepared_context(ctx_slot, text)
    }

    pub(super) fn get_or_create_context(&mut self, left_context: &str) -> usize {
        if let Some(&slot) = self.contexts.get(left_context) {
            return slot;
        }
        let key: Arc<str> = Arc::from(left_context);
        let slot_data = ContextSlot {
            key: Arc::clone(&key),
            scores: StdHashMap::with_hasher(self.hash_builder.clone()),
        };
        let slot_idx = if let Some(reused) = self.free_context_slots.pop() {
            self.context_slots[reused] = Some(slot_data);
            reused
        } else {
            let idx = self.context_slots.len();
            self.context_slots.push(Some(slot_data));
            idx
        };
        self.contexts.insert(key, slot_idx);
        slot_idx
    }

    fn reclaim_context_slot(&mut self, ctx_slot: usize) {
        if let Some(removed) = self.context_slots[ctx_slot].take() {
            self.contexts.remove(removed.key.as_ref());
            self.free_context_slots.push(ctx_slot);
        }
    }

    fn remove_from_context(&mut self, ctx_slot: usize, text: &str, reclaim_if_empty: bool) {
        let is_empty = {
            let slot = self.context_slots[ctx_slot]
                .as_mut()
                .expect("cache entry references live context slot");
            slot.scores.remove(text);
            slot.scores.is_empty()
        };
        if is_empty && reclaim_if_empty {
            self.reclaim_context_slot(ctx_slot);
        }
    }

    pub(super) fn insert_in_context(
        &mut self,
        ctx_slot: usize,
        text: &str,
        score: LmTextScore,
        #[cfg(feature = "evaluation-diagnostics")] details: crate::diagnostics::TokenLoss,
    ) -> usize {
        if let Some(&index) = self.context_slots[ctx_slot]
            .as_ref()
            .expect("target context slot must be live")
            .scores
            .get(text)
        {
            self.entries[index].score = score;
            #[cfg(feature = "evaluation-diagnostics")]
            {
                self.entries[index].details = details;
            }
            self.touch(index);
            return index;
        }
        let text_key: Arc<str> = Arc::from(text);
        let entry = CacheEntry {
            ctx_slot,
            text: Arc::clone(&text_key),
            score,
            #[cfg(feature = "evaluation-diagnostics")]
            details,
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
            let victim_ctx = self.entries[victim].ctx_slot;
            let evicted = std::mem::replace(&mut self.entries[victim], entry);
            // Keep `ctx_slot` live even if the evicted entry was temporarily its last one.
            self.remove_from_context(victim_ctx, evicted.text.as_ref(), victim_ctx != ctx_slot);
            victim
        } else {
            self.entries.push(entry);
            self.entries.len() - 1
        };
        self.context_slots[ctx_slot]
            .as_mut()
            .expect("target context slot must be live")
            .scores
            .insert(text_key, index);
        self.touch(index);
        index
    }

    #[cfg(test)]
    pub(super) fn insert(&mut self, left_context: &str, text: &str, score: LmTextScore) -> usize {
        let ctx_slot = self.get_or_create_context(left_context);
        self.insert_in_context(
            ctx_slot,
            text,
            score,
            #[cfg(feature = "evaluation-diagnostics")]
            Default::default(),
        )
    }
}

/// Above this unique-candidate count, batch deduplication switches from linear scan to a hash map.
const INLINE_DEDUP_LIMIT: usize = 16;

struct UncachedBatch<'a> {
    texts: Vec<&'a str>,
    indices: Vec<(usize, usize)>,
    map: HashMap<&'a str, usize>,
}

impl<'a> UncachedBatch<'a> {
    fn new() -> Self {
        Self {
            texts: Vec::new(),
            indices: Vec::new(),
            map: HashMap::default(),
        }
    }

    fn is_empty(&self) -> bool {
        self.texts.is_empty()
    }

    fn find(&self, text: &str) -> Option<usize> {
        if self.texts.is_empty() {
            return None;
        }
        if !self.map.is_empty() {
            self.map.get(text).copied()
        } else {
            self.texts.iter().position(|&existing| existing == text)
        }
    }

    fn record_duplicate(&mut self, result_index: usize, unique_idx: usize) {
        self.indices.push((result_index, unique_idx));
    }

    fn push_unique(&mut self, result_index: usize, text: &'a str, remaining: usize) {
        if self.texts.is_empty() {
            self.texts.reserve(remaining);
            self.indices.reserve(remaining);
        }
        let unique_idx = self.texts.len();
        self.texts.push(text);
        self.indices.push((result_index, unique_idx));
        if self.map.is_empty() && self.texts.len() > INLINE_DEDUP_LIMIT {
            self.map.reserve(self.texts.len() + remaining - 1);
            for (idx, &existing) in self.texts.iter().enumerate() {
                self.map.insert(existing, idx);
            }
        } else if !self.map.is_empty() {
            self.map.insert(text, unique_idx);
        }
    }

    /// Deduplicates `texts` into `self`, returning `false` when every slice is already unique.
    fn deduplicate(&mut self, texts: &[&'a str]) -> bool {
        if texts.len() <= 1 {
            return false;
        }
        let mut map: HashMap<&'a str, usize> = HashMap::default();
        for (index, &text) in texts.iter().enumerate() {
            let duplicate = if !map.is_empty() {
                map.get(text).copied()
            } else {
                texts[..index].iter().position(|&existing| existing == text)
            };
            if let Some(first) = duplicate {
                self.map = map;
                self.texts.reserve(texts.len() - 1);
                self.indices.reserve(texts.len());
                self.texts.extend_from_slice(&texts[..index]);
                self.indices.extend((0..index).map(|i| (i, i)));
                self.record_duplicate(index, first);
                for (later_idx, &later) in texts.iter().enumerate().skip(index + 1) {
                    if let Some(pos) = self.find(later) {
                        self.record_duplicate(later_idx, pos);
                    } else {
                        self.push_unique(later_idx, later, texts.len() - later_idx);
                    }
                }
                return true;
            }
            if index == INLINE_DEDUP_LIMIT {
                map.reserve(texts.len());
                for (prev, &existing) in texts[..index].iter().enumerate() {
                    map.insert(existing, prev);
                }
            }
            if !map.is_empty() {
                map.insert(text, index);
            }
        }
        false
    }
}

struct LastLogitsEntry {
    prefix_tokens: Box<[i64]>,
    logits: Vec<f32>,
}

/// Bounded in-memory LRU cache for last-position raw logits vectors.
///
/// Entries are ordered from least-recently-used (`entries[0]`) to
/// most-recently-used (`entries.last()`). Lookups borrow the stored slice
/// directly without cloning the logits vector.
pub(super) struct LastLogitsCache {
    max_entries: usize,
    model_id: u64,
    generation: u64,
    entries: Vec<LastLogitsEntry>,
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
            model_id: 0,
            generation: 0,
            entries: Vec::new(),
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
        self.model_id = 0;
        self.entries.clear();
        self.entries.shrink_to_fit();
    }

    /// Looks up `(model_id, prefix_tokens)` without allocating and promotes a hit to MRU.
    /// Returns the borrowed logits slice on hit, or `None` on miss.
    pub(super) fn get(&mut self, model_id: u64, prefix_tokens: &[i64]) -> Option<&[f32]> {
        if self.model_id != model_id {
            return None;
        }
        let pos = self
            .entries
            .iter()
            .rposition(|entry| entry.prefix_tokens.as_ref() == prefix_tokens)?;
        let last = self.entries.len() - 1;
        if pos != last {
            self.entries[pos..].rotate_left(1);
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
        model_id: u64,
        prefix_tokens: Box<[i64]>,
        logits: &[f32],
    ) {
        if expected_generation != self.generation || self.max_entries == 0 {
            return;
        }
        // Drop entries produced by an earlier model instance when switching models.
        if self.model_id != model_id {
            self.entries.clear();
            self.model_id = model_id;
        }
        if let Some(pos) = self
            .entries
            .iter()
            .rposition(|entry| entry.prefix_tokens.as_ref() == prefix_tokens.as_ref())
        {
            copy_logits_into(&mut self.entries[pos].logits, logits);
            let last = self.entries.len() - 1;
            if pos != last {
                self.entries[pos..].rotate_left(1);
            }
            return;
        }
        if self.entries.len() < self.max_entries {
            self.entries.push(LastLogitsEntry {
                prefix_tokens,
                logits: logits.to_vec(),
            });
        } else {
            let victim = &mut self.entries[0];
            victim.prefix_tokens = prefix_tokens;
            copy_logits_into(&mut victim.logits, logits);
            if self.entries.len() > 1 {
                self.entries.rotate_left(1);
            }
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

pub(super) struct PreparedBatch {
    pub(super) input_data: Vec<i64>,
    pub(super) batch_size: usize,
    pub(super) seq_len: usize,
    pub(super) rows: Vec<EncodedRow>,
    pub(super) token_cache: ScopedTokenCache,
}

thread_local! {
    static ACTIVE_CANCEL_TOKEN: std::cell::RefCell<Option<Arc<AtomicBool>>> =
        const { std::cell::RefCell::new(None) };
}

struct ThreadTokenGuard {
    previous: Option<Arc<AtomicBool>>,
}

impl Drop for ThreadTokenGuard {
    fn drop(&mut self) {
        ACTIVE_CANCEL_TOKEN.with(|slot| {
            *slot.borrow_mut() = self.previous.take();
        });
    }
}

pub(super) fn with_cancellation_token<R>(token: &Arc<AtomicBool>, f: impl FnOnce() -> R) -> R {
    let previous = ACTIVE_CANCEL_TOKEN.with(|slot| slot.borrow_mut().replace(Arc::clone(token)));
    let _guard = ThreadTokenGuard { previous };
    f()
}

fn current_thread_cancel_token() -> Option<Arc<AtomicBool>> {
    ACTIVE_CANCEL_TOKEN.with(|slot| slot.borrow().clone())
}

struct ActiveCancellableRun {
    token: Option<Arc<AtomicBool>>,
    run_options: Arc<ort::session::RunOptions>,
    terminated: bool,
}

#[derive(Default)]
struct CancellableRunState {
    active: Option<ActiveCancellableRun>,
    reusable_run_options: Option<Arc<ort::session::RunOptions>>,
}

struct TempOptimizedModel {
    path: std::path::PathBuf,
}

impl Drop for TempOptimizedModel {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

pub(crate) struct OrtLmScorer {
    model_id: u64,
    session: Mutex<Session>,
    tokenizer: Arc<BpeTokenizer>,
    cache: Arc<Mutex<LmScoreCache>>,
    last_logits_cache: Mutex<LastLogitsCache>,
    cancellable_run: Mutex<CancellableRunState>,
    prepacked_weights: Option<PrepackedWeights>,
    optimized_onnx_bytes: Option<Arc<[u8]>>,
    #[cfg(test)]
    onnx_calls: AtomicU64,
}

struct ActiveRunGuard<'a> {
    state: &'a Mutex<CancellableRunState>,
    run_options: Option<Arc<ort::session::RunOptions>>,
}

impl Drop for ActiveRunGuard<'_> {
    fn drop(&mut self) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let terminated = state.active.take().is_some_and(|active| active.terminated);
        if let Some(opts) = self.run_options.take() {
            // Reset termination state while holding the lock so the next run
            // cannot observe a stale terminated flag.
            if !terminated || opts.unterminate().is_ok() {
                state.reusable_run_options = Some(opts);
            }
        }
    }
}

impl OrtLmScorer {
    fn build_session(
        onnx_bytes: &[u8],
        dylib_path: Option<&Path>,
        intra_threads: Option<usize>,
        prepacked_weights: Option<&PrepackedWeights>,
        save_optimized_to: Option<&Path>,
        preoptimized: bool,
    ) -> Result<Session, YivacyError> {
        if onnx_bytes.is_empty() {
            return Err(YivacyError::new(ErrorCode::CorruptPack));
        }
        let env = ort_environment(dylib_path)?;
        let intra_threads = intra_threads.map_or_else(
            || {
                std::thread::available_parallelism()
                    .map_or(2, usize::from)
                    .clamp(1, 4)
            },
            |threads| threads.max(1),
        );
        let opt_level = if preoptimized {
            GraphOptimizationLevel::Disable
        } else {
            GraphOptimizationLevel::Level3
        };
        let mut builder = Session::builder(env)
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?
            .with_optimization_level(opt_level)
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?
            .with_intra_threads(intra_threads)
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?
            .with_inter_threads(1)
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?
            // Input batch and sequence dimensions vary on every refresh.
            .with_memory_pattern(false)
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?;
        if let Some(path) = save_optimized_to {
            builder = builder
                .with_log_level(ort::logging::LogLevel::Error)
                .map_err(|_| YivacyError::new(ErrorCode::Internal))?
                .with_optimized_model_path(path)
                .map_err(|_| YivacyError::new(ErrorCode::Internal))?;
        }
        if let Some(prepacked) = prepacked_weights {
            builder = builder
                .with_prepacked_weights(prepacked)
                .map_err(|_| YivacyError::new(ErrorCode::Internal))?;
        }
        let session = builder
            .commit_from_memory(onnx_bytes)
            .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
        validate_input_shape(&session)?;
        Ok(session)
    }

    pub(crate) fn open(
        onnx_bytes: &[u8],
        tokenizer: BpeTokenizer,
        dylib_path: Option<&Path>,
        intra_threads: Option<usize>,
    ) -> Result<Self, YivacyError> {
        let session =
            Self::build_session(onnx_bytes, dylib_path, intra_threads, None, None, false)?;
        Ok(Self {
            model_id: NEXT_MODEL_ID.fetch_add(1, Ordering::Relaxed),
            session: Mutex::new(session),
            tokenizer: Arc::new(tokenizer),
            cache: Arc::new(Mutex::new(LmScoreCache::default())),
            last_logits_cache: Mutex::new(LastLogitsCache::default()),
            cancellable_run: Mutex::new(CancellableRunState::default()),
            prepacked_weights: None,
            optimized_onnx_bytes: None,
            #[cfg(test)]
            onnx_calls: AtomicU64::new(0),
        })
    }

    pub(crate) fn open_shared(
        onnx_bytes: &[u8],
        tokenizer: BpeTokenizer,
        dylib_path: Option<&Path>,
        intra_threads: Option<usize>,
    ) -> Result<Self, YivacyError> {
        if onnx_bytes.is_empty() {
            return Err(YivacyError::new(ErrorCode::CorruptPack));
        }
        // Initialize the configured ORT dylib before creating any ORT object.
        let _ = ort_environment(dylib_path)?;
        let model_id = NEXT_MODEL_ID.fetch_add(1, Ordering::Relaxed);
        let prepacked = PrepackedWeights::new();
        let temp_model = TempOptimizedModel {
            path: std::env::temp_dir().join(format!(
                "yivacy-ort-opt-{}-{model_id}.onnx",
                std::process::id()
            )),
        };
        let session = Self::build_session(
            onnx_bytes,
            dylib_path,
            intra_threads,
            Some(&prepacked),
            Some(&temp_model.path),
            false,
        )?;
        // Read the optimized graph back into memory and remove the temporary file immediately.
        let optimized_onnx_bytes = std::fs::read(&temp_model.path).ok().map(Arc::from);
        drop(temp_model);
        Ok(Self {
            model_id,
            session: Mutex::new(session),
            tokenizer: Arc::new(tokenizer),
            cache: Arc::new(Mutex::new(LmScoreCache::default())),
            last_logits_cache: Mutex::new(LastLogitsCache::default()),
            cancellable_run: Mutex::new(CancellableRunState::default()),
            prepacked_weights: Some(prepacked),
            optimized_onnx_bytes,
            #[cfg(test)]
            onnx_calls: AtomicU64::new(0),
        })
    }

    pub(crate) fn open_worker(
        &self,
        onnx_bytes: &[u8],
        dylib_path: Option<&Path>,
        intra_threads: Option<usize>,
    ) -> Result<Self, YivacyError> {
        let (bytes, preoptimized) = match self.optimized_onnx_bytes.as_deref() {
            Some(opt_bytes) => (opt_bytes, true),
            None => (onnx_bytes, false),
        };
        let session = Self::build_session(
            bytes,
            dylib_path,
            intra_threads,
            self.prepacked_weights.as_ref(),
            None,
            preoptimized,
        )?;
        Ok(Self {
            model_id: self.model_id,
            session: Mutex::new(session),
            tokenizer: Arc::clone(&self.tokenizer),
            cache: Arc::clone(&self.cache),
            last_logits_cache: Mutex::new(LastLogitsCache::default()),
            cancellable_run: Mutex::new(CancellableRunState::default()),
            prepacked_weights: self.prepacked_weights.clone(),
            optimized_onnx_bytes: self.optimized_onnx_bytes.clone(),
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

    pub(super) fn terminate_cancellable_run_for(&self, target: &Arc<AtomicBool>) {
        let mut state = self
            .cancellable_run
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(active) = state.active.as_mut()
            && active
                .token
                .as_ref()
                .is_some_and(|act| Arc::ptr_eq(target, act))
            && !active.terminated
        {
            active.terminated = true;
            let _ = active.run_options.terminate();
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
        let use_cache = matches!(context, super::TextScoringContext::Session(_));
        let mut prefix_buf = [0i64; 1 + super::RERANKER_CONTEXT_CHARS];
        let prefix_len = self.tokenizer.encode_context_prefix_into(
            context.text(),
            RERANKER_MAX_SEQUENCE_LENGTH,
            &mut prefix_buf,
        )?;
        let prefix = &prefix_buf[..prefix_len];
        let target_cache = cache.unwrap_or(&self.last_logits_cache);
        let lock_cache = || {
            target_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };
        let captured_generation = if use_cache {
            let mut guard = lock_cache();
            if let Some(last_position) = guard.get(self.model_id, prefix) {
                return score(last_position);
            }
            guard.generation()
        } else {
            0
        };
        self.with_logits(
            prefix.to_vec(),
            1,
            prefix_len,
            cancellation,
            |logits, vocab_size| {
                let last_position = &logits[(prefix_len - 1) * vocab_size..prefix_len * vocab_size];
                if last_position.iter().any(|value| !value.is_finite()) {
                    return None;
                }
                if use_cache {
                    lock_cache().insert(
                        captured_generation,
                        self.model_id,
                        Box::from(prefix),
                        last_position,
                    );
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
        cancellation: Option<&AtomicBool>,
    ) -> Option<Vec<CharPrediction>> {
        if top_k == 0 {
            return Some(Vec::new());
        }
        let char_ids = self.tokenizer.cjk_char_ids();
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
            self.cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        };

        let mut results = Vec::new();
        let mut uncached = UncachedBatch::new();
        let mut cache_hit_context = false;

        if use_shared_cache {
            let mut cache = lock_cache();
            if let Some(ctx_slot) = cache.prepare_context(left_context) {
                cache_hit_context = true;
                for (index, &text) in texts.iter().enumerate() {
                    if let Some(unique_idx) = uncached.find(text) {
                        uncached.record_duplicate(index, unique_idx);
                    } else if let Some(cached) = cache.get_with_prepared_context(ctx_slot, text) {
                        if results.is_empty() {
                            results.resize(texts.len(), LmTextScore::default());
                        }
                        results[index] = cached;
                    } else {
                        uncached.push_unique(index, text, texts.len() - index);
                    }
                }
                if uncached.is_empty() {
                    return Some(results);
                }
            }
        }

        let uncached_slice = if !cache_hit_context && !uncached.deduplicate(texts) {
            texts
        } else {
            uncached.texts.as_slice()
        };

        #[cfg(feature = "evaluation-diagnostics")]
        let mut details = Vec::new();
        let computed = self.score_uncached_batch(
            left_context,
            uncached_slice,
            cancellation,
            #[cfg(feature = "evaluation-diagnostics")]
            &mut details,
        )?;
        if is_cancelled(cancellation) {
            return None;
        }
        if let Some(mut cache) = use_shared_cache.then(lock_cache) {
            let ctx_slot = cache.get_or_create_context(left_context);
            #[cfg(feature = "evaluation-diagnostics")]
            for ((&text, &score), loss) in uncached_slice.iter().zip(&computed).zip(details) {
                cache.insert_in_context(ctx_slot, text, score, loss);
                loss.record(text, (score.mean_nll, score.sum_nll));
            }
            #[cfg(not(feature = "evaluation-diagnostics"))]
            for (&text, &score) in uncached_slice.iter().zip(&computed) {
                cache.insert_in_context(ctx_slot, text, score);
            }
        }

        if results.is_empty() && uncached_slice.len() == texts.len() {
            return Some(computed);
        }
        if results.is_empty() {
            results.resize(texts.len(), LmTextScore::default());
        }
        for (index, unique_idx) in uncached.indices {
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
            if is_cancelled(cancellation) {
                return None;
            }
            let (cand_offset, cand_len) =
                token_cache.encode_candidate_unique(&self.tokenizer, text);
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
        if batch_size == 0 || is_cancelled(cancellation) {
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

    pub(super) fn score_uncached_batch(
        &self,
        left_context: &str,
        texts: &[&str],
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
        } = self.prepare_batch(left_context, texts, cancellation)?;

        self.with_logits(
            input_data,
            batch_size,
            seq_len,
            cancellation,
            |logits, out_vocab| {
                let mut scores = Vec::with_capacity(batch_size);
                let mut prefix_lse = (batch_size > 1).then(|| {
                    HashMap::<(usize, &[i64]), (f64, usize)>::with_capacity_and_hasher(
                        batch_size.saturating_mul(4),
                        Default::default(),
                    )
                });
                for (row_idx, row) in rows.iter().enumerate() {
                    if is_cancelled(cancellation) {
                        return None;
                    }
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
                        let loss = if let Some(cache) = prefix_lse.as_mut() {
                            let key = (row.candidate_start, &cand_tokens[..offset]);
                            let (lse, source_row_start) = match cache.get(&key).copied() {
                                Some(cached) => cached,
                                None => {
                                    let row_start = (first_prediction + offset) * out_vocab;
                                    let slice = &logits[row_start..row_start + out_vocab];
                                    let lse = row_logsumexp(slice)?;
                                    cache.insert(key, (lse, row_start));
                                    (lse, row_start)
                                }
                            };
                            let loss = lse - f64::from(logits[source_row_start + target_id]);
                            if !loss.is_finite() {
                                return None;
                            }
                            loss
                        } else {
                            let row_start = (first_prediction + offset) * out_vocab;
                            let slice = &logits[row_start..row_start + out_vocab];
                            token_nll(slice, target_id)?
                        };
                        sum_nll += loss;
                        let is_eos = offset + 1 == target_count && target == self.tokenizer.eos_id;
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
        let mut _active_guard: Option<ActiveRunGuard<'_>> = None;
        #[cfg(test)]
        self.onnx_calls.fetch_add(1, Ordering::Relaxed);
        let outputs = if cancellation.is_some() {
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
                if is_cancelled(cancellation) {
                    state.reusable_run_options = Some(run_options);
                    return None;
                }
                state.active = Some(ActiveCancellableRun {
                    token: current_thread_cancel_token(),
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
        if logits.len() != expected_len {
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
    yivacy_types::retain_top_sorted(&mut scored, top_k, |a, b| {
        b.0.total_cmp(&a.0).then(a.1.cmp(&b.1))
    });
    scored
        .into_iter()
        .map(|(logit, _, ch)| CharPrediction { ch, logit })
        .collect()
}

/// Approximates `exp(x)` for non-positive `x` (including `-inf`).
///
/// Clamping below `-86.0` returns `0.0` before entering `f32` subnormals
/// (`2^-124`), and splitting `ln(2)` into `LN_2_HI + LN_2_LO` (Cody-Waite)
/// keeps the range-reduced argument `r` accurate across `[-86.0, 0.0]`.
#[inline]
fn fast_exp_nonpositive_f32(x: f32) -> f32 {
    if x < -86.0 {
        return 0.0;
    }
    const LN_2_HI: f32 = f32::from_bits(0x3f31_7200);
    const LN_2_LO: f32 = 1.428_606_8e-6;
    let t = x * std::f32::consts::LOG2_E;
    let k = (t - 0.5) as i32;
    let kf = k as f32;
    let r = (x - kf * LN_2_HI) - kf * LN_2_LO;
    let poly = 1.0
        + r * (1.0
            + r * (0.5
                + r * (1.0 / 6.0 + r * (1.0 / 24.0 + r * (1.0 / 120.0 + r * (1.0 / 720.0))))));
    let scale = f32::from_bits(((k + 127) as u32) << 23);
    poly * scale
}

pub(super) fn row_logsumexp(logits: &[f32]) -> Option<f64> {
    if logits.is_empty() {
        return None;
    }
    let mut peak = f32::NEG_INFINITY;
    let mut non_finite = false;
    for &value in logits {
        non_finite |= !value.is_finite();
        if value > peak {
            peak = value;
        }
    }
    if non_finite || !peak.is_finite() {
        return None;
    }
    let mut exp_sum = 0.0f64;
    let mut chunks = logits.chunks_exact(8);
    for chunk in &mut chunks {
        let mut lane_sum = 0.0f32;
        for &value in chunk {
            lane_sum += fast_exp_nonpositive_f32(value - peak);
        }
        exp_sum += f64::from(lane_sum);
    }
    let mut rem_sum = 0.0f32;
    for &value in chunks.remainder() {
        rem_sum += fast_exp_nonpositive_f32(value - peak);
    }
    exp_sum += f64::from(rem_sum);
    if !exp_sum.is_finite() || exp_sum <= 0.0 {
        return None;
    }
    let lse = f64::from(peak) + exp_sum.ln();
    lse.is_finite().then_some(lse)
}

pub(super) fn token_nll(logits: &[f32], target_id: usize) -> Option<f64> {
    if target_id >= logits.len() {
        return None;
    }
    let lse = row_logsumexp(logits)?;
    let nll = lse - f64::from(logits[target_id]);
    nll.is_finite().then_some(nll)
}
