//! Read-only support for Rime Octagram `.gram` files.
//!
//! Octagram scores are collocation ranking values. They are not conditional
//! probabilities and should only be used as a bounded candidate reranker.

use rustc_hash::FxHashMap as HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use yivacy_rules::{cache_defaults, octagram_defaults};
use yivacy_types::{ErrorCode, SharedResourceBytes, YivacyError};

const FORMAT: &[u8] = b"Rime::Grammar/1.0";
const FORMAT_FIELD_SIZE: usize = 32;
const METADATA_SIZE: usize = FORMAT_FIELD_SIZE + 4 + 4 + 4;
const ARRAY_SIZE_OFFSET: usize = FORMAT_FIELD_SIZE + 4;
const ARRAY_POINTER_OFFSET: usize = FORMAT_FIELD_SIZE + 4 + 4;
const DARTS_UNIT_SIZE: usize = 4;
const DARTS_MAX_RESULTS: usize = 8;
const MAX_ENCODED_UNICODE: usize = 8;
const COLLOCATION_MAX_LENGTH: usize = 6;
const MAX_CONTEXT_CHARS: usize = if MAX_ENCODED_UNICODE < COLLOCATION_MAX_LENGTH - 1 {
    MAX_ENCODED_UNICODE
} else {
    COLLOCATION_MAX_LENGTH - 1
};
/// Maximum trailing Unicode scalars read from preceding context by Octagram.
pub const OCTAGRAM_CONTEXT_CHARS: usize = MAX_CONTEXT_CHARS;
const STORED_VALUE_SCALE: f64 = 10_000.0;

static NEXT_OCTAGRAM_OWNER_ID: AtomicU64 = AtomicU64::new(1);

fn next_octagram_owner_id() -> u64 {
    NEXT_OCTAGRAM_OWNER_ID.fetch_add(1, Ordering::Relaxed)
}

/// A canonical, allocation-free representation of up to five Unicode scalars.
///
/// Octagram considers up to the last five context scalars and the first five
/// word scalars. Keep their full `char` values so cache equality follows the
/// same Unicode boundaries as the scorer.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct CompactUnicodeKey {
    characters: [char; MAX_CONTEXT_CHARS],
    length: u8,
}

impl CompactUnicodeKey {
    const EMPTY: Self = Self {
        characters: ['\0'; MAX_CONTEXT_CHARS],
        length: 0,
    };

    fn from_prefix(text: &str) -> (Self, bool) {
        let mut characters = ['\0'; MAX_CONTEXT_CHARS];
        let mut source = text.chars();
        let mut length = 0;
        for character in source.by_ref().take(MAX_CONTEXT_CHARS) {
            characters[length] = character;
            length += 1;
        }
        (
            Self {
                characters,
                length: length as u8,
            },
            source.next().is_none(),
        )
    }

    fn from_history(history: &[char]) -> Self {
        let start = history.len().saturating_sub(MAX_CONTEXT_CHARS);
        let mut characters = ['\0'; MAX_CONTEXT_CHARS];
        let suffix = &history[start..];
        characters[..suffix.len()].copy_from_slice(suffix);
        Self {
            characters,
            length: suffix.len() as u8,
        }
    }

    fn len(self) -> usize {
        usize::from(self.length)
    }

    fn tail(self, start: usize) -> Self {
        let len = self.len();
        if start >= len {
            return Self::EMPTY;
        }
        let mut characters = ['\0'; MAX_CONTEXT_CHARS];
        let remaining = len - start;
        characters[..remaining].copy_from_slice(&self.characters[start..len]);
        Self {
            characters,
            length: remaining as u8,
        }
    }

    fn encode(self) -> EncodedUnicodePrefix {
        let mut encoded = EncodedUnicodePrefix::default();
        let mut length = 0;
        let mut char_end_mask = 0u64;
        for (character_index, &character) in self.characters[..self.len()].iter().enumerate() {
            let (bytes, byte_count) = encode_unicode_character(character);
            let end = length + byte_count;
            encoded.bytes[length..end].copy_from_slice(&bytes[..byte_count]);
            length = end;
            encoded.character_ends[character_index] = length as u8;
            char_end_mask |= 1u64 << end;
        }
        encoded.length = length as u8;
        encoded.char_end_mask = char_end_mask;
        encoded
    }
}

