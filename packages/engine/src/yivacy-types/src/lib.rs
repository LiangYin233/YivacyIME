//! Stable, side-effect-free values shared across the Yivacy IME workspace.

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use serde::{Deserialize, Serialize};

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use std::sync::Arc;

/// Returns whether a cooperative cancellation token has been signaled.
#[inline]
pub fn is_cancelled(cancellation: Option<&AtomicBool>) -> bool {
    cancellation.is_some_and(|token| token.load(AtomicOrdering::Acquire))
}

/// Retains at most `limit` smallest items ordered by `compare`, sorted ascending.
pub fn retain_top_sorted<T>(
    items: &mut Vec<T>,
    limit: usize,
    mut compare: impl FnMut(&T, &T) -> Ordering,
) {
    if limit == 0 {
        items.clear();
        return;
    }
    if items.len() > limit {
        items.select_nth_unstable_by(limit, &mut compare);
        items.truncate(limit);
    }
    items.sort_unstable_by(compare);
}

/// Maximum UTF-16 length of one pre-edit string.
pub const MAX_PREEDIT_UTF16: usize = 256;
/// Maximum UTF-16 length of one committed string.
pub const MAX_COMMIT_UTF16: usize = 1024;
/// Maximum number of Unicode scalar values in a dictionary entry.
pub const MAX_ENTRY_CHARS: usize = 256;

/// Checks the text shared by dictionary and user-learning entries.
pub fn is_valid_entry_text(text: &str) -> bool {
    !text.is_empty() && text.chars().nth(MAX_ENTRY_CHARS).is_none()
}

/// Returns whether `text` is a single non-ASCII candidate character.
#[must_use]
pub fn is_single_candidate_char(text: &str) -> bool {
    let mut chars = text.chars();
    matches!((chars.next(), chars.next()), (Some(ch), None) if !ch.is_ascii())
}

/// Counts linguistic units in `text`, collapsing ASCII alphanumeric runs to one unit.
#[must_use]
pub fn text_unit_len(text: &str) -> usize {
    let mut units = 0usize;
    let mut in_ascii_run = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if !in_ascii_run {
                units += 1;
                in_ascii_run = true;
            }
        } else {
            in_ascii_run = false;
            if !ch.is_ascii_whitespace() {
                units += 1;
            }
        }
    }
    units.max(usize::from(!text.is_empty()))
}

/// Stable, machine-readable error codes. Values are part of the C ABI contract.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[repr(u32)]
pub enum ErrorCode {
    /// The action, key, or input is malformed.
    InvalidInput = 1001,
    /// The full-Pinyin code buffer exceeded its input limit.
    InputTooLong = 1004,
    /// The candidate ordinal or id does not exist in this snapshot.
    CandidateOutOfRange = 1005,
    /// There is no active composition to commit.
    NoComposition = 2002,
    /// A handle is unknown, belongs to another thread, or was already released.
    InvalidHandle = 3002,
    /// A bounded counter, allocation, or configured limit was exceeded.
    ResourceLimit = 4001,
    /// The pack is truncated, malformed, or fails an integrity check.
    CorruptPack = 4002,
    /// The pack requests a format or required section this version cannot read.
    UnsupportedPack = 4003,
    /// A file could not be read or written.
    Io = 4004,
    /// Input data could not be parsed or validated.
    Parse = 4005,
    /// An unexpected internal failure occurred.
    Internal = 5001,
}

impl ErrorCode {
    /// Returns the stable numeric representation used at ABI boundaries.
    pub const fn as_u32(self) -> u32 {
        self as u32
    }
}

/// A privacy-safe, stable error value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct YivacyError {
    code: ErrorCode,
}

impl YivacyError {
    /// Creates a stable error without including user text or filesystem contents.
    pub const fn new(code: ErrorCode) -> Self {
        Self { code }
    }

    /// Returns the stable machine-readable code.
    pub const fn code(self) -> ErrorCode {
        self.code
    }
}

impl fmt::Display for YivacyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} ({})", self.code, self.code.as_u32())
    }
}

