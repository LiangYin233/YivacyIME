//! Context and rolling history snapshots for beam and dictionary scoring.

use super::BeamScoreCache;
use std::borrow::Cow;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, OnceLock};
use yivacy_lm::{OctagramModel, PreparedOctagramContext, OCTAGRAM_CONTEXT_CHARS};
use yivacy_types::{ContextScoreSnapshot, LearningToken};

#[derive(Debug)]
pub(crate) struct HistorySnapshot {
    pub(crate) tokens: Arc<[String]>,
    full_hash: u64,
    window_cache: OnceLock<(Option<usize>, u64)>,
}

impl HistorySnapshot {
    pub(crate) fn from_context<'a>(
        user_context_word: Option<&str>,
        initial_context: &[LearningToken],
        extra_words: impl ExactSizeIterator<Item = &'a str>,
    ) -> Self {
        let user_word = user_context_word.filter(|w| !w.is_empty());
        let mut tokens = Vec::with_capacity(
            usize::from(user_word.is_some())
                + initial_context.len().saturating_add(extra_words.len()),
        );
        if let Some(word) = user_word {
            tokens.push(word.to_owned());
        }
        tokens.extend(initial_context.iter().map(|token| token.text.clone()));
        tokens.extend(extra_words.map(str::to_owned));
        Self::new(tokens)
    }

    pub(crate) fn new(tokens: Vec<String>) -> Self {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        tokens.hash(&mut hasher);
        Self {
            tokens: tokens.into(),
            full_hash: hasher.finish(),
            window_cache: OnceLock::new(),
        }
    }

    fn window_and_hash(&self, model: &dyn ContextScoreSnapshot) -> (Option<usize>, u64) {
        *self.window_cache.get_or_init(|| {
            let window = model.context_history_window(&self.tokens);
            let history_hash = if window.is_some() {
                let mut hasher = std::collections::hash_map::DefaultHasher::new();
                history_suffix(&self.tokens, window).hash(&mut hasher);
                hasher.finish()
            } else {
                self.full_hash
            };
            (window, history_hash)
        })
    }

    pub(crate) fn rank_key(&self, model: &dyn ContextScoreSnapshot) -> HistoryRankKey {
        let (window, hash) = self.window_and_hash(model);
        HistoryRankKey {
            tokens: Arc::clone(&self.tokens),
            window,
            hash,
        }
    }
}

/// Shares the path history across buckets and compares the scored suffix on a hash match.
#[derive(Debug)]
pub(crate) struct HistoryRankKey {
    pub(crate) tokens: Arc<[String]>,
    pub(crate) window: Option<usize>,
    pub(crate) hash: u64,
}

impl HistoryRankKey {
    fn suffix(&self) -> &[String] {
        history_suffix(&self.tokens, self.window)
    }
}

impl Hash for HistoryRankKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        (self.hash, self.window).hash(state);
    }
}

impl PartialEq for HistoryRankKey {
    fn eq(&self, other: &Self) -> bool {
        self.hash == other.hash
            && self.window == other.window
            && (Arc::ptr_eq(&self.tokens, &other.tokens) || self.suffix() == other.suffix())
    }
}

impl Eq for HistoryRankKey {}

fn history_suffix(tokens: &[String], window: Option<usize>) -> &[String] {
    let start = window.map_or(0, |window| tokens.len().saturating_sub(window));
    &tokens[start..]
}

/// Resolves the two trailing Octagram context words from earlier committed
/// session text followed by partially selected tokens in the current composition.
pub(crate) fn resolve_initial_octagram_words<'a>(
    initial_context: &'a [LearningToken],
    octagram_context: &'a str,
) -> (Cow<'a, str>, Cow<'a, str>) {
    match initial_context {
        [] => (Cow::Borrowed(""), Cow::Borrowed(octagram_context)),
        [last] => (
            Cow::Borrowed(octagram_context),
            Cow::Borrowed(last.text.as_str()),
        ),
        [.., previous, last] => {
            let suffix_chars = previous.text.chars().count() + last.text.chars().count();
            let previous_word =
                if !octagram_context.is_empty() && suffix_chars < OCTAGRAM_CONTEXT_CHARS {
                    Cow::Owned(format!("{octagram_context}{}", previous.text))
                } else {
                    Cow::Borrowed(previous.text.as_str())
                };
            (previous_word, Cow::Borrowed(last.text.as_str()))
        }
    }
}