/// Stack-backed encoded form for the bounded Octagram context and word keys.
#[derive(Clone, Copy)]
struct EncodedUnicodePrefix {
    bytes: [u8; MAX_CONTEXT_CHARS * MAX_ENCODED_UNICODE],
    length: u8,
    character_ends: [u8; MAX_CONTEXT_CHARS],
    char_end_mask: u64,
}

impl Default for EncodedUnicodePrefix {
    fn default() -> Self {
        Self {
            bytes: [0; MAX_CONTEXT_CHARS * MAX_ENCODED_UNICODE],
            length: 0,
            character_ends: [0; MAX_CONTEXT_CHARS],
            char_end_mask: 0,
        }
    }
}

impl EncodedUnicodePrefix {
    fn as_slice(&self) -> &[u8] {
        &self.bytes[..usize::from(self.length)]
    }

    #[inline]
    fn unicode_length_at(&self, byte_length: usize) -> Option<usize> {
        if byte_length > usize::from(self.length) {
            return None;
        }
        if byte_length == 0 {
            return Some(0);
        }
        let bit = 1u64 << byte_length;
        if self.char_end_mask & bit == 0 {
            return None;
        }
        Some((self.char_end_mask & (bit - 1)).count_ones() as usize + 1)
    }
}

/// Stable identity key for caches that depend only on Octagram's canonical
/// live context suffix.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct OctagramScoringContextKey {
    live_suffix: CompactUnicodeKey,
    first_live_is_full_context: bool,
}

#[derive(Clone, Copy)]
struct LiveContextSuffix {
    query_node: u32,
    suffix_length: u8,
    is_full_context: bool,
}

impl LiveContextSuffix {
    const EMPTY: Self = Self {
        query_node: 0,
        suffix_length: 0,
        is_full_context: false,
    };
}

/// Context-side work shared while scoring every entry reached by one beam path.
#[derive(Clone, Copy)]
pub struct PreparedOctagramContext {
    scoring_key: OctagramScoringContextKey,
    live_suffixes: [LiveContextSuffix; MAX_CONTEXT_CHARS],
    live_count: u8,
    collocation_bounds_q16: CollocationUpperQ16,
}

impl PreparedOctagramContext {
    pub fn scoring_suffix_key(&self) -> OctagramScoringContextKey {
        self.scoring_key
    }

    pub fn has_live_context(&self) -> bool {
        self.live_count > 0
    }

    /// Precomputed collocation upper bounds in Q16 at [`octagram_defaults::Q16_PER_SCORE_POINT`].
    pub fn collocation_bounds_q16(&self) -> CollocationUpperQ16 {
        self.collocation_bounds_q16
    }

    pub fn constant_score(&self, is_rear: bool) -> Option<f64> {
        if !is_rear && self.live_count == 0 {
            Some(octagram_defaults::NON_COLLOCATION_PENALTY)
        } else {
            None
        }
    }
}

pub struct PreparedOctagramWord {
    encoded_prefix: EncodedUnicodePrefix,
    prefix_covers_word: bool,
    rear_value: OnceLock<Option<u32>>,
}

/// Per-context collocation score upper bounds in Q16, excluding static `$` rear scores.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CollocationUpperQ16 {
    /// Upper bound for single-character candidate words.
    pub single_char: i32,
    /// Upper bound for multi-character candidate words.
    pub multi_char: i32,
    /// Conservative upper bound covering words of any length.
    pub any: i32,
}

/// Bounded memoization for prepared Octagram contexts across beam refreshes.
#[derive(Clone, Default)]
pub struct OctagramContextCache {
    max_entries: usize,
    contexts: HashMap<CompactUnicodeKey, PreparedOctagramContext>,
}

impl OctagramContextCache {
    pub fn new(max_entries: usize) -> Self {
        Self {
            max_entries,
            contexts: HashMap::default(),
        }
    }

    pub fn with_default_limit() -> Self {
        Self::new(cache_defaults::MAX_OCTAGRAM_CONTEXTS)
    }