impl std::error::Error for YivacyError {}

fn is_zero_u16(value: &u16) -> bool {
    *value == 0
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// One normalized platform key event.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct KeyStroke {
    /// Native virtual-key code when available.
    #[serde(default)]
    pub virtual_key: u16,
    /// Hardware scan code from the key message.
    #[serde(default, skip_serializing_if = "is_zero_u16")]
    pub scan_code: u16,
    /// Extended-key bit from the key message.
    #[serde(default, skip_serializing_if = "is_false")]
    pub extended: bool,
    /// True when the OS marked this key-down as an autorepeat.
    #[serde(default, skip_serializing_if = "is_false")]
    pub repeat: bool,
    /// CapsLock toggle state observed for this key event.
    #[serde(default, skip_serializing_if = "is_false")]
    pub caps_lock: bool,
    /// Unicode scalar associated with this key, if it is printable text.
    #[serde(default)]
    pub unicode: Option<char>,
    /// Platform modifier flags.
    #[serde(default)]
    pub modifiers: KeyModifiers,
}

impl KeyStroke {
    /// Creates a text-only key stroke for tests, scripts, and portable hosts.
    pub const fn text(unicode: char) -> Self {
        Self {
            virtual_key: 0,
            scan_code: 0,
            extended: false,
            repeat: false,
            caps_lock: false,
            unicode: Some(unicode),
            modifiers: KeyModifiers(0),
        }
    }
}

/// A host action applied to one session snapshot.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum Action {
    /// Append one printable key to the current code buffer.
    Key(KeyStroke),
    /// Insert a bounded string into the code buffer as one edit.
    InsertText(String),
    /// Remove one Unicode scalar before the cursor.
    Backspace,
    /// Remove one Unicode scalar at the cursor.
    Delete,
    /// Move the code cursor by signed Unicode-scalar positions.
    MoveCursor { delta: i32 },
    /// Commit the selected candidate, or the first visible candidate.
    Commit,
    /// Commit this literal text and end the current composition.
    CommitText(String),
    /// Clear the active composition.
    Cancel,
    /// Clear the composition and reset the session to its initial state.
    Reset,
}

/// Source of one displayed candidate.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateSource {
    /// Candidate is present in the loaded local dictionary.
    Dictionary,
    /// Candidate is the exact raw-code fallback.
    Fallback,
    /// Candidate generated by an input extension provider.
    Generated,
}

/// Engine-owned candidate properties, ordered by their display-label ordering.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CandidateAttribute {
    Abbreviation,
    Gram,
    User,
    Correction,
}

/// A value candidate, valid only in the snapshot that produced it.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Candidate {
    /// Snapshot-local identifier. Never reused by a session.
    pub id: u32,
    /// Text inserted on commit.
    pub text: String,
    /// Number of leading raw-input Unicode scalars consumed by this candidate.
    pub consumed_code_len: u16,
    /// Dictionary code or raw input code.
    pub code: String,
    /// Local source classification.
    pub source: CandidateSource,
    /// Quantized diagnostic ranking score; not a probability.
    pub score_q16: i32,
    /// Ordered, unique engine properties used by ranking, selection, and learning.
    pub attributes: Vec<CandidateAttribute>,
    /// Optional free-form display text supplied by an extension.
    pub annotation: Option<String>,
}

impl Candidate {
    /// Returns whether this candidate carries `attribute`.
    #[must_use]
    pub fn has_attribute(&self, attribute: CandidateAttribute) -> bool {
        self.attributes.contains(&attribute)
    }

    /// Returns whether this candidate was produced via spelling correction.
    #[must_use]
    pub fn is_correction(&self) -> bool {
        self.has_attribute(CandidateAttribute::Correction)
    }

    /// Returns whether this candidate matched via a spelling abbreviation.
    #[must_use]
    pub fn is_abbreviation(&self) -> bool {
        self.has_attribute(CandidateAttribute::Abbreviation)
    }
}

