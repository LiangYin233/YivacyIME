//! Full-Pinyin parsing, segmentation, and correction primitives.

mod correction;
mod graph;
mod rules;
mod trie;

use pinyin::ToPinyinMulti;
use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;
use yivacy_rules::{PINYIN_RULES, PinyinParameters};

pub use graph::{PinyinGraph, PinyinGraphEdge, PinyinGraphMatch, TrieSearchScratch};
pub use rules::{SpellingRules, default_spelling_rules};
pub use trie::{ReadingTrie, SyllableTrie};

/// Shared Q16 spelling penalties used across pinyin graph matching, dictionary search, and decoding.
pub mod scoring_penalties {
    pub const AMBIGUOUS_SEAM_PENALTY_Q16: i32 = 2_048;
    pub const CORRECTION_EDIT_PENALTY_Q16: i32 = 34_087;
    pub const PARTIAL_PREFIX_PENALTY_Q16: i32 = 1 << 12;
    pub const SPELLING_ABBREVIATION_PENALTY_Q16: i32 = 2_048;
    pub const SPELLING_OMISSION_PENALTY_Q16: i32 = 1 << 12;
}

/// Maximum number of letters in one built-in pinyin syllable.
pub const MAX_PINYIN_SYLLABLE_LENGTH: usize = PINYIN_RULES.max_syllable_length;

/// Input code length cap, in Unicode scalar values.
pub const MAX_CODE_LENGTH: usize = PinyinParameters::DEFAULT_MAX_CODE_LENGTH;

/// Hard cap on the correction edits applied to one whole sentence.
pub const MAX_SENTENCE_CORRECTION_EDITS: u8 = PinyinParameters::MAX_SENTENCE_CORRECTION_EDITS;

pub(crate) static PINYIN_SYLLABLES: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| PINYIN_RULES.syllables.iter().copied().collect());

pub(crate) static PINYIN_STRICT_PREFIXES: LazyLock<BTreeMap<&'static str, Vec<&'static str>>> =
    LazyLock::new(|| {
        let mut prefixes = BTreeMap::<&'static str, Vec<&'static str>>::new();
        for syllable in PINYIN_RULES.syllables.iter().copied() {
            for length in 1..syllable.len() {
                prefixes
                    .entry(&syllable[..length])
                    .or_default()
                    .push(syllable);
            }
        }
        for targets in prefixes.values_mut() {
            targets.sort_unstable();
            targets.dedup();
        }
        prefixes
    });

#[inline]
pub(crate) fn intern_syllable(syllable: &str) -> Option<&'static str> {
    PINYIN_SYLLABLES.get(syllable).copied()
}

/// Returns whether a complete dictionary spelling is erased from pinyin lookup.
#[doc(hidden)]
pub fn is_erased_spelling(spelling: &str) -> bool {
    PINYIN_RULES.erased_spellings.contains(&spelling)
}

/// Returns whether `syllable` is one complete canonical full-Pinyin syllable.
pub fn is_pinyin_syllable(syllable: &str) -> bool {
    PINYIN_SYLLABLES.contains(syllable)
}

/// Normalizes ASCII letters while leaving fallback text unchanged.
pub fn normalize_code_char(ch: char) -> char {
    if ch.is_ascii_alphabetic() {
        ch.to_ascii_lowercase()
    } else {
        ch
    }
}

/// Returns whether one normalized full-Pinyin code can split into valid syllables.
pub fn can_split_pinyin(code: &str) -> bool {
    can_split(code, false)
}

fn can_split_with_terminal_prefix(code: &str) -> bool {
    can_split(code, true)
}