    pub fn has_capacity(&self) -> bool {
        self.max_entries > 0
    }

    pub fn trim_between_refreshes(&mut self) {
        let Some(trim_limit) = self.max_entries.checked_mul(3) else {
            return;
        };
        if self.contexts.len() > trim_limit / 4 {
            self.contexts.clear();
        }
    }

    /// Prepares one trailing-character history through the bounded cache.
    pub fn prepare_history_cached(
        &mut self,
        model: &OctagramModel,
        history: &[char],
    ) -> PreparedOctagramContext {
        self.prepare_cached(model, CompactUnicodeKey::from_history(history))
    }

    fn prepare_cached(
        &mut self,
        model: &OctagramModel,
        context_suffix: CompactUnicodeKey,
    ) -> PreparedOctagramContext {
        if let Some(context) = self.contexts.get(&context_suffix) {
            return *context;
        }

        let context = model.prepare_context_suffix(context_suffix);
        if self.contexts.len() < self.max_entries {
            self.contexts.insert(context_suffix, context);
        }
        context
    }
}

/// A validated Rime `Rime::Grammar/1.0` image backed by an in-memory or shared byte buffer.
///
/// The backing remains alive for the lifetime of this value. Every Darts unit
/// access is range checked so malformed offsets cannot escape the array.
#[derive(Clone)]
pub struct OctagramModel {
    backing: SharedResourceBytes,
    array_offset: usize,
    array_units: usize,
    owner_id: u64,
    max_leaf_value: Arc<OnceLock<u32>>,
}

impl std::fmt::Debug for OctagramModel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OctagramModel")
            .field("array_units", &self.array_units)
            .field("owner_id", &self.owner_id)
            .finish_non_exhaustive()
    }
}

