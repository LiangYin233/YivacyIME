//! Persistent copy-on-write word pool shared across beam arena snapshots.

use rustc_hash::FxHashMap as HashMap;
use std::sync::Arc;

/// Freeze the word pool into an immutable base once it grows past this many unique words.
const WORD_POOL_INITIAL_FREEZE: usize = 32;
/// Re-compact the immutable base once the delta pool exceeds this many words.
const WORD_POOL_COMPACT_THRESHOLD: usize = 256;
/// Maximum dead word slack allowed when sharing an existing immutable base across a shorter prefix.
const WORD_POOL_MAX_SLACK: usize = 256;

fn index_words(words: &[Arc<str>], start_id: usize) -> HashMap<Arc<str>, u32> {
    let mut ids = HashMap::with_capacity_and_hasher(words.len(), Default::default());
    for (offset, word) in words.iter().enumerate() {
        ids.insert(Arc::clone(word), (start_id + offset) as u32);
    }
    ids
}

#[derive(Debug)]
struct WordPoolBase {
    words: Box<[Arc<str>]>,
    ids: HashMap<Arc<str>, u32>,
    bytes: usize,
}

impl WordPoolBase {
    fn from_words(words: Vec<Arc<str>>) -> Self {
        let str_bytes: usize = words.iter().map(|word| word.len() + 16).sum();
        let ids = index_words(&words[1..], 1);
        let vec_bytes = words.len() * std::mem::size_of::<Arc<str>>();
        let map_bytes =
            ids.capacity() * (std::mem::size_of::<Arc<str>>() + std::mem::size_of::<u32>() + 1);
        Self {
            words: words.into_boxed_slice(),
            ids,
            bytes: str_bytes + vec_bytes + map_bytes + std::mem::size_of::<Self>(),
        }
    }

    #[inline(always)]
    fn estimated_bytes(&self) -> usize {
        self.bytes
    }
}

#[derive(Clone, Debug)]
pub(super) struct WordPool {
    base: Option<Arc<WordPoolBase>>,
    extra_words: Vec<Arc<str>>,
    extra_ids: HashMap<Arc<str>, u32>,
}

impl Default for WordPool {
    fn default() -> Self {
        Self {
            base: None,
            extra_words: vec![Arc::from("")],
            extra_ids: HashMap::default(),
        }
    }
}

impl WordPool {
    fn base_len(&self) -> usize {
        self.base.as_ref().map_or(0, |base| base.words.len())
    }

    pub(super) fn len(&self) -> usize {
        self.base_len() + self.extra_words.len()
    }

    pub(super) fn clone_prefix(&self, len: usize) -> (Self, usize) {
        let len = len.min(self.len()).max(1);
        let words = if let Some(base) = &self.base {
            let base_len = base.words.len();
            if len >= base_len {
                let extra_len = (len - base_len).min(self.extra_words.len());
                let extra_words = self.extra_words[..extra_len].to_vec();
                let extra_ids = index_words(&extra_words, base_len);
                return (
                    Self {
                        base: Some(Arc::clone(base)),
                        extra_words,
                        extra_ids,
                    },
                    extra_len,
                );
            }
            if base_len
                <= len
                    .saturating_add(WORD_POOL_MAX_SLACK)
                    .max(len.saturating_mul(2))
            {
                return (
                    Self {
                        base: Some(Arc::clone(base)),
                        extra_words: Vec::new(),
                        extra_ids: HashMap::default(),
                    },
                    0,
                );
            }
            let words = base.words[..len].to_vec();
            if len >= WORD_POOL_INITIAL_FREEZE {
                return (
                    Self {
                        base: Some(Arc::new(WordPoolBase::from_words(words))),
                        extra_words: Vec::new(),
                        extra_ids: HashMap::default(),
                    },
                    len,
                );
            }
            words
        } else {
            self.extra_words[..len].to_vec()
        };
        let extra_ids = index_words(&words[1..], 1);
        (
            Self {
                base: None,
                extra_words: words,
                extra_ids,
            },
            len,
        )
    }

    pub(super) fn freeze_if_needed(&mut self) {
        let should_freeze = match &self.base {
            None => self.extra_words.len() >= WORD_POOL_INITIAL_FREEZE,
            Some(_) => self.extra_words.len() >= WORD_POOL_COMPACT_THRESHOLD,
        };
        if !should_freeze {
            return;
        }
        let mut words = Vec::with_capacity(self.len());
        if let Some(base) = self.base.take() {
            words.extend(base.words.iter().cloned());
        }
        words.append(&mut self.extra_words);
        self.extra_ids.clear();
        self.base = Some(Arc::new(WordPoolBase::from_words(words)));
    }

    pub(super) fn intern(&mut self, text: &str) -> u32 {
        if text.is_empty() {
            return 0;
        }
        if let Some(&id) = self.extra_ids.get(text) {
            return id;
        }
        if let Some(base) = &self.base
            && let Some(&id) = base.ids.get(text)
        {
            return id;
        }
        let id = u32::try_from(self.len()).expect("beam word pool fits in u32");
        let word: Arc<str> = Arc::from(text);
        self.extra_words.push(Arc::clone(&word));
        self.extra_ids.insert(word, id);
        id
    }

    #[inline(always)]
    pub(super) fn get(&self, id: u32) -> &str {
        let idx = id as usize;
        if let Some(base) = &self.base {
            let base_len = base.words.len();
            if idx < base_len {
                return base.words[idx].as_ref();
            }
            return self
                .extra_words
                .get(idx - base_len)
                .map(AsRef::as_ref)
                .unwrap_or("");
        }
        self.extra_words.get(idx).map(AsRef::as_ref).unwrap_or("")
    }

    fn estimated_extra_bytes(&self) -> usize {
        let str_bytes: usize = self.extra_words.iter().map(|w| w.len() + 16).sum();
        let vec_bytes = self.extra_words.capacity() * std::mem::size_of::<Arc<str>>();
        let map_bytes = self.extra_ids.capacity()
            * (std::mem::size_of::<Arc<str>>() + std::mem::size_of::<u32>() + 1);
        str_bytes + vec_bytes + map_bytes
    }

    pub(super) fn add_unique_bytes(
        &self,
        seen: &mut rustc_hash::FxHashSet<usize>,
        total: &mut usize,
    ) {
        if let Some(base) = &self.base {
            let ptr = Arc::as_ptr(base) as usize;
            if seen.insert(ptr) {
                *total += base.estimated_bytes();
            }
        }
        *total += self.estimated_extra_bytes();
    }
}
