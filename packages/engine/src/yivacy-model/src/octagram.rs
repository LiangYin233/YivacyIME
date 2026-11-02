//! Read-only support for Rime Octagram `.gram` files.
//!
//! Octagram scores are collocation ranking values. They are not conditional
//! probabilities and should only be used as a bounded candidate reranker.

use std::collections::HashMap;
use std::fs::File;
use std::path::Path;
use std::sync::OnceLock;

use memmap2::{Mmap, MmapOptions};
use yivacy_types::{ErrorCode, YivacyError};

const FORMAT: &[u8] = b"Rime::Grammar/1.0";
const FORMAT_FIELD_SIZE: usize = 32;
const METADATA_SIZE: usize = FORMAT_FIELD_SIZE + 4 + 4 + 4;
const ARRAY_SIZE_OFFSET: usize = FORMAT_FIELD_SIZE + 4;
const ARRAY_POINTER_OFFSET: usize = FORMAT_FIELD_SIZE + 4 + 4;
const DARTS_UNIT_SIZE: usize = 4;
const DARTS_MAX_RESULTS: usize = 8;
const MAX_ENCODED_UNICODE: usize = 8;
const COLLOCATION_MAX_LENGTH: usize = 4;
const MAX_CONTEXT_CHARS: usize = if MAX_ENCODED_UNICODE < COLLOCATION_MAX_LENGTH - 1 {
    MAX_ENCODED_UNICODE
} else {
    COLLOCATION_MAX_LENGTH - 1
};
const STORED_VALUE_SCALE: f64 = 10_000.0;

/// A canonical, allocation-free representation of up to three Unicode scalars.
///
/// Octagram only considers the last three context scalars and the first three
/// word scalars. Keep their full `char` values so cache equality follows the
/// same Unicode boundaries as the scorer.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct CompactUnicodeKey {
    characters: [char; MAX_CONTEXT_CHARS],
    length: u8,
}

impl CompactUnicodeKey {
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

    fn suffix(text: &str) -> Self {
        Self::from_reversed_suffix(text.chars().rev())
    }

    fn suffix_parts(previous_word: &str, last_word: &str) -> Self {
        Self::from_reversed_suffix(last_word.chars().rev().chain(previous_word.chars().rev()))
    }

    fn from_reversed_suffix(characters: impl Iterator<Item = char>) -> Self {
        let mut suffix = ['\0'; MAX_CONTEXT_CHARS];
        let mut length = 0;
        for character in characters.take(MAX_CONTEXT_CHARS) {
            suffix[length] = character;
            length += 1;
        }
        suffix[..length].reverse();
        Self {
            characters: suffix,
            length: length as u8,
        }
    }

    fn len(self) -> usize {
        usize::from(self.length)
    }

    fn is_empty(self) -> bool {
        self.length == 0
    }

    fn encode(self) -> EncodedUnicodePrefix {
        let mut encoded = EncodedUnicodePrefix::default();
        let mut length = 0;
        for (character_index, &character) in self.characters[..self.len()].iter().enumerate() {
            let (bytes, byte_count) = encode_unicode_character(character);
            let end = length + byte_count;
            encoded.bytes[length..end].copy_from_slice(&bytes[..byte_count]);
            length = end;
            encoded.character_ends[character_index] = length as u8;
        }
        encoded.length = length as u8;
        encoded.character_count = self.length;
        encoded
    }
}

/// Stack-backed encoded form for the bounded Octagram context and word keys.
#[derive(Clone, Copy)]
struct EncodedUnicodePrefix {
    bytes: [u8; MAX_CONTEXT_CHARS * MAX_ENCODED_UNICODE],
    length: u8,
    character_ends: [u8; MAX_CONTEXT_CHARS],
    character_count: u8,
}

impl Default for EncodedUnicodePrefix {
    fn default() -> Self {
        Self {
            bytes: [0; MAX_CONTEXT_CHARS * MAX_ENCODED_UNICODE],
            length: 0,
            character_ends: [0; MAX_CONTEXT_CHARS],
            character_count: 0,
        }
    }
}

impl EncodedUnicodePrefix {
    fn as_slice(&self) -> &[u8] {
        &self.bytes[..usize::from(self.length)]
    }