impl OctagramModel {
    /// Validates and wraps an owned Octagram grammar byte buffer.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, YivacyError> {
        Self::from_backing(Arc::new(bytes))
    }

    /// Validates and wraps a shared Octagram grammar byte buffer (e.g. host-owned mmap or asset).
    pub fn from_shared(bytes: SharedResourceBytes) -> Result<Self, YivacyError> {
        Self::from_backing(bytes)
    }

    fn from_backing(backing: SharedResourceBytes) -> Result<Self, YivacyError> {
        let (array_offset, array_units) = parse_metadata(backing.as_ref().as_ref())?;
        Ok(Self {
            backing,
            array_offset,
            array_units,
            owner_id: next_octagram_owner_id(),
            max_leaf_value: Arc::new(OnceLock::new()),
        })
    }

    /// Returns the stable identity shared by clones of this model backing.
    pub fn owner_id(&self) -> u64 {
        self.owner_id
    }

    #[inline(always)]
    fn array_bytes(&self) -> &[u8] {
        let end = self.array_offset + self.array_units * DARTS_UNIT_SIZE;
        &self.backing.as_ref().as_ref()[self.array_offset..end]
    }

    fn max_leaf_value(&self) -> u32 {
        *self.max_leaf_value.get_or_init(|| {
            let mut max_val = 0u32;
            for chunk in self.array_bytes().chunks_exact(DARTS_UNIT_SIZE) {
                let unit = u32::from_le_bytes([chunk[0], chunk[1], chunk[2], chunk[3]]);
                if unit & (1 << 31) != 0 {
                    max_val = max_val.max(darts_value(unit));
                }
            }
            max_val
        })
    }

    pub fn max_context_score_q16(
        &self,
        context: &PreparedOctagramContext,
        q16_per_score_point: f64,
    ) -> i32 {
        let rear_upper = collocation_value_upper_q16(
            self.max_leaf_value(),
            octagram_defaults::REAR_PENALTY,
            q16_per_score_point,
        );
        if context.live_count == 0 {
            return rear_upper;
        }
        self.collocation_upper_bounds_q16(context, q16_per_score_point)
            .any
            .max(rear_upper)
    }

    /// Upper bound in Q16 for live collocation matches only (excluding static `$` rear scores).
    pub fn max_context_collocation_score_q16(
        &self,
        context: &PreparedOctagramContext,
        q16_per_score_point: f64,
    ) -> i32 {
        self.collocation_upper_bounds_q16(context, q16_per_score_point)
            .any
    }

    /// Computes exact collocation upper bounds split by candidate word length.
    ///
    /// Uses the model's global maximum leaf value with the tightest applicable
    /// penalty per live context suffix so bound evaluation is O(1) without
    /// scanning Darts subtrees on the hot decode path.
    pub fn collocation_upper_bounds_q16(
        &self,
        context: &PreparedOctagramContext,
        q16_per_score_point: f64,
    ) -> CollocationUpperQ16 {
        if context.live_count == 0 {
            return CollocationUpperQ16::default();
        }
        if q16_per_score_point == octagram_defaults::Q16_PER_SCORE_POINT {
            return context.collocation_bounds_q16;
        }
        self.compute_collocation_upper_bounds(
            &context.live_suffixes[..usize::from(context.live_count)],
            q16_per_score_point,
        )
    }

    fn compute_collocation_upper_bounds(
        &self,
        live_suffixes: &[LiveContextSuffix],
        q16_per_score_point: f64,
    ) -> CollocationUpperQ16 {
        if live_suffixes.is_empty() {
            return CollocationUpperQ16::default();
        }
        if !q16_per_score_point.is_finite() || q16_per_score_point < 0.0 {
            return CollocationUpperQ16 {
                single_char: i32::MAX,
                multi_char: i32::MAX,
                any: i32::MAX,
            };
        }
        let max_val = self.max_leaf_value();
        let multi_penalty = octagram_defaults::COLLOCATION_PENALTY;
        let weak_penalty = octagram_defaults::WEAK_COLLOCATION_PENALTY;
        let mut single_char = 0i32;
        let mut multi_char = 0i32;
        let mut any = 0i32;
        for suffix in live_suffixes {
            let len1_penalty = if usize::from(suffix.suffix_length) >= 2 || suffix.is_full_context {
                multi_penalty
            } else {
                weak_penalty
            };
            let q1 = collocation_value_upper_q16(max_val, len1_penalty, q16_per_score_point);
            let qm = collocation_value_upper_q16(max_val, multi_penalty, q16_per_score_point);
            single_char = single_char.max(q1);
            multi_char = multi_char.max(qm);
            if usize::from(suffix.suffix_length) == 1 {
                multi_char = multi_char.max(collocation_value_upper_q16(
                    max_val,
                    weak_penalty,
                    q16_per_score_point,
                ));
            }
            any = any.max(q1).max(qm);
        }
        CollocationUpperQ16 {
            single_char,
            multi_char,
            any,
        }
    }

    /// Prepares Octagram context from the trailing Unicode scalars of a beam path.
    pub fn prepare_context_history(&self, history: &[char]) -> PreparedOctagramContext {
        self.prepare_context_suffix(CompactUnicodeKey::from_history(history))
    }

    fn prepare_context_suffix(&self, context_suffix: CompactUnicodeKey) -> PreparedOctagramContext {
        let array = self.array_bytes();
        let context_query = context_suffix.encode();
        let context_query_bytes = context_query.as_slice();
        let context_length = context_suffix.len();
        let mut live_suffixes = [LiveContextSuffix::EMPTY; MAX_CONTEXT_CHARS];
        let mut live_count = 0usize;
        let mut first_live = None;
        let mut context_start = 0;
        for (start_index, &context_end) in context_query
            .character_ends
            .iter()
            .take(context_length)
            .enumerate()
        {
            if let Some(query_node) =
                query_node_after_prefix(array, &context_query_bytes[context_start..])
            {
                first_live.get_or_insert(start_index);
                live_suffixes[live_count] = LiveContextSuffix {
                    query_node,
                    suffix_length: (context_length - start_index) as u8,
                    is_full_context: start_index == 0,
                };
                live_count += 1;
            }
            context_start = usize::from(context_end);
        }
        let scoring_key = match first_live {
            Some(index) => OctagramScoringContextKey {
                live_suffix: context_suffix.tail(index),
                first_live_is_full_context: index == 0,
            },
            None => OctagramScoringContextKey {
                live_suffix: CompactUnicodeKey::EMPTY,
                first_live_is_full_context: false,
            },
        };
        let collocation_bounds_q16 = self.compute_collocation_upper_bounds(
            &live_suffixes[..live_count],
            octagram_defaults::Q16_PER_SCORE_POINT,
        );
        PreparedOctagramContext {
            scoring_key,
            live_suffixes,
            live_count: live_count as u8,
            collocation_bounds_q16,
        }
    }

    pub fn prepare_word(&self, word: &str) -> PreparedOctagramWord {
        let (prefix, prefix_covers_word) = CompactUnicodeKey::from_prefix(word);
        let encoded_prefix = prefix.encode();
        PreparedOctagramWord {
            encoded_prefix,
            prefix_covers_word,
            rear_value: OnceLock::new(),
        }
    }

    /// Evaluates the context-independent `$` rear score for a prepared word.
    pub fn rear_score_raw(&self, word: &PreparedOctagramWord) -> Option<f64> {
        if !word.prefix_covers_word {
            return None;
        }
        let rear_value = *word
            .rear_value
            .get_or_init(|| rear_value_in(self.array_bytes(), word.encoded_prefix.as_slice()));
        rear_value.map(|value| value as f64 / STORED_VALUE_SCALE + octagram_defaults::REAR_PENALTY)
    }

    /// Evaluates only the history-dependent collocation score against `context`.
    pub fn score_prepared_word_context_only(
        &self,
        context: &PreparedOctagramContext,
        word: &PreparedOctagramWord,
    ) -> f64 {
        score_prepared_word_context_in(self.array_bytes(), context, word)
    }

    /// Returns the raw Darts array slice for batch scoring without repeated vtable dispatch.
    pub fn raw_array_view(&self) -> &[u8] {
        self.array_bytes()
    }

    /// Evaluates only the history-dependent collocation score using a pre-fetched array slice.
    #[inline]
    pub fn score_prepared_word_context_in(
        array: &[u8],
        context: &PreparedOctagramContext,
        word: &PreparedOctagramWord,
    ) -> f64 {
        score_prepared_word_context_in(array, context, word)
    }

    pub fn score_prepared_word(
        &self,
        context: &PreparedOctagramContext,
        word: &PreparedOctagramWord,
        is_rear: bool,
    ) -> f64 {
        let mut result = score_prepared_word_context_in(self.array_bytes(), context, word);
        if is_rear {
            if let Some(rear_score) = self.rear_score_raw(word) {
                result = result.max(rear_score);
            }
        }
        result
    }
}