/// Trailing Unicode scalars that form the live Octagram context of a beam path.
///
/// Keeping the last five characters independent of word segmentation lets
/// consecutive single-character words contribute the full context window.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct OctagramHistory {
    characters: [char; OCTAGRAM_CONTEXT_CHARS],
    length: u8,
}

impl OctagramHistory {
    pub(crate) fn from_initial(initial_context: &[LearningToken], octagram_context: &str) -> Self {
        let mut history = Self::default();
        history.push_str(octagram_context);
        for token in initial_context {
            history.push_str(&token.text);
        }
        history
    }

    pub(crate) fn push_str(&mut self, text: &str) {
        for character in text.chars() {
            let length = usize::from(self.length);
            if length < OCTAGRAM_CONTEXT_CHARS {
                self.characters[length] = character;
                self.length += 1;
            } else {
                self.characters.copy_within(1.., 0);
                self.characters[OCTAGRAM_CONTEXT_CHARS - 1] = character;
            }
        }
    }

    pub(crate) fn extended(mut self, text: &str) -> Self {
        self.push_str(text);
        self
    }

    pub(crate) fn as_slice(&self) -> &[char] {
        &self.characters[..usize::from(self.length)]
    }

    /// Stable FNV-1a fingerprint used to keep distinct rolling histories apart
    /// only where the trailing two words do not already determine the window.
    pub(crate) fn stable_hash(&self) -> u64 {
        let mut hash = 0xcbf29ce484222325u64;
        for &character in self.as_slice() {
            hash ^= u64::from(character as u32);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash
    }
}

/// Read-only snapshot of the beam path whose next edge is being scored.
#[derive(Clone, Copy)]
pub(crate) struct PathScoringContext<'a> {
    pub(crate) score_q16: i64,
    pub(crate) octagram_score_q16: i64,
    pub(crate) edge_count: u16,
    pub(crate) last_word: &'a str,
    pub(crate) history: Option<&'a HistorySnapshot>,
}

#[derive(Clone, Copy, Default)]
pub(crate) struct BeamScoringContext<'a> {
    pub(crate) octagram: Option<&'a OctagramModel>,
    pub(crate) initial_context: &'a [LearningToken],
    pub(crate) octagram_context: &'a str,
    pub(crate) user_context: Option<&'a dyn ContextScoreSnapshot>,
    pub(crate) user_context_word: Option<&'a str>,
}

impl<'model> BeamScoringContext<'model> {
    pub(crate) fn has_initial_octagram_context(&self) -> bool {
        !self.initial_context.is_empty() || !self.octagram_context.is_empty()
    }

    /// Octagram model for paths that already carry context.
    fn octagram_for(&self, edge_count: u16) -> Option<&'model OctagramModel> {
        self.octagram
            .filter(|_| edge_count > 0 || self.has_initial_octagram_context())
    }

    pub(crate) fn is_zero_octagram(
        &self,
        edge_count: u16,
        ends_input: bool,
        prepared_context: Option<&PreparedOctagramContext>,
    ) -> bool {
        self.octagram_for(edge_count).is_none()
            || prepared_context.is_some_and(|context| !ends_input && !context.has_live_context())
    }

    pub(crate) fn prepared_octagram_context(
        &self,
        edge_count: u16,
        history: &[char],
        score_cache: Option<&mut BeamScoreCache<'_>>,
    ) -> Option<PreparedOctagramContext> {
        self.octagram_for(edge_count)
            .map(|model| match score_cache {
                Some(cache) => cache.prepare_octagram_history(model, history),
                None => model.prepare_context_history(history),
            })
    }

    pub(crate) fn history_snapshot<'a>(
        &self,
        path: &PathScoringContext<'a>,
    ) -> Option<&'a HistorySnapshot> {
        self.user_context.map(|_| {
            path.history
                .expect("user context creates a history snapshot")
        })
    }
}
