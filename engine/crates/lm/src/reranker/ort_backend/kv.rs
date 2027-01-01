//! Reuse exact causal prefixes within one scoring worker.
use super::{EncodedRow, MODEL_VOCAB, OrtLmScorer};
use rustc_hash::FxHashMap;
use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use yivacy_types::is_cancelled;

const PLANES: usize = 16 * 8;
const HEAD: usize = 64;
const SLOT: usize = PLANES * HEAD;
// Each entry holds 8192 bytes of K/V and 7320 quantized logits for v6.
// Bound tensor storage to under 6 MiB per cache, excluding token keys.
const CAPACITY: usize = 384;

#[derive(Clone)]
struct Prefix {
    kv: Arc<[u8]>,
    logits: Arc<[u8]>,
    normalizer: Cell<Option<f64>>,
    used: u64,
}

#[derive(Clone, Default)]
pub(in crate::reranker) struct Cache {
    entries: FxHashMap<Arc<[i64]>, Prefix>,
    clock: u64,
    retain: bool,
    #[cfg(test)]
    hits: usize,
}

pub(super) struct Query {
    pub positions: Vec<i64>,
    pub paths: Vec<i64>,
    pub past: Vec<u8>,
    pub width: usize,
}

impl Query {
    /// The graph addresses cached columns first, then new ones. Restore
    /// each query's causal order before softmax, including masked columns.
    fn pack(cached: &[&Prefix], fresh: &[usize], indices: &[usize], steps: usize) -> Self {
        // Fully cached branches still supply logits, but only ancestors of
        // fresh queries need to participate in attention. Remap those columns
        // without changing the row indices used for scoring.
        let mut columns = vec![0; cached.len() + fresh.len()];
        let mut seen = vec![false; cached.len()];
        let mut active = Vec::new();
        for &pos in fresh {
            for &row in prefix(indices, steps, pos) {
                if row < cached.len() && !seen[row] {
                    seen[row] = true;
                    columns[row] = active.len();
                    active.push(cached[row]);
                }
            }
        }
        // Keep the original softmax width even when the longest row was
        // cached. Extra zero columns only appear at masked positions.
        let count = fresh.len();
        let past_len = active.len().max(steps.saturating_sub(count));
        for (i, column) in columns[cached.len()..].iter_mut().enumerate() {
            *column = past_len + i;
        }
        let mut query = Query {
            positions: Vec::with_capacity(count),
            paths: Vec::with_capacity(count * steps),
            past: vec![0; past_len * SLOT],
            width: steps,
        };
        for (i, entry) in active.iter().enumerate() {
            for (plane, src) in entry.kv.chunks_exact(HEAD).enumerate() {
                let start = (plane * past_len + i) * HEAD;
                query.past[start..start + HEAD].copy_from_slice(src);
            }
        }
        for &pos in fresh {
            let path = prefix(indices, steps, pos);
            query.positions.push((path.len() - 1) as i64);
            // Masked columns must still have distinct destinations for ScatterElements.
            let mut taken = [false; super::RERANKER_MAX_SEQUENCE_LENGTH];
            for &row in path {
                let idx = columns[row];
                if idx < steps {
                    taken[idx] = true;
                }
                query.paths.push(idx as i64);
            }
            query.paths.extend(
                (0..steps)
                    .filter(|&i| !taken[i])
                    .take(steps - path.len())
                    .map(|i| i as i64),
            );
        }
        query
    }

    pub fn past_len(&self) -> usize {
        self.past.len() / SLOT
    }
}

struct Row<'a> {
    codes: &'a [u8],
    normalizer: &'a Cell<Option<f64>>,
}

pub(in crate::reranker) struct Logits<'a> {
    levels: &'a super::math::Levels,
    rows: Vec<Row<'a>>,
    indices: Vec<usize>,
}

impl Logits<'_> {
    pub fn logsumexp(&self, position: usize) -> Option<f64> {
        let row = &self.rows[self.indices[position]];
        if let Some(value) = row.normalizer.get() {
            return Some(value);
        }
        let value = self.levels.logsumexp(row.codes)?;
        row.normalizer.set(Some(value));
        Some(value)
    }

    pub fn value(&self, position: usize, target: usize) -> Option<f32> {
        let code = *self.rows[self.indices[position]].codes.get(target)?;
        Some(self.levels.values[usize::from(code)])
    }
}

/// Prefix ending at a flat offset in the padded input (or its row map).
fn prefix<T>(data: &[T], width: usize, end: usize) -> &[T] {
    &data[end - end % width..=end]
}