fn collocation_value_upper_q16(value: u32, penalty: f64, q16_per_score_point: f64) -> i32 {
    if !q16_per_score_point.is_finite() || q16_per_score_point < 0.0 {
        return i32::MAX;
    }
    let raw = f64::from(value) / STORED_VALUE_SCALE + penalty;
    let net = (raw - octagram_defaults::NON_COLLOCATION_PENALTY).max(0.0);
    let scaled = (net * q16_per_score_point).ceil();
    if scaled.is_nan() {
        0
    } else {
        scaled.clamp(0.0, f64::from(i32::MAX)) as i32
    }
}

#[inline]
fn score_prepared_word_context_in(
    array: &[u8],
    context: &PreparedOctagramContext,
    word: &PreparedOctagramWord,
) -> f64 {
    let word_query = word.encoded_prefix.as_slice();
    let mut result = octagram_defaults::NON_COLLOCATION_PENALTY;
    for suffix in &context.live_suffixes[..usize::from(context.live_count)] {
        for_each_common_prefix_search_from_node(
            array,
            suffix.query_node,
            word_query,
            DARTS_MAX_RESULTS,
            |value, matched_bytes| {
                let Some(matched_length) = word.encoded_prefix.unicode_length_at(matched_bytes)
                else {
                    return;
                };
                let matches_whole_word = matched_bytes == word_query.len();
                if matched_length == 1
                    && !matches_whole_word
                    && usize::from(suffix.suffix_length) >= 2
                {
                    return;
                }
                let matches_whole_query = suffix.is_full_context && matches_whole_word;
                let penalty = if usize::from(suffix.suffix_length).saturating_add(matched_length)
                    >= octagram_defaults::COLLOCATION_MIN_LENGTH
                    || matches_whole_query
                {
                    octagram_defaults::COLLOCATION_PENALTY
                } else {
                    octagram_defaults::WEAK_COLLOCATION_PENALTY
                };
                result = result.max(value as f64 / STORED_VALUE_SCALE + penalty);
            },
        );
    }
    result
}