/// Exact, unparsed segment range in Unicode-scalar offsets.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Segment {
    /// Inclusive start position in the code buffer.
    pub start: u16,
    /// Exclusive end position in the code buffer.
    pub end: u16,
    /// Code slice represented by this segment.
    pub code: String,
    /// Whether this segment was found in the dictionary or retained as raw input.
    pub kind: SegmentKind,
}

/// Segment recognition class.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentKind {
    /// The complete code has an exact dictionary match.
    Exact,
    /// No exact dictionary code exists; input remains available as a literal fallback.
    Raw,
    /// The input ends in an unfinished dictionary code and is used for prefix recall.
    Partial,
}

/// Session state carried by a snapshot.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
#[repr(u32)]
pub enum SnapshotStatus {
    /// No active preedit or candidates.
    Idle = 0,
    /// Input is being composed without a visible candidate page.
    Composing = 1,
    /// A candidate page is available.
    CandidateVisible = 2,
}

/// Successfully committed candidate information.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct CommitResult {
    /// Text accepted by the host.
    pub text: String,
    /// Source of the committed value.
    pub source: CandidateSource,
    /// Snapshot-local identifier selected for the commit.
    pub candidate_id: u32,
}

/// Successful commit payload forwarded to the optional local learning sink.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LearningEvent {
    pub code: String,
    pub text: String,
    pub source: CandidateSource,
    /// Word-level decode selected for this commit, in composition order.
    pub token_path: Vec<LearningToken>,
    /// Choices made while composing this committed result, in order.
    pub selection_signals: Vec<LearningSelectionSignal>,
    /// True when this is the final result of a composition that included a
    /// partial segment selection.
    pub permanent: bool,
}

/// Ranking signal for one candidate accepted during a composition.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LearningSelectionSignal {
    /// One-based position in the full candidate list at selection time.
    pub rank: u16,
    /// Whether this candidate differed from the result an unassisted commit
    /// would have selected from the same candidate snapshot.
    pub changed_default: bool,
}

/// One dictionary word retained from an internal decoded path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LearningToken {
    pub code: String,
    pub text: String,
    /// Canonical syllables from the selected dictionary entry. Empty when the
    /// entry only has an inferred reading.
    pub reading: Vec<String>,
}

/// A phrase learned by the user and its canonical pronunciation when known.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LearnedWord {
    pub code: String,
    pub text: String,
    pub reading: Vec<String>,
    /// Weighted user preference for this learned phrase at the current snapshot.
    pub preference_q16: i32,
    /// True when this phrase is retained as a permanent user dictionary entry.
    /// Frequency-only learning must leave this false.
    pub permanent: bool,
}

impl LearnedWord {
    /// Deterministic preference order shared by learned phrase ranking.
    pub fn preference_order(&self, other: &Self) -> Ordering {
        other
            .preference_q16
            .cmp(&self.preference_q16)
            .then_with(|| self.code.cmp(&other.code))
            .then_with(|| self.text.cmp(&other.text))
            .then_with(|| self.reading.cmp(&other.reading))
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct LearnedReadingTrieNode {
    children: BTreeMap<String, usize>,
    non_pinyin_children: Vec<(String, usize)>,
    group_index: Option<usize>,
}

/// Learned phrases with a known reading, grouped and indexed in a syllable trie
/// so a decoder can traverse all matching readings in a single pass.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LearnedWordIndex {
    groups: Vec<LearnedWordGroup>,
    group_by_reading: BTreeMap<Vec<String>, usize>,
    trie_nodes: Vec<LearnedReadingTrieNode>,
    non_pinyin_first_tokens: Vec<String>,
    permanent_phrases: BTreeMap<String, BTreeSet<String>>,
}

/// Learned phrases that share one complete canonical reading.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LearnedWordGroup {
    pub reading: Vec<String>,
    pub words: Vec<LearnedWord>,
}

