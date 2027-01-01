//! Reuse exact causal prefixes within one scoring worker.
use super::{EncodedRow, OrtLmScorer};
use rustc_hash::FxHashMap;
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
    used: u64,
}

#[derive(Clone, Default)]
pub(in crate::reranker) struct Cache {
    entries: FxHashMap<Box<[i64]>, Prefix>,
    clock: u64,
    retain: bool,
}

pub(super) struct Query {
    pub positions: Vec<i64>,
    pub paths: Vec<i64>,
    pub past: Vec<u8>,
    pub width: usize,
}

impl Query {
    pub fn past_len(&self) -> usize {
        self.past.len() / SLOT
    }
}

pub(in crate::reranker) struct Logits<'a> {
    levels: &'a super::math::Levels,
    rows: Vec<&'a [u8]>,
    indices: Vec<usize>,
}

impl Logits<'_> {
    pub fn logsumexp(&self, position: usize) -> Option<f64> {
        self.levels.logsumexp(self.at(position))
    }

    pub fn value(&self, position: usize, target: usize) -> Option<f32> {
        let code = *self.at(position).get(target)?;
        Some(self.levels.values[usize::from(code)])
    }

    fn at(&self, position: usize) -> &[u8] {
        self.rows[self.indices[position]]
    }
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

    pub(in crate::reranker) fn score<T>(
        &mut self,
        scorer: &OrtLmScorer,
        data: &[i64],
        width: usize,
        rows: &[EncodedRow],
        cancel: Option<&AtomicBool>,
        score: impl FnOnce(Logits<'_>) -> Option<T>,
    ) -> Option<T> {
        self.clock += 1;
        let mut distinct = FxHashMap::default();
        let mut cached = Vec::new();
        let mut fresh = Vec::new();
        let mut indices = vec![0; data.len()];
        for (row_index, row) in rows.iter().enumerate() {
            let start = row_index * width;
            for offset in 0..row.input_len() {
                let prefix = &data[start..=start + offset];
                distinct.entry(prefix).or_insert_with(|| {
                    if let Some(hit) = self.entries.get_mut(prefix) {
                        hit.used = self.clock;
                        cached.push(prefix);
                    } else {
                        fresh.push(prefix);
                    }
                    0
                });
            }
        }
        for (i, &prefix) in cached.iter().chain(&fresh).enumerate() {
            *distinct.get_mut(prefix)? = i;
        }
        for (row_index, row) in rows.iter().enumerate() {
            let start = row_index * width;
            for offset in 0..row.input_len() {
                indices[start + offset] = distinct[&data[start..=start + offset]];
            }
        }
        let values = || cached.iter().map(|k| self.entries[*k].logits.as_ref());
        if is_cancelled(cancel) {
            return None;
        }
        if fresh.is_empty() {
            return score(Logits {
                levels: scorer.levels.get()?,
                rows: values().collect(),
                indices,
            });
        }
        let count = fresh.len();
        let (tokens, query) = self.pack(&cached, &fresh, &distinct, width)?;
        let mut added = Vec::new();
        let result = scorer.run_model(&tokens, 1, count, Some(&query), cancel, |outputs| {
            let (shape, state) = outputs.get("present")?.try_extract_tensor::<u8>().ok()?;
            if shape[..] != [16, 8, count as i64, 64] {
                return None;
            }
            let (shape, logits) = outputs.get("vocab")?.try_extract_tensor::<u8>().ok()?;
            let vocab = usize::try_from(*shape.get(1)?).ok()?;
            if shape.len() != 2
                || shape[0] != count as i64
                || vocab < scorer.tokenizer.min_vocab_size()
            {
                return None;
            }
            let (_, levels) = outputs.get("levels")?.try_extract_tensor::<f32>().ok()?;
            let table: &[f32; 256] = levels.try_into().ok()?;
            let levels = match scorer.levels.get() {
                Some(levels) => (levels.values == *table).then_some(levels)?,
                None => {
                    let levels = super::math::Levels::new(*table)?;
                    scorer.levels.get_or_init(|| levels)
                }
            };
            let mut values: Vec<&[u8]> = values().collect();
            values.extend(logits.chunks_exact(vocab));
            let result = score(Logits {
                levels,
                rows: values,
                indices,
            })?;
            if !self.retain {
                return Some(result);
            }
            for (i, &prefix) in fresh.iter().take(CAPACITY).enumerate() {
                let mut kv = vec![0u8; SLOT];
                for (plane, dst) in kv.chunks_exact_mut(HEAD).enumerate() {
                    let start = (plane * count + i) * HEAD;
                    dst.copy_from_slice(&state[start..start + HEAD]);
                }
                added.push((
                    Box::from(prefix),
                    Prefix {
                        kv: kv.into(),
                        logits: Arc::from(&logits[i * vocab..(i + 1) * vocab]),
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

    /// The graph addresses cached columns first, then new ones. Restore
    /// each query's causal order before softmax, including masked columns.
    fn pack(
        &self,
        cached: &[&[i64]],
        fresh: &[&[i64]],
        distinct: &FxHashMap<&[i64], usize>,
        steps: usize,
    ) -> Option<(Vec<i64>, Query)> {
        // Fully cached branches still supply logits, but only ancestors of
        // fresh queries need to participate in attention. Remap those columns
        // without changing the row indices used for scoring.
        let mut columns = vec![None; distinct.len()];
        let mut active = Vec::new();
        for &prefix in fresh {
            for len in 1..prefix.len() {
                let row = distinct[&prefix[..len]];
                if row < cached.len() && columns[row].is_none() {
                    columns[row] = Some(active.len());
                    active.push(cached[row]);
                }
            }
        }
        // Keep the original softmax width even when the longest row was
        // cached. Extra zero columns only appear at masked positions.
        let count = fresh.len();
        let past_len = active.len().max(steps.saturating_sub(count));
        for (i, column) in columns[cached.len()..].iter_mut().enumerate() {
            *column = Some(past_len + i);
        }
        let mut query = Query {
            positions: Vec::with_capacity(count),
            paths: Vec::with_capacity(count * steps),
            past: vec![0; past_len * SLOT],
            width: steps,
        };
        for (i, &prefix) in active.iter().enumerate() {
            for (plane, src) in self.entries[prefix].kv.chunks_exact(HEAD).enumerate() {
                let start = (plane * past_len + i) * HEAD;
                query.past[start..start + HEAD].copy_from_slice(src);
            }
        }
        let mut tokens = Vec::with_capacity(count);
        for &prefix in fresh {
            tokens.push(*prefix.last()?);
            query.positions.push((prefix.len() - 1) as i64);
            // Masked columns must still have distinct destinations for ScatterElements.
            let mut taken = [false; super::RERANKER_MAX_SEQUENCE_LENGTH];
            for len in 1..=prefix.len() {
                let idx = columns[distinct[&prefix[..len]]]?;
                if idx < steps {
                    taken[idx] = true;
                }
                query.paths.push(idx as i64);
            }
            query.paths.extend(
                (0..steps)
                    .filter(|&i| !taken[i])
                    .take(steps - prefix.len())
                    .map(|i| i as i64),
            );
        }
        Some((tokens, query))
    }

    fn remember(&mut self, added: Vec<(Box<[i64]>, Prefix)>) {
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