fn rear_value_in(array: &[u8], word_query: &[u8]) -> Option<u32> {
    let node = query_node_after_prefix(array, word_query)?;
    let mut rear_value = None;
    for_each_common_prefix_search_from_node(array, node, b"$", 1, |value, _| {
        rear_value = Some(value);
    });
    rear_value
}

#[inline(always)]
fn unit_in(array: &[u8], index: u32) -> Option<u32> {
    let byte_offset = (index as usize) * DARTS_UNIT_SIZE;
    let bytes = array.get(byte_offset..byte_offset + DARTS_UNIT_SIZE)?;
    Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

#[inline]
fn for_each_common_prefix_search_from_node(
    array: &[u8],
    mut node: u32,
    query: &[u8],
    max_results: usize,
    mut visit: impl FnMut(u32, usize),
) {
    let mut result_count = 0;
    for (index, &byte) in query.iter().enumerate() {
        let target = node ^ u32::from(byte);
        let Some(unit) = unit_in(array, target) else {
            return;
        };
        if darts_label(unit) != u32::from(byte) {
            return;
        }
        node = target ^ darts_offset(unit);
        if darts_has_leaf(unit) {
            if let Some(leaf) = unit_in(array, node) {
                if result_count < max_results {
                    visit(darts_value(leaf), index + 1);
                    result_count += 1;
                    if result_count == max_results {
                        return;
                    }
                }
            }
        }
    }
}

fn query_node_after_prefix(array: &[u8], prefix: &[u8]) -> Option<u32> {
    let mut node = 0u32;
    for &byte in prefix {
        let unit = unit_in(array, node)?;
        let next = node ^ darts_offset(unit) ^ u32::from(byte);
        let next_unit = unit_in(array, next)?;
        if darts_label(next_unit) != u32::from(byte) {
            return None;
        }
        node = next;
    }

    let unit = unit_in(array, node)?;
    Some(node ^ darts_offset(unit))
}

/// Validates an Octagram grammar byte buffer without retaining it.
pub fn validate_octagram_bytes(bytes: &[u8]) -> Result<(), YivacyError> {
    parse_metadata(bytes).map(|_| ())
}

fn corrupt() -> YivacyError {
    YivacyError::new(ErrorCode::CorruptPack)
}

fn parse_metadata(bytes: &[u8]) -> Result<(usize, usize), YivacyError> {
    if bytes.len() < METADATA_SIZE {
        return Err(corrupt());
    }

    let format_field = bytes.get(..FORMAT_FIELD_SIZE).ok_or_else(corrupt)?;
    let nul = format_field
        .iter()
        .position(|byte| *byte == 0)
        .ok_or_else(corrupt)?;
    let format = &format_field[..nul];
    if format != FORMAT {
        return Err(YivacyError::new(ErrorCode::UnsupportedPack));
    }
    if format_field[nul + 1..].iter().any(|byte| *byte != 0) {
        return Err(corrupt());
    }

    let array_units = read_u32(bytes, ARRAY_SIZE_OFFSET)? as usize;
    if array_units == 0 {
        return Err(corrupt());
    }
    let relative_offset = i32::from_le_bytes(
        bytes
            .get(ARRAY_POINTER_OFFSET..ARRAY_POINTER_OFFSET + 4)
            .ok_or_else(corrupt)?
            .try_into()
            .map_err(|_| corrupt())?,
    );
    if relative_offset == 0 {
        return Err(corrupt());
    }
    let target = i64::try_from(ARRAY_POINTER_OFFSET)
        .map_err(|_| corrupt())?
        .checked_add(i64::from(relative_offset))
        .ok_or_else(corrupt)?;
    let array_offset = usize::try_from(target).map_err(|_| corrupt())?;
    let array_bytes = array_units
        .checked_mul(DARTS_UNIT_SIZE)
        .ok_or_else(corrupt)?;
    let array_end = array_offset.checked_add(array_bytes).ok_or_else(corrupt)?;
    if array_offset < METADATA_SIZE
        || array_offset % DARTS_UNIT_SIZE != 0
        || array_end > bytes.len()
    {
        return Err(corrupt());
    }
    validate_darts_root(bytes, array_offset, array_units)?;
    Ok((array_offset, array_units))
}

fn validate_darts_root(
    bytes: &[u8],
    array_offset: usize,
    array_units: usize,
) -> Result<(), YivacyError> {
    let root = read_array_unit(bytes, array_offset, 0, array_units)?;
    if darts_label(root) != 0 || darts_has_leaf(root) {
        return Err(corrupt());
    }

    let offset = darts_offset(root);
    let has_child = (1u32..=u32::from(u8::MAX)).any(|label| {
        let index = offset ^ label;
        let Ok(index) = usize::try_from(index) else {
            return false;
        };
        read_array_unit(bytes, array_offset, index, array_units)
            .is_ok_and(|unit| darts_label(unit) == label)
    });
    if !has_child {
        return Err(corrupt());
    }
    Ok(())
}

fn read_array_unit(
    bytes: &[u8],
    array_offset: usize,
    index: usize,
    array_units: usize,
) -> Result<u32, YivacyError> {
    if index >= array_units {
        return Err(corrupt());
    }
    let start = array_offset
        .checked_add(index.checked_mul(DARTS_UNIT_SIZE).ok_or_else(corrupt)?)
        .ok_or_else(corrupt)?;
    read_u32(bytes, start)
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, YivacyError> {
    let value: [u8; 4] = bytes
        .get(offset..offset.checked_add(4).ok_or_else(corrupt)?)
        .ok_or_else(corrupt)?
        .try_into()
        .map_err(|_| corrupt())?;
    Ok(u32::from_le_bytes(value))
}

fn darts_offset(unit: u32) -> u32 {
    let offset = unit >> 10;
    if unit & (1 << 9) != 0 {
        offset << 8
    } else {
        offset
    }
}

fn darts_label(unit: u32) -> u32 {
    unit & ((1 << 31) | 0xff)
}

fn darts_has_leaf(unit: u32) -> bool {
    unit & (1 << 8) != 0
}

fn darts_value(unit: u32) -> u32 {
    unit & ((1 << 31) - 1)
}

/// Encodes `text` into the byte form Octagram grammar keys are stored in.
///
/// Grammar files are produced outside this repository, so tests that build a
/// `.gram` fixture need the same key encoding the reader decodes.
pub fn encode_unicode(text: &str) -> Vec<u8> {
    let mut encoded = Vec::with_capacity(text.len().saturating_mul(2));
    for character in text.chars() {
        let (bytes, byte_count) = encode_unicode_character(character);
        encoded.extend_from_slice(&bytes[..byte_count]);
    }
    encoded
}

fn encode_unicode_character(character: char) -> ([u8; MAX_ENCODED_UNICODE], usize) {
    let mut bytes = [0; MAX_ENCODED_UNICODE];
    let mut length = 0;
    {
        let mut push = |byte| {
            bytes[length] = byte;
            length += 1;
        };
        let mut codepoint = character as u32;
        if codepoint < 0x80 {
            push(if codepoint == 0 {
                0xe0
            } else {
                codepoint as u8
            });
        } else if (0x4000..0xa000).contains(&codepoint) {
            if codepoint & 0xff == 0 {
                push(0xe1);
                push(((codepoint >> 8) + 0x40) as u8);
            } else {
                push(((codepoint >> 8) + 0x40) as u8);
                push((codepoint & 0xff) as u8);
            }
        } else {
            let mut bits = 32i32;
            while bits > 0 && codepoint & 0xfe00_0000 == 0 {
                bits -= 7;
                codepoint <<= 7;
            }
            let bytes_to_encode = ((bits + 6) / 7) as usize;
            push(0xe0 | bytes_to_encode as u8);
            for _ in 0..bytes_to_encode {
                push(((codepoint >> 25) as u8 & 0x7f) | 0x80);
                codepoint <<= 7;
            }
        }
    }
    (bytes, length)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(octagram);
}