impl LearnedWordIndex {
    /// Groups rows by their complete reading and sorts each group using the
    /// same deterministic preference order used by learned phrase ranking.
    ///
    /// Rows with a blank code, empty text, or text over the entry limit are skipped.
    pub fn new(words: Vec<LearnedWord>) -> Self {
        let mut index = Self::default();
        let mut grouped = BTreeMap::<Vec<String>, Vec<LearnedWord>>::new();
        for word in words {
            if word.code.is_empty() || !is_valid_entry_text(&word.text) {
                continue;
            }
            if word.permanent {
                index
                    .permanent_phrases
                    .entry(word.code.clone())
                    .or_default()
                    .insert(word.text.clone());
            }
            if !word.reading.is_empty() {
                grouped.entry(word.reading.clone()).or_default().push(word);
            }
        }
        if grouped.is_empty() {
            return index;
        }
        index.groups.reserve(grouped.len());
        index.trie_nodes.push(LearnedReadingTrieNode::default());
        for (reading, mut group_words) in grouped {
            if let Some(first) = reading.first() {
                if yivacy_rules::PINYIN_RULES
                    .syllables
                    .binary_search(&first.as_str())
                    .is_err()
                    && index.non_pinyin_first_tokens.last().map(String::as_str)
                        != Some(first.as_str())
                {
                    index.non_pinyin_first_tokens.push(first.clone());
                }
            }
            group_words.sort_by(LearnedWord::preference_order);
            let group_index = index.groups.len();
            index.group_by_reading.insert(reading.clone(), group_index);
            index.insert_reading_into_trie(&reading, group_index);
            index.groups.push(LearnedWordGroup {
                reading,
                words: group_words,
            });
        }
        index
    }

    fn insert_reading_into_trie(&mut self, reading: &[String], group_index: usize) {
        if self.trie_nodes.is_empty() {
            self.trie_nodes.push(LearnedReadingTrieNode::default());
        }
        let mut node = 0usize;
        for syllable in reading {
            if let Some(&child) = self.trie_nodes[node].children.get(syllable) {
                node = child;
                continue;
            }
            let child = self.trie_nodes.len();
            self.trie_nodes.push(LearnedReadingTrieNode::default());
            self.trie_nodes[node]
                .children
                .insert(syllable.clone(), child);
            if yivacy_rules::PINYIN_RULES
                .syllables
                .binary_search(&syllable.as_str())
                .is_err()
            {
                self.trie_nodes[node]
                    .non_pinyin_children
                    .push((syllable.clone(), child));
            }
            node = child;
        }
        self.trie_nodes[node].group_index = Some(group_index);
    }

    /// Distinct non-pinyin leading reading tokens, in lexicographical order.
    #[must_use]
    pub fn non_pinyin_first_tokens(&self) -> &[String] {
        &self.non_pinyin_first_tokens
    }