fn can_split(code: &str, allow_terminal_prefix: bool) -> bool {
    if code.is_empty() || !code.bytes().all(|byte| byte.is_ascii_lowercase()) {
        return false;
    }
    let mut reachable = vec![false; code.len() + 1];
    reachable[0] = true;
    for start in 0..code.len() {
        if !reachable[start] {
            continue;
        }
        let max_end = (start + MAX_PINYIN_SYLLABLE_LENGTH).min(code.len());
        for end in start + 1..=max_end {
            let syllable = &code[start..end];
            if PINYIN_SYLLABLES.contains(syllable)
                || (allow_terminal_prefix
                    && end == code.len()
                    && PINYIN_STRICT_PREFIXES.contains_key(syllable))
            {
                reachable[end] = true;
            }
        }
    }
    reachable[code.len()]
}

/// Enumerates bounded valid syllable paths for an unseparated dictionary code.
///
/// The longest-syllable path is considered first. Ambiguous offsets retain up to
/// 256 distinct prefixes so abbreviation lookup can index common alternate splits
/// without allowing highly ambiguous codes to grow the index without bound.
#[doc(hidden)]
pub fn split_pinyin_paths(code: &str) -> Vec<Vec<String>> {
    if code.is_empty()
        || code.len() > MAX_CODE_LENGTH
        || !code.bytes().all(|byte| byte.is_ascii_lowercase())
    {
        return Vec::new();
    }

    let mut paths_by_offset = vec![Vec::<Vec<String>>::new(); code.len() + 1];
    paths_by_offset[0].push(Vec::new());
    for offset in 0..code.len() {
        if paths_by_offset[offset].is_empty() {
            continue;
        }
        let paths = std::mem::take(&mut paths_by_offset[offset]);
        let max_end = (offset + MAX_PINYIN_SYLLABLE_LENGTH).min(code.len());
        for end in (offset + 1..=max_end).rev() {
            let syllable = &code[offset..end];
            if !PINYIN_SYLLABLES.contains(syllable) {
                continue;
            }
            for path in &paths {
                if paths_by_offset[end].len() >= PINYIN_RULES.max_split_paths_per_offset {
                    break;
                }
                let mut next = path.clone();
                next.push(syllable.to_owned());
                paths_by_offset[end].push(next);
            }
        }
    }
    std::mem::take(&mut paths_by_offset[code.len()])
}

/// Normalizes supported input spellings to the dictionary's canonical codes.
/// The supported u/v aliases are normalized within each syllable, without
/// crossing explicit apostrophe boundaries.
pub fn canonicalize_code(code: &str) -> String {
    rewrite_pinyin_aliases(code, false)
}

/// Normalizes a live query, allowing an unfinished final syllable.
pub fn canonicalize_query_code(code: &str) -> String {
    rewrite_pinyin_aliases(code, true)
}

/// Normalizes one spelling token, applying u/v aliases only when they yield a
/// valid canonical full-Pinyin syllable.
#[must_use]
pub fn canonicalize_syllable(token: &str) -> String {
    let stripped = strip_code_separators(token);
    let rewritten = canonicalize_code(&stripped);
    if rewritten != stripped && is_pinyin_syllable(&rewritten) {
        rewritten
    } else {
        stripped
    }
}

/// Removes whitespace and apostrophe boundaries and lowercases ASCII letters.
pub fn strip_code_separators(code: &str) -> String {
    code.chars()
        .filter(|ch| !ch.is_whitespace() && *ch != '\'')
        .map(normalize_code_char)
        .collect()
}

/// Flattens a source spelling into the dictionary's canonical code.
pub fn flatten_code(code: &str) -> String {
    canonicalize_code(&strip_code_separators(code))
}

/// Infers one deterministic reading for an unseparated source code.
///
/// A path whose syllable count matches the text length and whose syllables
/// match the per-character polyphone table is preferred. This distinguishes
/// `西安` (`xi` + `an`) from the single syllable `xian`.
pub fn infer_reading(text: &str, code: &str) -> Option<Vec<String>> {
    let char_count = text.chars().count();
    let paths = split_pinyin_paths(code);
    if char_count > 1
        && let Some(path) = paths
            .iter()
            .find(|path| path.len() == char_count && matches_char_readings(text, path))
            .or_else(|| paths.iter().find(|path| path.len() == char_count))
    {
        return Some(path.clone());
    }
    paths.into_iter().next()
}

