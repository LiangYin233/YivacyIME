//! Pure-Rust character-level BPE tokenizer reading HuggingFace `tokenizer.json`.

use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use serde::Deserialize;
#[cfg(test)]
use std::sync::atomic::{AtomicU64, Ordering};
use yivacy_types::{ErrorCode, YivacyError};

const PAD_TOKEN: &str = "<pad>";
const UNK_TOKEN: &str = "<unk>";
const BOS_TOKEN: &str = "<s>";
const EOS_TOKEN: &str = "</s>";

#[derive(Deserialize)]
struct RawTokenizer {
    model: RawBpeModel,
}

#[derive(Deserialize)]
struct RawBpeModel {
    vocab: HashMap<String, i64>,
    merges: Vec<[String; 2]>,
}

#[derive(Clone, Copy)]
struct BpeSymbol {
    start: usize,
    end: usize,
    merge_id: Option<u32>,
}

/// Reusable scratch buffers for BPE merging and context-tail encoding.
#[derive(Default)]
pub(crate) struct BpeScratch {
    symbols: Vec<BpeSymbol>,
    next: Vec<BpeSymbol>,
    context_tmp: Vec<i64>,
}

/// Batch-scoped token cache borrowing candidate slices without retaining user text.
#[derive(Default)]
pub(crate) struct ScopedTokenCache<'a> {
    tokens: Vec<i64>,
    entries: HashMap<&'a str, (usize, usize)>,
    scratch: BpeScratch,
}

impl<'a> ScopedTokenCache<'a> {
    pub(crate) fn with_capacity(candidate_count: usize, token_capacity: usize) -> Self {
        Self {
            tokens: Vec::with_capacity(token_capacity),
            entries: HashMap::with_capacity_and_hasher(candidate_count, Default::default()),
            scratch: BpeScratch::default(),
        }
    }

    /// Creates an arena for callers that have already deduplicated candidate slices.
    pub(crate) fn with_token_capacity(token_capacity: usize) -> Self {
        Self {
            tokens: Vec::with_capacity(token_capacity),
            entries: HashMap::default(),
            scratch: BpeScratch::default(),
        }
    }

    /// Returns the arena `(offset, len)` for `text`, encoding it at most once in this scope.
    pub(crate) fn encode_candidate(
        &mut self,
        tokenizer: &BpeTokenizer,
        text: &'a str,
    ) -> (usize, usize) {
        if let Some(&range) = self.entries.get(text) {
            return range;
        }
        let range = self.push_encoded(tokenizer, text);
        self.entries.insert(text, range);
        range
    }

    /// Encodes a candidate guaranteed to be unique within the current batch.
    pub(crate) fn encode_candidate_unique(
        &mut self,
        tokenizer: &BpeTokenizer,
        text: &'a str,
    ) -> (usize, usize) {
        self.push_encoded(tokenizer, text)
    }

    fn push_encoded(&mut self, tokenizer: &BpeTokenizer, text: &'a str) -> (usize, usize) {
        let start = self.tokens.len();
        tokenizer.append_raw_reserved(text, &mut self.tokens, &mut self.scratch);
        #[cfg(test)]
        tokenizer.record_candidate_encode();
        (start, self.tokens.len() - start)
    }

    pub(crate) fn tokens(&self, offset: usize, len: usize) -> &[i64] {
        &self.tokens[offset..offset + len]
    }

    pub(crate) fn scratch_mut(&mut self) -> &mut BpeScratch {
        &mut self.scratch
    }
}