    /// Groups whose first syllable equals the supplied syllable.
    pub fn groups_for_first_syllable<'a>(
        &'a self,
        first_syllable: &'a str,
    ) -> impl Iterator<Item = &'a LearnedWordGroup> + 'a {
        self.groups.iter().filter(move |group| {
            group
                .reading
                .first()
                .is_some_and(|first| first == first_syllable)
        })
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.groups.is_empty()
    }

    #[must_use]
    pub fn trie_root(&self) -> usize {
        0
    }

    #[must_use]
    pub fn trie_child(&self, node: usize, syllable: &str) -> Option<usize> {
        self.trie_nodes
            .get(node)
            .and_then(|item| item.children.get(syllable).copied())
    }

    #[must_use]
    pub fn trie_non_pinyin_children(&self, node: usize) -> &[(String, usize)] {
        self.trie_nodes
            .get(node)
            .map_or(&[], |item| item.non_pinyin_children.as_slice())
    }

    #[must_use]
    pub fn trie_group_index(&self, node: usize) -> Option<usize> {
        self.trie_nodes.get(node).and_then(|item| item.group_index)
    }

    #[must_use]
    pub fn group(&self, group_index: usize) -> &LearnedWordGroup {
        &self.groups[group_index]
    }

    pub fn is_permanent_phrase(&self, code: &str, text: &str) -> bool {
        self.permanent_phrases
            .get(code)
            .is_some_and(|texts| texts.contains(text))
    }

    /// Inserts or updates a single learned phrase in place, preserving all invariants.
    pub fn upsert(&mut self, word: LearnedWord) {
        if word.code.is_empty() || !is_valid_entry_text(&word.text) {
            return;
        }
        if word.permanent {
            self.permanent_phrases
                .entry(word.code.clone())
                .or_default()
                .insert(word.text.clone());
        }
        if word.reading.is_empty() {
            return;
        }
        if let Some(first) = word.reading.first() {
            if yivacy_rules::PINYIN_RULES
                .syllables
                .binary_search(&first.as_str())
                .is_err()
            {
                if let Err(pos) = self.non_pinyin_first_tokens.binary_search(first) {
                    self.non_pinyin_first_tokens.insert(pos, first.clone());
                }
            }
        }
        if let Some(&idx) = self.group_by_reading.get(&word.reading) {
            let words = &mut self.groups[idx].words;
            if let Some(existing) = words
                .iter_mut()
                .find(|existing| existing.code == word.code && existing.text == word.text)
            {
                existing.preference_q16 = existing.preference_q16.max(word.preference_q16);
                existing.permanent |= word.permanent;
            } else {
                words.push(word);
            }
            words.sort_by(LearnedWord::preference_order);
        } else {
            let reading = word.reading.clone();
            let group_index = self.groups.len();
            self.group_by_reading.insert(reading.clone(), group_index);
            self.insert_reading_into_trie(&reading, group_index);
            self.groups.push(LearnedWordGroup {
                reading,
                words: vec![word],
            });
        }
    }
}

/// Immutable user-context scorer acquired once before a beam search.
pub trait ContextScoreSnapshot: Send + Sync {
    /// Whether this snapshot contains data that can affect ranking or recall.
    ///
    /// Custom scorers default to active so their existing scoring semantics are
    /// preserved. Snapshots backed by empty storage may return `false` to skip
    /// the user-scoring path for a refresh.
    fn has_ranking_data(&self) -> bool {
        true
    }

    /// Number of trailing history words that determine this history's scores.
    ///
    /// When this and another history both return `Some(n)`, the two histories
    /// with the same last `n` words must produce the same `score_context_q16`
    /// result for every next word. Callers may key scores by this window and
    /// its history suffix; retain the window value in the key. `None` means
    /// scores may depend on the complete history. Custom scorers keep that
    /// conservative behavior unless they explicitly opt into a shorter window.
    fn context_history_window(&self, _history: &[String]) -> Option<usize> {
        None
    }

    /// Returns an unweighted, fixed-point log probability-ratio score.
    fn score_q16(&self, previous_word: &str, next_word: &str) -> i32;

    /// Scores an edge using the words already selected in this composition.
    fn score_context_q16(&self, history: &[String], next_word: &str) -> i32 {
        history
            .last()
            .map_or(0, |previous_word| self.score_q16(previous_word, next_word))
    }

    /// Returns the weighted user preference for a word used as one decode edge.
    fn word_preference_q16(&self, _word: &str) -> i32 {
        0
    }

    /// Returns the weighted preference for a complete learned phrase.
    fn phrase_bonus_q16(&self, _code: &str, _text: &str) -> i32 {
        0
    }

    /// Bounds the combined user score of every candidate whose full code starts
    /// with `code_prefix`, for the supplied history in this snapshot.
    ///
    /// The combined score scales the context score with a saturating multiply
    /// by `weight_percent` followed by division by 100, then saturating-adds
    /// the greater of the word and phrase preferences. Return `None` when no
    /// bound is available.
    fn prefix_user_score_upper_bound_q16(
        &self,
        _history: &[String],
        _code_prefix: &str,
        _weight_percent: u8,
    ) -> Option<i32> {
        None
    }