fn matches_char_readings(text: &str, path: &[String]) -> bool {
    let chars: Vec<char> = text.chars().collect();
    chars.len() == path.len()
        && chars.iter().zip(path).all(|(&ch, syllable)| {
            ch.to_pinyin_multi().is_some_and(|multi| {
                multi.into_iter().any(|reading| {
                    let plain = reading.plain().replace('ü', "v");
                    plain == *syllable
                })
            })
        })
}

fn rewrite_pinyin_aliases(code: &str, query: bool) -> String {
    if !code.contains(['u', 'v']) {
        return code.to_owned();
    }
    let mut output = String::with_capacity(code.len());
    let mut segments = code.split('\'').enumerate().peekable();
    while let Some((seg_idx, segment)) = segments.next() {
        if seg_idx > 0 {
            output.push('\'');
        }
        let start = output.len();
        let allow_partial = query && segments.peek().is_none();
        rewrite_segment_aliases(segment, &mut output, allow_partial);
        if query && &output[start..] != segment && !can_split(&output[start..], allow_partial) {
            output.truncate(start);
            output.push_str(segment);
        }
    }
    output
}

fn rewrite_segment_aliases(segment: &str, out: &mut String, allow_partial: bool) {
    // First apply `jqxy + v -> u`, which never crosses a syllable boundary because
    // `v` is never a Pinyin initial.
    let mut chars: Vec<char> = segment.chars().collect();
    for i in 0..chars.len().saturating_sub(1) {
        if matches!(chars[i], 'j' | 'q' | 'x' | 'y') && chars[i + 1] == 'v' {
            chars[i + 1] = 'u';
        }
    }
    let normalized: String = chars.into_iter().collect();
    if !normalized.is_ascii() || (!normalized.contains("lue") && !normalized.contains("nue")) {
        out.push_str(&normalized);
        return;
    }
    // Apply `l/n + ue -> ve` only at valid syllable boundaries so `luer` (`lu` + `er`)
    // and `nuer` (`nu` + `er`) stay intact while `lue`, `luehao`, and `lueshi` become `lve*`.
    let mut bytes = normalized.into_bytes();
    let mut index = 0usize;
    while index + 3 <= bytes.len() {
        let is_ln_ue = matches!(bytes[index], b'l' | b'n')
            && bytes[index + 1] == b'u'
            && bytes[index + 2] == b'e';
        if is_ln_ue {
            let prefix_ok =
                index == 0 || can_split_pinyin(std::str::from_utf8(&bytes[..index]).unwrap_or(""));
            if prefix_ok {
                let after_ue = std::str::from_utf8(&bytes[index + 3..]).unwrap_or("");
                let from_e = std::str::from_utf8(&bytes[index + 2..]).unwrap_or("");
                let starts_new_syllable = after_ue.is_empty()
                    || can_split_pinyin(after_ue)
                    || (allow_partial
                        && !can_split_pinyin(from_e)
                        && can_split_with_terminal_prefix(after_ue))
                    || !can_split_with_terminal_prefix(from_e);
                if starts_new_syllable {
                    bytes[index + 1] = b'v';
                    index += 3;
                    continue;
                }
            }
        }
        index += 1;
    }
    out.push_str(std::str::from_utf8(&bytes).expect("ASCII alias rewrite preserves UTF-8"));
}

/// Returns whether a valid full syllable has exactly one written vowel final.
pub fn is_single_vowel_syllable(syllable: &str) -> bool {
    if !PINYIN_SYLLABLES.contains(syllable) {
        return false;
    }
    let final_part = PINYIN_RULES
        .initials
        .iter()
        .find_map(|initial| syllable.strip_prefix(initial))
        .unwrap_or(syllable);
    PINYIN_RULES.single_vowel_finals.contains(&final_part)
}

#[cfg(test)]
mod tests;