impl Cache {
    pub(in crate::reranker) fn reusable() -> Self {
        Self {
            retain: true,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(in crate::reranker) fn len(&self) -> usize {
        self.entries.len()
    }

    #[cfg(test)]
    pub(super) fn normalizer_stats(&self) -> (usize, usize) {
        (
            self.entries
                .values()
                .filter(|e| e.normalizer.get().is_some())
                .count(),
            self.hits,
        )
    }

    pub(in crate::reranker) fn score<T>(
        &mut self,
        scorer: &OrtLmScorer,
        data: &[i64],
        width: usize,
        rows: &[EncodedRow],
        cancel: Option<&AtomicBool>,
        score: impl FnOnce(Logits<'_>) -> Option<T>,
    ) -> Option<T> {
        if is_cancelled(cancel) {
            return None;
        }
        self.clock += 1;
        let mut distinct = FxHashMap::default();
        let mut cached = Vec::new();
        let mut fresh = Vec::new();
        let mut indices = vec![0; data.len()];
        // Hash each occurrence once. Every ancestor of a fresh query is
        // already represented in the same row, in causal order.
        for (row_index, row) in rows.iter().enumerate() {
            let start = row_index * width;
            for pos in start..start + row.input_len() {
                let key = &data[start..=pos];
                indices[pos] = *distinct.entry(key).or_insert_with(|| {
                    if let Some(hit) = self.entries.get_mut(key) {
                        hit.used = self.clock;
                        #[cfg(test)]
                        if hit.normalizer.get().is_some() {
                            self.hits += 1;
                        }
                        cached.push(pos);
                    } else {
                        fresh.push(pos);
                    }
                    pos
                });
            }
        }
        let mut slots = vec![0; data.len()];
        for (slot, &pos) in cached.iter().chain(&fresh).enumerate() {
            slots[pos] = slot;
        }
        for index in &mut indices {
            *index = slots[*index];
        }
        let cached: Vec<_> = cached
            .iter()
            .map(|&pos| &self.entries[prefix(data, width, pos)])
            .collect();
        let values = || {
            cached.iter().map(|hit| Row {
                codes: &hit.logits,
                normalizer: &hit.normalizer,
            })
        };
        if fresh.is_empty() {
            return score(Logits {
                levels: scorer.model.levels.get()?,
                rows: values().collect(),
                indices,
            });
        }
        let count = fresh.len();
        let query = Query::pack(&cached, &fresh, &indices, width);
        let tokens: Vec<_> = fresh.iter().map(|&pos| data[pos]).collect();
        let mut added = Vec::new();
        let result = scorer.run_model(&tokens, 1, count, Some(&query), cancel, |outputs| {
            let (shape, state) = outputs.get("present")?.try_extract_tensor::<u8>().ok()?;
            if shape[..] != [16, 8, count as i64, 64] {
                return None;
            }
            let (shape, logits) = outputs.get("vocab")?.try_extract_tensor::<u8>().ok()?;
            if shape[..] != [count as i64, MODEL_VOCAB as i64] {
                return None;
            }
            let (_, levels) = outputs.get("levels")?.try_extract_tensor::<f32>().ok()?;
            let table: &[f32; 256] = levels.try_into().ok()?;
            let levels = match scorer.model.levels.get() {
                Some(levels) => (levels.values == *table).then_some(levels)?,
                None => {
                    let levels = super::math::Levels::new(*table)?;
                    scorer.model.levels.get_or_init(|| levels)
                }
            };
            let normalizers = vec![Cell::new(None); count];
            let mut values: Vec<Row<'_>> = values().collect();
            values.extend(
                logits
                    .chunks_exact(MODEL_VOCAB)
                    .zip(&normalizers)
                    .map(|(codes, normalizer)| Row { codes, normalizer }),
            );
            let result = score(Logits {
                levels,
                rows: values,
                indices,
            })?;
            if !self.retain {
                return Some(result);
            }
            for (i, &pos) in fresh.iter().take(CAPACITY).enumerate() {
                let mut kv = vec![0u8; SLOT];
                for (plane, dst) in kv.chunks_exact_mut(HEAD).enumerate() {
                    let start = (plane * count + i) * HEAD;
                    dst.copy_from_slice(&state[start..start + HEAD]);
                }
                added.push((
                    Arc::from(prefix(data, width, pos)),
                    Prefix {
                        kv: kv.into(),
                        logits: Arc::from(&logits[i * MODEL_VOCAB..(i + 1) * MODEL_VOCAB]),
                        normalizer: normalizers[i].clone(),
                        used: self.clock,
                    },
                ));
            }
            Some(result)
        })?;
        if is_cancelled(cancel) {
            return None;
        }
        self.remember(added);
        Some(result)
    }

    fn remember(&mut self, added: Vec<(Arc<[i64]>, Prefix)>) {
        if added.len() + self.entries.len() > CAPACITY {
            let drop_count = added.len() + self.entries.len() - CAPACITY;
            let mut ages: Vec<_> = self.entries.values().map(|e| e.used).collect();
            ages.sort_unstable();
            let threshold = ages[drop_count - 1];
            let older = ages.partition_point(|&age| age < threshold);
            let mut ties = drop_count - older;
            self.entries.retain(|_, e| {
                if e.used == threshold && ties > 0 {
                    ties -= 1;
                    return false;
                }
                e.used >= threshold
            });
        }
        self.entries.extend(added);
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(kv);
}