    /// Learned phrases included in this immutable refresh snapshot.
    fn learned_word_index(&self) -> &LearnedWordIndex {
        static EMPTY: OnceLock<LearnedWordIndex> = OnceLock::new();
        EMPTY.get_or_init(LearnedWordIndex::default)
    }

    /// Optional incremental delta of learned phrases layered over [`Self::learned_word_index`].
    fn delta_learned_word_index(&self) -> Option<&LearnedWordIndex> {
        None
    }

    /// Whether a phrase is present in the permanent user dictionary.
    fn is_permanent_phrase(&self, code: &str, text: &str) -> bool {
        self.learned_word_index().is_permanent_phrase(code, text)
    }
}

/// Thread-safe, non-blocking consumer for successful commit events.
pub trait LearningSink: Send + Sync {
    fn record(&self, event: LearningEvent) -> bool;

    /// Builds an immutable snapshot for one candidate refresh. Implementations
    /// should avoid blocking; the beam only calls the returned in-memory scorer.
    fn context_score_snapshot(&self) -> Option<Arc<dyn ContextScoreSnapshot>> {
        None
    }
}

/// Immutable output of the current session state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Snapshot {
    /// Rendered composition: locked candidate text followed by remaining raw code.
    pub preedit: String,
    /// Cursor offset in UTF-16 code units.
    pub cursor_utf16: u32,
    /// Available segment ranges into `preedit` for its remaining raw-code suffix.
    /// Deferred edit snapshots may omit them until candidate refresh completes.
    pub segments: Vec<Segment>,
    /// Full ordered candidate result set; the window paginates it.
    pub candidates: Vec<Candidate>,
    /// Monotonic identifier of this candidate batch. Every replacement of
    /// `candidates` advances it, so a host-reported page from an older batch is
    /// recognized without comparing candidate identities.
    pub generation: u64,
    /// State-machine state derived from the buffer.
    pub status: SnapshotStatus,
    /// Commit produced by this action, if it committed a candidate.
    pub committed: Option<CommitResult>,
}

mod arc_serde {
    use serde::{Deserialize, Deserializer, Serialize, Serializer};
    use std::sync::Arc;

    pub(super) fn serialize<S, T>(value: &Arc<T>, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        T: Serialize,
    {
        value.as_ref().serialize(serializer)
    }

    pub(super) fn deserialize<'de, D, T>(deserializer: D) -> Result<Arc<T>, D::Error>
    where
        D: Deserializer<'de>,
        T: Deserialize<'de>,
    {
        T::deserialize(deserializer).map(Arc::new)
    }
}

/// Snapshot plus the optional commit event emitted by this action.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct HandleResult {
    /// New immutable session snapshot.
    #[serde(with = "arc_serde")]
    pub snapshot: Arc<Snapshot>,
    /// Present only for a successful commit action.
    pub committed: Option<CommitResult>,
}

/// One physical key event sent to an engine session.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct KeyInputEvent {
    pub phase: KeyEventPhase,
    pub stroke: KeyStroke,
}

/// Non-text state supplied by the host when routing a physical key.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct KeyRoutingContext {
    pub input_mode: InputMode,
    pub viewport: Option<KeyCandidateViewport>,
    pub tap_chorded: bool,
    pub preceded_by_digit: bool,
}

/// Engine decision produced for one routed key event.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeyRoutingDecision {
    pub disposition: KeyDisposition,
    pub effect: Option<KeyEffect>,
    pub snapshot: Option<Arc<Snapshot>>,
    pub candidates_current: bool,
    /// True when this decision replaces the published candidate contents.
    pub candidates_changed: bool,
    /// True when the host must route the release of this key: a tap mapping is
    /// waiting for it.
    pub awaits_release: bool,
}

pub use yivacy_rules::{
    key_codes, CandidateNav, InputMode, KeyCandidateViewport, KeyDisposition, KeyEffect,
    KeyEventPhase, KeyMapping, KeyMappingTrigger, KeyModifiers, KeyOutput, KeyPattern,
    KeyStrokeMatch,
};

#[cfg(test)]
mod tests;