/// Computes `(context_len, candidate_start, has_eos)` for `[BOS, ...context_tail, ...candidate, EOS]`.
///
/// `context_ids == None` (empty `left_context`) allows `max_seq_len - 1` candidate tokens,
/// whereas `Some(_)` reserves EOS (`max_seq_len - 2`) even when the slice is empty.
pub(crate) fn context_layout(
    context_ids: Option<&[i64]>,
    candidate_len: usize,
    max_seq_len: usize,
) -> Option<(usize, usize, bool)> {
    if max_seq_len == 0 {
        return None;
    }
    let (context_slice, candidate_budget) = match context_ids {
        None => (&[][..], max_seq_len.saturating_sub(1)),
        Some(ids) => (ids, max_seq_len.saturating_sub(2)),
    };
    if candidate_len > candidate_budget {
        return None;
    }
    let context_budget = max_seq_len
        .saturating_sub(2 + candidate_len)
        .min(super::RERANKER_CONTEXT_CHARS);
    let context_len = context_slice.len().min(context_budget);
    let candidate_start = 1 + context_len;
    let has_eos = candidate_start + candidate_len < max_seq_len;
    Some((context_len, candidate_start, has_eos))
}

/// Character-level BPE tokenizer matching `Split([^\u4e00-\u9fff]+, Isolated)` + BPE merges.
pub(crate) struct BpeTokenizer {
    vocab: HashMap<String, i64>,
    ascii_ids: [i64; 128],
    char_ids: HashMap<char, i64>,
    merge_token_ids: HashMap<Box<str>, u32>,
    merges: HashMap<(u32, u32), (usize, Option<u32>)>,
    cjk_char_ids: Vec<(usize, char)>,
    min_vocab_size: usize,
    pub(crate) pad_id: i64,
    pub(crate) unk_id: i64,
    pub(crate) bos_id: i64,
    pub(crate) eos_id: i64,
    #[cfg(test)]
    context_encodes: AtomicU64,
    #[cfg(test)]
    candidate_encodes: AtomicU64,
}

impl BpeTokenizer {
    pub(crate) fn from_bytes(bytes: &[u8]) -> Result<Self, YivacyError> {
        let raw: RawTokenizer =
            serde_json::from_slice(bytes).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
        let pad_id = *raw
            .model
            .vocab
            .get(PAD_TOKEN)
            .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
        let unk_id = *raw
            .model
            .vocab
            .get(UNK_TOKEN)
            .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
        let bos_id = *raw
            .model
            .vocab
            .get(BOS_TOKEN)
            .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
        let eos_id = *raw
            .model
            .vocab
            .get(EOS_TOKEN)
            .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;

        let mut token_ids =
            HashSet::with_capacity_and_hasher(raw.model.vocab.len(), Default::default());
        let mut ascii_ids = [-1i64; 128];
        let mut char_ids =
            HashMap::with_capacity_and_hasher(raw.model.vocab.len(), Default::default());
        let mut max_token_id = 0usize;
        let mut cjk_char_ids = Vec::new();
        for (token, &raw_id) in &raw.model.vocab {
            let token_id =
                usize::try_from(raw_id).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
            if !token_ids.insert(token_id) {
                return Err(YivacyError::new(ErrorCode::CorruptPack));
            }
            max_token_id = max_token_id.max(token_id);
            let mut chars = token.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                if ch.is_ascii() {
                    ascii_ids[ch as usize] = raw_id;
                } else {
                    char_ids.insert(ch, raw_id);
                    if super::is_unified_cjk(ch) {
                        cjk_char_ids.push((token_id, ch));
                    }
                }
            }
        }
        cjk_char_ids.sort_unstable_by_key(|&(token_id, _)| token_id);
        let min_vocab_size = max_token_id
            .checked_add(1)
            .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
        if i64::try_from(min_vocab_size).is_err() {
            return Err(YivacyError::new(ErrorCode::CorruptPack));
        }

