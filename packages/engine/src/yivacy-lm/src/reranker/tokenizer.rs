//! Pure-Rust character-level BPE tokenizer reading HuggingFace `tokenizer.json`.

use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use serde::Deserialize;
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

/// Character-level BPE tokenizer matching `Split([^\u4e00-\u9fff]+, Isolated)` + BPE merges.
pub(crate) struct BpeTokenizer {
    vocab: HashMap<String, i64>,
    merges: HashMap<(String, String), usize>,
    cjk_char_ids: Vec<(usize, char)>,
    min_vocab_size: usize,
    pub(crate) pad_id: i64,
    pub(crate) unk_id: i64,
    pub(crate) bos_id: i64,
    pub(crate) eos_id: i64,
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
        let mut max_token_id = 0usize;
        let mut cjk_char_ids = Vec::new();
        for (token, &token_id) in &raw.model.vocab {
            let token_id =
                usize::try_from(token_id).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
            if !token_ids.insert(token_id) {
                return Err(YivacyError::new(ErrorCode::CorruptPack));
            }
            max_token_id = max_token_id.max(token_id);
            let mut chars = token.chars();
            if let (Some(ch), None) = (chars.next(), chars.next()) {
                if super::is_unified_cjk(ch) {
                    cjk_char_ids.push((token_id, ch));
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

        let mut merges =
            HashMap::with_capacity_and_hasher(raw.model.merges.len(), Default::default());
        for (rank, [left, right]) in raw.model.merges.into_iter().enumerate() {
            merges.insert((left, right), rank);
        }

        Ok(Self {
            vocab: raw.model.vocab,
            merges,
            cjk_char_ids,
            min_vocab_size,
            pad_id,
            unk_id,
            bos_id,
            eos_id,
        })
    }

    pub(crate) fn min_vocab_size(&self) -> usize {
        self.min_vocab_size
    }

    /// Single-character CJK vocabulary entries ordered by token id.
    pub(crate) fn cjk_char_ids(&self) -> &[(usize, char)] {
        &self.cjk_char_ids
    }

    pub(crate) fn token_id(&self, token: &str) -> Option<usize> {
        usize::try_from(*self.vocab.get(token)?).ok()
    }

    /// Encodes `text` without special tokens, matching the training tokenizer's pre-tokenizer.
    pub(crate) fn encode_raw(&self, text: &str) -> Vec<i64> {
        let mut ids = Vec::with_capacity(text.chars().count());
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
            self.encode_segment(&text[start..end], &mut ids);
        }
        ids
    }

    /// Encodes `[BOS, ...left_context_tail, ...candidate, EOS]`, keeping the
    /// candidate whole and truncating the context from its left.
    ///
    /// Returns the token ids and the index where the candidate starts.
    pub(crate) fn encode_with_context(
        &self,
        left_context: &str,
        candidate: &str,
        max_seq_len: usize,
    ) -> Option<(Vec<i64>, usize)> {
        if max_seq_len == 0 {
            return None;
        }
        let context_ids = (!left_context.is_empty()).then(|| self.encode_raw(left_context));
        self.encode_with_context_ids(context_ids.as_deref(), candidate, max_seq_len)
    }

    /// Encodes `[BOS, ...context_tail, ...candidate, EOS]` using pre-encoded
    /// `context_ids` (`None` when `left_context` is empty).
    pub(crate) fn encode_with_context_ids(
        &self,
        context_ids: Option<&[i64]>,
        candidate: &str,
        max_seq_len: usize,
    ) -> Option<(Vec<i64>, usize)> {
        if max_seq_len == 0 {
            return None;
        }
        let candidate_ids = self.encode_raw(candidate);
        let (context_ids, candidate_budget) = match context_ids {
            None => (&[][..], max_seq_len.saturating_sub(1)),
            Some(ids) => (ids, max_seq_len.saturating_sub(2)),
        };
        if candidate_ids.len() > candidate_budget {
            return None;
        }
        let candidate_len = candidate_ids.len();
        let context_budget = max_seq_len
            .saturating_sub(2 + candidate_len)
            .min(super::RERANKER_CONTEXT_CHARS);
        let context_len = context_ids.len().min(context_budget);
        let candidate_start = 1 + context_len;
        let mut ids = Vec::with_capacity((2 + context_len + candidate_len).min(max_seq_len));
        ids.push(self.bos_id);
        ids.extend_from_slice(&context_ids[context_ids.len() - context_len..]);
        ids.extend_from_slice(&candidate_ids);
        if ids.len() < max_seq_len {
            ids.push(self.eos_id);
        }
        Some((ids, candidate_start))
    }

    fn encode_segment(&self, segment: &str, out: &mut Vec<i64>) {
        let mut symbols: Vec<String> = segment.chars().map(|ch| ch.to_string()).collect();
        if symbols.is_empty() {
            return;
        }
        if symbols.len() >= 2 {
            loop {
                let mut best_rank = usize::MAX;
                let mut best_pair: Option<(String, String)> = None;
                for window in symbols.windows(2) {
                    let key = (window[0].clone(), window[1].clone());
                    if let Some(&rank) = self.merges.get(&key) {
                        if rank < best_rank {
                            best_rank = rank;
                            best_pair = Some(key);
                        }
                    }
                }
                let Some((left, right)) = best_pair else {
                    break;
                };
                let merged = format!("{left}{right}");
                let mut next = Vec::with_capacity(symbols.len());
                let mut idx = 0;
                while idx < symbols.len() {
                    if idx + 1 < symbols.len() && symbols[idx] == left && symbols[idx + 1] == right
                    {
                        next.push(merged.clone());
                        idx += 2;
                    } else {
                        next.push(symbols[idx].clone());
                        idx += 1;
                    }
                }
                symbols = next;
                if symbols.len() < 2 {
                    break;
                }
            }
        }
        for symbol in symbols {
            out.push(self.vocab.get(&symbol).copied().unwrap_or(self.unk_id));
        }
    }
}
