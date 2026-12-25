//! Bounded LRU caches for sentence NLL scores and last-position logits.

use rustc_hash::FxBuildHasher;
use std::collections::{HashMap as StdHashMap, VecDeque};
use std::hash::BuildHasher;
use std::sync::Arc;

pub(in crate::reranker) const MAX_NLL_CACHE_ENTRIES: usize = 2048;

/// Default capacity for the bounded last-position logits LRU cache.
///
/// Each entry holds one full vocabulary row (~28.6 KiB for the bundled 7320-dim
/// model), so four lazily allocated entries cap memory near 114 KiB while
/// covering repeated refreshes, backspace/retype, and short context toggles.
pub(super) const DEFAULT_LAST_LOGITS_CACHE_ENTRIES: usize = 4;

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
pub(in crate::reranker) struct LmTextScore {
    /// Mean token NLL over the candidate and its trailing EOS token.
    pub(in crate::reranker) mean_nll: f32,
    /// Sum of token NLLs over the candidate and its trailing EOS token.
    pub(in crate::reranker) sum_nll: f32,
    /// Mean token NLL over the candidate tokens only.
    pub(in crate::reranker) mean_nll_no_eos: f32,
    /// Sum of token NLLs over the candidate tokens only.
    pub(in crate::reranker) sum_nll_no_eos: f32,
    /// NLL of the trailing EOS token.
    pub(in crate::reranker) eos_nll: f32,
}

/// Bounded LRU score cache keyed by `(left_context, text)` without allocating on lookup.
///
/// Grouping entries by `left_context` hashes the context once per batch rather than
/// once per candidate while keeping exact string equality for both context and candidate.
pub(in crate::reranker) struct LmScoreCache<S = FxBuildHasher> {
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
    pub(in crate::reranker) fn with_hasher(hash_builder: S) -> Self {
        Self::new_with_hasher(hash_builder)
    }

    #[cfg(test)]
    pub(in crate::reranker) fn live_context_count(&self) -> usize {
        self.contexts.len()
    }

    #[cfg(test)]
    pub(in crate::reranker) fn entry_count(&self) -> usize {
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
    pub(in crate::reranker) fn get(
        &mut self,
        left_context: &str,
        text: &str,
    ) -> Option<LmTextScore> {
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
    pub(in crate::reranker) fn insert(
        &mut self,
        left_context: &str,
        text: &str,
        score: LmTextScore,
    ) -> usize {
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

struct LastLogitsEntry {
    prefix_tokens: Box<[i64]>,
    logits: Vec<f32>,
}

/// Bounded in-memory LRU cache for last-position raw logits vectors.
///
/// Entries are ordered from least-recently-used (`entries[0]`) to
/// most-recently-used (`entries.last()`). Lookups borrow the stored slice
/// directly without cloning the logits vector.
pub(in crate::reranker) struct LastLogitsCache {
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
    pub(in crate::reranker) fn with_capacity(max_entries: usize) -> Self {
        Self {
            max_entries,
            model_id: 0,
            generation: 0,
            entries: Vec::new(),
        }
    }

    pub(in crate::reranker) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(in crate::reranker) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub(in crate::reranker) fn generation(&self) -> u64 {
        self.generation
    }

    pub(in crate::reranker) fn clear(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.model_id = 0;
        self.entries.clear();
        self.entries.shrink_to_fit();
    }

    /// Looks up `(model_id, prefix_tokens)` without allocating and promotes a hit to MRU.
    /// Returns the borrowed logits slice on hit, or `None` on miss.
    pub(in crate::reranker) fn get(
        &mut self,
        model_id: u64,
        prefix_tokens: &[i64],
    ) -> Option<&[f32]> {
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

    pub(in crate::reranker) fn insert(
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