        let (merge_token_ids, merges) = if raw.model.merges.is_empty() {
            (HashMap::default(), HashMap::default())
        } else {
            let mut interned: HashMap<Box<str>, u32> = HashMap::default();
            for [left, right] in &raw.model.merges {
                for piece in [left.as_str(), right.as_str()] {
                    if !interned.contains_key(piece) {
                        let next_id = u32::try_from(interned.len())
                            .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
                        interned.insert(piece.into(), next_id);
                    }
                }
            }
            let mut table =
                HashMap::with_capacity_and_hasher(raw.model.merges.len(), Default::default());
            let mut merged = String::new();
            for (rank, [left, right]) in raw.model.merges.into_iter().enumerate() {
                let left_id = interned[left.as_str()];
                let right_id = interned[right.as_str()];
                merged.clear();
                merged.push_str(&left);
                merged.push_str(&right);
                let merged_id = interned.get(merged.as_str()).copied();
                table.insert((left_id, right_id), (rank, merged_id));
            }
            (interned, table)
        };

        Ok(Self {
            vocab: raw.model.vocab,
            ascii_ids,
            char_ids,
            merge_token_ids,
            merges,
            cjk_char_ids,
            min_vocab_size,
            pad_id,
            unk_id,
            bos_id,
            eos_id,
            #[cfg(test)]
            context_encodes: AtomicU64::new(0),
            #[cfg(test)]
            candidate_encodes: AtomicU64::new(0),
        })
    }

    #[cfg(test)]
    pub(crate) fn encode_counts(&self) -> (u64, u64) {
        (
            self.context_encodes.load(Ordering::Relaxed),
            self.candidate_encodes.load(Ordering::Relaxed),
        )
    }

    #[cfg(test)]
    pub(crate) fn reset_encode_counts(&self) {
        self.context_encodes.store(0, Ordering::Relaxed);
        self.candidate_encodes.store(0, Ordering::Relaxed);
    }

    #[cfg(test)]
    fn record_context_encode(&self) {
        self.context_encodes.fetch_add(1, Ordering::Relaxed);
    }

    #[cfg(test)]
    fn record_candidate_encode(&self) {
        self.candidate_encodes.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn min_vocab_size(&self) -> usize {
        self.min_vocab_size
    }

    /// Single-character CJK vocabulary entries ordered by token id.
    pub(crate) fn cjk_char_ids(&self) -> &[(usize, char)] {
        &self.cjk_char_ids
    }

    #[inline]
    fn lookup_char_id(&self, ch: char) -> Option<i64> {
        if ch.is_ascii() {
            let id = self.ascii_ids[ch as usize];
            (id >= 0).then_some(id)
        } else {
            self.char_ids.get(&ch).copied()
        }
    }

    #[inline]
    fn char_token_id(&self, ch: char) -> i64 {
        self.lookup_char_id(ch).unwrap_or(self.unk_id)
    }

    pub(crate) fn token_id(&self, token: &str) -> Option<usize> {
        let mut chars = token.chars();
        if let (Some(ch), None) = (chars.next(), chars.next()) {
            return self
                .lookup_char_id(ch)
                .and_then(|id| usize::try_from(id).ok());
        }
        usize::try_from(*self.vocab.get(token)?).ok()
    }

    /// Appends raw token IDs into a caller buffer already reserved for `text`.
    fn append_raw_reserved(&self, text: &str, out: &mut Vec<i64>, scratch: &mut BpeScratch) {
        if text.is_empty() {
            return;
        }
        if self.merges.is_empty() {
            out.extend(text.chars().map(|ch| self.char_token_id(ch)));
            return;
        }
        self.append_raw_with_merges(text, out, &mut scratch.symbols, &mut scratch.next);
    }

    /// Encodes `text` without special tokens, matching the training tokenizer's pre-tokenizer.
    #[cfg(test)]
    pub(crate) fn encode_raw(&self, text: &str) -> Vec<i64> {
        let mut ids = Vec::with_capacity(text.chars().count());
        let mut scratch = BpeScratch::default();
        self.append_raw_reserved(text, &mut ids, &mut scratch);
        ids
    }

    /// Writes at most the trailing `max_context_tokens` IDs of `left_context` into `out`.
    pub(crate) fn encode_context_tail_into(
        &self,
        left_context: &str,
        max_context_tokens: usize,
        out: &mut [i64],
        scratch: &mut BpeScratch,
    ) -> usize {
        let limit = max_context_tokens.min(out.len());
        if limit == 0 || left_context.is_empty() {
            return 0;
        }
        #[cfg(test)]
        self.record_context_encode();
        if self.merges.is_empty() {
            return self.encode_char_tail_into(left_context, limit, out);
        }
        scratch.context_tmp.clear();
        if scratch.context_tmp.capacity() < left_context.len() {
            scratch.context_tmp.reserve(left_context.chars().count());
        }
        self.append_raw_with_merges(
            left_context,
            &mut scratch.context_tmp,
            &mut scratch.symbols,
            &mut scratch.next,
        );
        let count = scratch.context_tmp.len().min(limit);
        let start = scratch.context_tmp.len() - count;
        out[..count].copy_from_slice(&scratch.context_tmp[start..]);
        count
    }

    /// Writes `[BOS, ...context_tail]` directly into `out` and returns its length.
    pub(crate) fn encode_context_prefix_into(
        &self,
        left_context: &str,
        max_seq_len: usize,
        out: &mut [i64; 1 + super::RERANKER_CONTEXT_CHARS],
    ) -> Option<usize> {
        if max_seq_len == 0 {
            return None;
        }
        out[0] = self.bos_id;
        let context_budget = max_seq_len
            .saturating_sub(2)
            .min(super::RERANKER_CONTEXT_CHARS);
        if context_budget == 0 || left_context.is_empty() {
            return Some(1);
        }
        let mut scratch = BpeScratch::default();
        let count = self.encode_context_tail_into(
            left_context,
            context_budget,
            &mut out[1..],
            &mut scratch,
        );
        Some(1 + count)
    }

    /// Encodes `[BOS, ...left_context_tail, ...candidate, EOS]`, keeping the
    /// candidate whole and truncating the context from its left.
    ///
    /// Returns the token ids and the index where the candidate starts.
    #[cfg(test)]
    pub(crate) fn encode_with_context(
        &self,
        left_context: &str,
        candidate: &str,
        max_seq_len: usize,
    ) -> Option<(Vec<i64>, usize)> {
        if max_seq_len == 0 {
            return None;
        }
        let mut context_buf = [0i64; super::RERANKER_CONTEXT_CHARS];
        let mut scratch = BpeScratch::default();
        let context_ids = (!left_context.is_empty()).then(|| {
            let count = self.encode_context_tail_into(
                left_context,
                super::RERANKER_CONTEXT_CHARS,
                &mut context_buf,
                &mut scratch,
            );
            &context_buf[..count]
        });
        self.encode_with_context_ids_scratch(context_ids, candidate, max_seq_len, &mut scratch)
    }

    /// Encodes `[BOS, ...context_tail, ...candidate, EOS]` using pre-encoded
    /// `context_ids` (`None` when `left_context` is empty).
    #[cfg(test)]
    pub(crate) fn encode_with_context_ids(
        &self,
        context_ids: Option<&[i64]>,
        candidate: &str,
        max_seq_len: usize,
    ) -> Option<(Vec<i64>, usize)> {
        let mut scratch = BpeScratch::default();
        self.encode_with_context_ids_scratch(context_ids, candidate, max_seq_len, &mut scratch)
    }

    #[cfg(test)]
    fn encode_with_context_ids_scratch(
        &self,
        context_ids: Option<&[i64]>,
        candidate: &str,
        max_seq_len: usize,
        scratch: &mut BpeScratch,
    ) -> Option<(Vec<i64>, usize)> {
        if max_seq_len == 0 {
            return None;
        }
        let mut candidate_ids = Vec::with_capacity(candidate.chars().count());
        self.append_raw_reserved(candidate, &mut candidate_ids, scratch);
        #[cfg(test)]
        self.record_candidate_encode();
        let (context_len, candidate_start, has_eos) =
            context_layout(context_ids, candidate_ids.len(), max_seq_len)?;
        let context_slice = context_ids.unwrap_or(&[]);
        let mut ids =
            Vec::with_capacity(candidate_start + candidate_ids.len() + usize::from(has_eos));
        ids.push(self.bos_id);
        ids.extend_from_slice(&context_slice[context_slice.len() - context_len..]);
        ids.extend_from_slice(&candidate_ids);
        if has_eos {
            ids.push(self.eos_id);
        }
        Some((ids, candidate_start))
    }

    fn encode_char_tail_into(&self, text: &str, limit: usize, out: &mut [i64]) -> usize {
        let start = text
            .char_indices()
            .rev()
            .nth(limit - 1)
            .map_or(0, |(idx, _)| idx);
        let mut count = 0;
        for ch in text[start..].chars() {
            out[count] = self.char_token_id(ch);
            count += 1;
        }
        count
    }

    fn append_raw_with_merges(
        &self,
        text: &str,
        out: &mut Vec<i64>,
        symbols: &mut Vec<BpeSymbol>,
        next: &mut Vec<BpeSymbol>,
    ) {
        let mut chars = text.char_indices().peekable();
        while let Some(&(start, first)) = chars.peek() {
            let is_cjk = super::is_unified_cjk(first);
            let mut end = start + first.len_utf8();
            chars.next();
            while let Some(&(idx, ch)) = chars.peek() {
                if super::is_unified_cjk(ch) != is_cjk {
                    break;
                }
                end = idx + ch.len_utf8();
                chars.next();
            }
            self.encode_segment_with_scratch(&text[start..end], out, symbols, next);
        }
    }

    fn encode_segment_with_scratch(
        &self,
        segment: &str,
        out: &mut Vec<i64>,
        symbols: &mut Vec<BpeSymbol>,
        next: &mut Vec<BpeSymbol>,
    ) {
        symbols.clear();
        for (start, ch) in segment.char_indices() {
            let mut buf = [0u8; 4];
            let encoded = ch.encode_utf8(&mut buf);
            let merge_id = self.merge_token_ids.get(encoded).copied();
            symbols.push(BpeSymbol {
                start,
                end: start + ch.len_utf8(),
                merge_id,
            });
        }
        if symbols.is_empty() {
            return;
        }
        if symbols.len() == 1 {
            let sym = symbols[0];
            out.push(
                self.vocab
                    .get(&segment[sym.start..sym.end])
                    .copied()
                    .unwrap_or(self.unk_id),
            );
            return;
        }
        loop {
            let mut best_rank = usize::MAX;
            let mut best_pair: Option<(u32, u32, Option<u32>)> = None;
            for window in symbols.windows(2) {
                let (Some(left_id), Some(right_id)) = (window[0].merge_id, window[1].merge_id)
                else {
                    continue;
                };
                if let Some(&(rank, merged_id)) = self.merges.get(&(left_id, right_id)) {
                    if rank < best_rank {
                        best_rank = rank;
                        best_pair = Some((left_id, right_id, merged_id));
                    }
                }
            }
            let Some((best_left, best_right, best_merged)) = best_pair else {
                break;
            };
            next.clear();
            let mut idx = 0;
            while idx < symbols.len() {
                if idx + 1 < symbols.len()
                    && symbols[idx].merge_id == Some(best_left)
                    && symbols[idx + 1].merge_id == Some(best_right)
                {
                    next.push(BpeSymbol {
                        start: symbols[idx].start,
                        end: symbols[idx + 1].end,
                        merge_id: best_merged,
                    });
                    idx += 2;
                } else {
                    next.push(symbols[idx]);
                    idx += 1;
                }
            }
            std::mem::swap(symbols, next);
            if symbols.len() < 2 {
                break;
            }
        }
        for sym in symbols.iter() {
            out.push(
                self.vocab
                    .get(&segment[sym.start..sym.end])
                    .copied()
                    .unwrap_or(self.unk_id),
            );
        }
    }
}