    fn unicode_length_at(&self, byte_length: usize) -> Option<usize> {
        if byte_length > usize::from(self.length) {
            return None;
        }
        if byte_length == 0 {
            return Some(0);
        }
        self.character_ends[..usize::from(self.character_count)]
            .iter()
            .position(|end| usize::from(*end) == byte_length)
            .map(|character_index| character_index + 1)
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct OctagramScoreKey {
    model_identity: usize,
    context_suffix: CompactUnicodeKey,
    word_prefix: CompactUnicodeKey,
    word_prefix_covers_word: bool,
    is_rear: bool,
}

impl OctagramScoreKey {
    fn new(
        model: &OctagramModel,
        context_suffix: CompactUnicodeKey,
        word: &PreparedOctagramWord,
        is_rear: bool,
    ) -> Self {
        Self {
            model_identity: std::ptr::from_ref(model) as usize,
            context_suffix,
            word_prefix: word.prefix,
            word_prefix_covers_word: word.prefix_covers_word,
            is_rear,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct PreparedContextKey {
    model_identity: usize,
    context_suffix: CompactUnicodeKey,
}

impl PreparedContextKey {
    fn new(model: &OctagramModel, context_suffix: CompactUnicodeKey) -> Self {
        Self {
            model_identity: std::ptr::from_ref(model) as usize,
            context_suffix,
        }
    }
}

/// Stable identity key for beam-local caches that depend only on Octagram's
/// bounded scoring context suffix.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) struct OctagramScoringContextKey {
    model_identity: usize,
    context_suffix: CompactUnicodeKey,
}

#[derive(Clone, Copy)]
struct PreparedContextSuffix {
    query_node: Option<u32>,
    suffix_length: usize,
    is_full_context: bool,
}

impl PreparedContextSuffix {
    const EMPTY: Self = Self {
        query_node: None,
        suffix_length: 0,
        is_full_context: false,
    };
}

/// Context-side work shared while scoring every entry reached by one beam path.
#[derive(Clone, Copy)]
pub(crate) struct PreparedOctagramContext {
    model_identity: usize,
    context_suffix: CompactUnicodeKey,
    suffixes: [PreparedContextSuffix; MAX_CONTEXT_CHARS],
    suffix_count: u8,
}

impl PreparedOctagramContext {
    pub(crate) fn scoring_suffix_key(&self) -> OctagramScoringContextKey {
        OctagramScoringContextKey {
            model_identity: self.model_identity,
            context_suffix: self.context_suffix,
        }
    }
}

pub(crate) struct PreparedOctagramWord {
    prefix: CompactUnicodeKey,
    encoded_prefix: EncodedUnicodePrefix,
    prefix_covers_word: bool,
    model_identity: usize,
    rear_value: OnceLock<Option<u32>>,
}

/// Bounded memoization for the repeated Octagram lookups within one correction search.
#[derive(Default)]
pub(crate) struct OctagramScoreCache {
    scores: HashMap<OctagramScoreKey, f64>,
    contexts: HashMap<PreparedContextKey, PreparedOctagramContext>,
}

impl OctagramScoreCache {
    #[cfg(test)]
    pub(crate) fn score(
        &mut self,
        model: &OctagramModel,
        context: &PreparedOctagramContext,
        word: &PreparedOctagramWord,
        is_rear: bool,
    ) -> f64 {
        self.score_prepared_cached(model, context, word, is_rear)
    }

    /// Prepares one context suffix through the bounded cache and returns a copy
    /// that callers can reuse across all candidate words for the same path.
    pub(crate) fn prepare_parts_cached(
        &mut self,
        model: &OctagramModel,
        previous_word: &str,
        last_word: &str,
    ) -> PreparedOctagramContext {
        let context_suffix = CompactUnicodeKey::suffix_parts(previous_word, last_word);
        let context_key = PreparedContextKey::new(model, context_suffix);
        if let Some(context) = self.contexts.get(&context_key) {
            return *context;
        }

        let context_capacity_reached =
            self.contexts.len() >= model.parameters.cache.max_correction_scores;
        let context = model.prepare_context_suffix(context_suffix);
        if !context_capacity_reached {
            self.contexts.insert(context_key, context);
        }
        context
    }

    /// Scores a prepared word, bypassing score-cache probes after the bounded
    /// score cache fills. Recomputing a score preserves its exact value.
    pub(crate) fn score_prepared_cached(
        &mut self,
        model: &OctagramModel,
        context: &PreparedOctagramContext,
        word: &PreparedOctagramWord,
        is_rear: bool,
    ) -> f64 {
        let score_key = (self.scores.len() < model.parameters.cache.max_correction_scores)
            .then(|| OctagramScoreKey::new(model, context.context_suffix, word, is_rear));
        if let Some(key) = score_key {
            if let Some(score) = self.scores.get(&key) {
                return *score;
            }
        }
        let score = model.score_prepared_word(context, word, is_rear);
        if let Some(key) = score_key {
            self.scores.insert(key, score);
        }
        score
    }

    /// Scores a word using a context prepared once per model and Unicode suffix.
    pub(crate) fn score_parts(
        &mut self,
        model: &OctagramModel,
        previous_word: &str,
        last_word: &str,
        word: &PreparedOctagramWord,
        is_rear: bool,
    ) -> f64 {
        let context_suffix = CompactUnicodeKey::suffix_parts(previous_word, last_word);
        let context_key = PreparedContextKey::new(model, context_suffix);
        let score_key = (self.scores.len() < model.parameters.cache.max_correction_scores)
            .then(|| OctagramScoreKey::new(model, context_suffix, word, is_rear));
        if let Some(key) = score_key {
            if let Some(score) = self.scores.get(&key) {
                return *score;
            }
        }

        let score = if let Some(context) = self.contexts.get(&context_key) {
            model.score_prepared_word(context, word, is_rear)
        } else {
            let context_capacity_reached =
                self.contexts.len() >= model.parameters.cache.max_correction_scores;
            let context = model.prepare_context_suffix(context_suffix);
            let score = model.score_prepared_word(&context, word, is_rear);
            if !context_capacity_reached {
                self.contexts.insert(context_key, context);
            }
            score
        };
        if let Some(key) = score_key {
            self.scores.insert(key, score);
        }
        score
    }
}

/// A validated Rime `Rime::Grammar/1.0` image backed by a read-only mmap.
///
/// The mapping remains alive for the lifetime of this value. Every Darts unit
/// access is range checked so malformed offsets cannot escape the mapped array.
#[derive(Clone)]
pub struct OctagramModel {
    parameters: std::sync::Arc<yivacy_rules::EngineParameters>,
    mapping: std::sync::Arc<Mmap>,
    array_offset: usize,
    array_units: usize,
}

impl std::fmt::Debug for OctagramModel {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OctagramModel")
            .field("array_units", &self.array_units)
            .finish_non_exhaustive()
    }
}

impl OctagramModel {
    /// Opens and validates an Octagram grammar file using a read-only mapping.
    pub fn open(path: impl AsRef<Path>) -> Result<Self, YivacyError> {
        let file = File::open(path).map_err(|_| YivacyError::new(ErrorCode::Io))?;
        let mapping = unsafe { MmapOptions::new().map(&file) }
            .map_err(|_| YivacyError::new(ErrorCode::Io))?;
        let (array_offset, array_units) = parse_metadata(&mapping)?;
        Ok(Self {
            parameters: std::sync::Arc::new(yivacy_rules::EngineParameters::default()),
            mapping: std::sync::Arc::new(mapping),
            array_offset,
            array_units,
        })
    }

    pub fn with_parameters(
        mut self,
        parameters: std::sync::Arc<yivacy_rules::EngineParameters>,
    ) -> Self {
        self.parameters = parameters;
        self
    }

    /// Returns the Octagram collocation score for a context and candidate word.
    ///
    /// Scores use upstream Octagram units: stored values are divided by 10000,
    /// then the collocation, weak-collocation, non-collocation, or rear penalty
    /// is added. The highest applicable score is returned.
    pub fn score(&self, context: &str, word: &str, is_rear: bool) -> f64 {
        let prepared_context = self.prepare_context_suffix(CompactUnicodeKey::suffix(context));
        let prepared_word = self.prepare_word(word);
        self.score_prepared_word(&prepared_context, &prepared_word, is_rear)
    }

    #[cfg(test)]
    pub(crate) fn prepare_context(&self, context: &str) -> PreparedOctagramContext {
        self.prepare_context_suffix(CompactUnicodeKey::suffix(context))
    }

    pub(crate) fn prepare_context_parts(
        &self,
        previous_word: &str,
        last_word: &str,
    ) -> PreparedOctagramContext {
        let context_suffix = CompactUnicodeKey::suffix_parts(previous_word, last_word);
        self.prepare_context_suffix(context_suffix)
    }

    fn prepare_context_suffix(&self, context_suffix: CompactUnicodeKey) -> PreparedOctagramContext {
        let context_query = context_suffix.encode();
        let context_query_bytes = context_query.as_slice();
        let context_length = context_suffix.len();
        let mut suffixes = [PreparedContextSuffix::EMPTY; MAX_CONTEXT_CHARS];
        let mut context_start = 0;
        for (start_index, &context_end) in context_query
            .character_ends
            .iter()
            .take(context_length)
            .enumerate()
        {
            suffixes[start_index] = PreparedContextSuffix {
                query_node: self.query_node_after_prefix(&context_query_bytes[context_start..]),
                suffix_length: context_length - start_index,
                is_full_context: start_index == 0,
            };
            context_start = usize::from(context_end);
        }
        PreparedOctagramContext {
            model_identity: std::ptr::from_ref(self) as usize,
            context_suffix,
            suffixes,
            suffix_count: context_length as u8,
        }
    }

    #[cfg(test)]
    pub(crate) fn score_prepared(
        &self,
        context: &PreparedOctagramContext,
        word: &str,
        is_rear: bool,
    ) -> f64 {
        let prepared_word = self.prepare_word(word);
        self.score_prepared_word(context, &prepared_word, is_rear)
    }

    pub(crate) fn prepare_word(&self, word: &str) -> PreparedOctagramWord {
        let (prefix, prefix_covers_word) = CompactUnicodeKey::from_prefix(word);
        let encoded_prefix = prefix.encode();
        let model_identity = std::ptr::from_ref(self) as usize;
        PreparedOctagramWord {
            prefix,
            encoded_prefix,
            prefix_covers_word,
            model_identity,
            rear_value: OnceLock::new(),
        }
    }

    pub(crate) fn score_prepared_word(
        &self,
        context: &PreparedOctagramContext,
        word: &PreparedOctagramWord,
        is_rear: bool,
    ) -> f64 {
        if context.context_suffix.is_empty() {
            return self.parameters.octagram.non_collocation_penalty;
        }
        let word_query = word.encoded_prefix.as_slice();
        let mut result = self.parameters.octagram.non_collocation_penalty;
        for suffix in context
            .suffixes
            .iter()
            .take(usize::from(context.suffix_count))
        {
            let Some(query_node) = suffix.query_node else {
                continue;
            };
            self.for_each_common_prefix_search_from_node(
                query_node,
                word_query,
                DARTS_MAX_RESULTS,
                |value, matched_bytes| {
                    let Some(matched_length) = word.encoded_prefix.unicode_length_at(matched_bytes)
                    else {
                        return;
                    };
                    let matches_whole_query =
                        suffix.is_full_context && matched_bytes == word_query.len();
                    let penalty = if suffix.suffix_length.saturating_add(matched_length)
                        >= self.parameters.octagram.collocation_min_length
                        || matches_whole_query
                    {
                        self.parameters.octagram.collocation_penalty
                    } else {
                        self.parameters.octagram.weak_collocation_penalty
                    };
                    result = result.max(value as f64 / STORED_VALUE_SCALE + penalty);
                },
            );
        }

        if is_rear && word.prefix_covers_word {
            let rear_value = if word.model_identity == std::ptr::from_ref(self) as usize {
                *word.rear_value.get_or_init(|| self.rear_value(word_query))
            } else {
                self.rear_value(word_query)
            };
            if let Some(value) = rear_value {
                result = result
                    .max(value as f64 / STORED_VALUE_SCALE + self.parameters.octagram.rear_penalty);
            }
        }
        result
    }

    fn rear_value(&self, word_query: &[u8]) -> Option<u32> {
        let mut rear_value = None;
        self.for_each_common_prefix_search(word_query, b"$", 1, |value, _| {
            rear_value = Some(value);
        });
        rear_value
    }

    fn unit(&self, index: u32) -> Option<u32> {
        let index = index as usize;
        if index >= self.array_units {
            return None;
        }
        // `parse_metadata` validates that `array_offset + array_units * size`
        // fits the mapping. The bounds check above therefore makes these
        // index calculations safe for every model opened by this type.
        let start = self.array_offset + index * DARTS_UNIT_SIZE;
        let end = start + DARTS_UNIT_SIZE;
        let raw: [u8; DARTS_UNIT_SIZE] = self.mapping.get(start..end)?.try_into().ok()?;
        Some(u32::from_le_bytes(raw))
    }

    fn for_each_common_prefix_search(
        &self,
        prefix: &[u8],
        query: &[u8],
        max_results: usize,
        visit: impl FnMut(u32, usize),
    ) {
        let mut node = 0u32;
        for &byte in prefix {
            let Some(unit) = self.unit(node) else {
                return;
            };
            let next = node ^ darts_offset(unit) ^ u32::from(byte);
            let Some(next_unit) = self.unit(next) else {
                return;
            };
            if darts_label(next_unit) != u32::from(byte) {
                return;
            }
            node = next;
        }

        let Some(unit) = self.unit(node) else {
            return;
        };
        node ^= darts_offset(unit);
        self.for_each_common_prefix_search_from_node(node, query, max_results, visit);
    }

    fn for_each_common_prefix_search_from_node(
        &self,
        mut node: u32,
        query: &[u8],
        max_results: usize,
        mut visit: impl FnMut(u32, usize),
    ) {
        let mut result_count = 0;
        for (index, &byte) in query.iter().enumerate() {
            let target = node ^ u32::from(byte);
            let Some(unit) = self.unit(target) else {
                return;
            };
            if darts_label(unit) != u32::from(byte) {
                return;
            }
            node = target ^ darts_offset(unit);
            if darts_has_leaf(unit) {
                if let Some(leaf) = self.unit(node) {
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

    fn query_node_after_prefix(&self, prefix: &[u8]) -> Option<u32> {
        let mut node = 0u32;
        for &byte in prefix {
            let unit = self.unit(node)?;
            let next = node ^ darts_offset(unit) ^ u32::from(byte);
            let next_unit = self.unit(next)?;
            if darts_label(next_unit) != u32::from(byte) {
                return None;
            }
            node = next;
        }

        let unit = self.unit(node)?;
        Some(node ^ darts_offset(unit))
    }
}

/// Validates an Octagram grammar file without retaining its mapping.
pub fn validate_octagram_file(path: impl AsRef<Path>) -> Result<(), YivacyError> {
    OctagramModel::open(path).map(|_| ())
}

fn parse_metadata(bytes: &[u8]) -> Result<(usize, usize), YivacyError> {
    if bytes.len() < METADATA_SIZE {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }

    let format_field = bytes
        .get(..FORMAT_FIELD_SIZE)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    let nul = format_field
        .iter()
        .position(|byte| *byte == 0)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    let format = &format_field[..nul];
    if format != FORMAT {
        return Err(YivacyError::new(ErrorCode::UnsupportedPack));
    }
    if format_field[nul + 1..].iter().any(|byte| *byte != 0) {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }

    let array_units = read_u32(bytes, ARRAY_SIZE_OFFSET)? as usize;
    if array_units == 0 {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let relative_offset = i32::from_le_bytes(
        bytes
            .get(ARRAY_POINTER_OFFSET..ARRAY_POINTER_OFFSET + 4)
            .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?
            .try_into()
            .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?,
    );
    if relative_offset == 0 {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let target = i64::try_from(ARRAY_POINTER_OFFSET)
        .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?
        .checked_add(i64::from(relative_offset))
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    let array_offset =
        usize::try_from(target).map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
    let array_bytes = array_units
        .checked_mul(DARTS_UNIT_SIZE)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    let array_end = array_offset
        .checked_add(array_bytes)
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    if array_offset < METADATA_SIZE
        || array_offset % DARTS_UNIT_SIZE != 0
        || array_end > bytes.len()
    {
        return Err(YivacyError::new(ErrorCode::CorruptPack));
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
        return Err(YivacyError::new(ErrorCode::CorruptPack));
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
        return Err(YivacyError::new(ErrorCode::CorruptPack));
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
        return Err(YivacyError::new(ErrorCode::CorruptPack));
    }
    let start = array_offset
        .checked_add(
            index
                .checked_mul(DARTS_UNIT_SIZE)
                .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?,
        )
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?;
    read_u32(bytes, start)
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, YivacyError> {
    let value: [u8; 4] = bytes
        .get(
            offset
                ..offset
                    .checked_add(4)
                    .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?,
        )
        .ok_or_else(|| YivacyError::new(ErrorCode::CorruptPack))?
        .try_into()
        .map_err(|_| YivacyError::new(ErrorCode::CorruptPack))?;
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

#[cfg(test)]
fn encoded_unicode_length(encoded: &[u8]) -> Option<usize> {
    let mut position = 0;
    let mut length = 0;
    while position < encoded.len() {
        let character_bytes = encoded_character_bytes(*encoded.get(position)?);
        position = position.checked_add(character_bytes)?;
        if position > encoded.len() {
            return None;
        }
        length += 1;
    }
    Some(length)
}

#[cfg(test)]
fn encoded_character_bytes(first: u8) -> usize {
    if first & 0x80 == 0 {
        1
    } else if first & 0xf0 == 0xe0 {
        usize::from(first & 0x0f) + 1
    } else {
        2
    }
}

#[cfg(test)]
pub(super) fn encode_unicode(text: &str) -> Vec<u8> {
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
