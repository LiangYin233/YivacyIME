//! Full-Pinyin parsing, segmentation, and correction primitives.

mod correction;
mod graph;
mod rules;

use std::collections::{BTreeMap, HashSet};
use std::sync::LazyLock;
use yivacy_rules::{PinyinParameters, PINYIN_RULES};

pub use graph::{PinyinGraph, PinyinGraphEdge, PinyinGraphMatch};
pub use rules::{default_spelling_rules, SpellingRules};

/// Maximum number of letters in one built-in pinyin syllable.
pub const MAX_PINYIN_SYLLABLE_LENGTH: usize = PINYIN_RULES.max_syllable_length;

/// Input code length cap, in Unicode scalar values.
pub const MAX_CODE_LENGTH: usize = PinyinParameters::DEFAULT_MAX_CODE_LENGTH;

pub(crate) static PINYIN_SYLLABLES: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| PINYIN_RULES.syllables.iter().copied().collect());

pub(crate) static PINYIN_STRICT_PREFIXES: LazyLock<BTreeMap<String, Vec<String>>> =
    LazyLock::new(|| {
        let mut prefixes = BTreeMap::<String, Vec<String>>::new();
        for syllable in PINYIN_RULES.syllables.iter().copied() {
            for length in 1..syllable.len() {
                prefixes
                    .entry(syllable[..length].to_owned())
                    .or_default()
                    .push(syllable.to_owned());
            }
        }
        for targets in prefixes.values_mut() {
            targets.sort();
            targets.dedup();
        }
        prefixes
    });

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

/// Splits one normalized full-Pinyin code into its longest valid syllable path.
pub fn split_pinyin(code: &str) -> Option<Vec<String>> {
    if code.is_empty() || !code.chars().all(|ch| ch.is_ascii_lowercase()) {
        return None;
    }
    let mut memo = vec![None; code.len() + 1];
    split_from(code, 0, &mut memo)
}

fn split_from(
    code: &str,
    offset: usize,
    memo: &mut [Option<Option<Vec<String>>>],
) -> Option<Vec<String>> {
    if offset == code.len() {
        return Some(Vec::new());
    }
    if let Some(result) = &memo[offset] {
        return result.clone();
    }
    let mut best = None;
    let max_end = (offset + MAX_PINYIN_SYLLABLE_LENGTH).min(code.len());
    for end in (offset + 1..=max_end).rev() {
        let syllable = &code[offset..end];
        if !PINYIN_SYLLABLES.contains(syllable) {
            continue;
        }
        let Some(mut rest) = split_from(code, end, memo) else {
            continue;
        };
        let mut result = vec![syllable.to_owned()];
        result.append(&mut rest);
        best = Some(result);
        break;
    }
    memo[offset] = Some(best.clone());
    best
}

/// Returns whether one normalized full-Pinyin code can split into valid syllables.
pub fn can_split_pinyin(code: &str) -> bool {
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
            if PINYIN_SYLLABLES.contains(&code[start..end]) {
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
    rewrite_pinyin_aliases(code)
}

/// Normalizes one spelling token, applying u/v aliases only when they yield a
/// valid canonical full-Pinyin syllable.
#[must_use]
pub fn canonicalize_syllable(token: &str) -> String {
    let stripped = strip_code_separators(token);
    let rewritten = rewrite_pinyin_aliases(&stripped);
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
/// The path whose syllable count matches the text length is preferred.
pub fn infer_reading(text: &str, code: &str) -> Option<Vec<String>> {
    if is_pinyin_syllable(code) {
        return Some(vec![code.to_owned()]);
    }
    let paths = split_pinyin_paths(code);
    paths
        .iter()
        .find(|path| path.len() == text.chars().count())
        .cloned()
        .or_else(|| paths.into_iter().next())
}

fn rewrite_pinyin_aliases(code: &str) -> String {
    if !PINYIN_RULES
        .uv_aliases
        .iter()
        .any(|rule| code.contains(rule.typed_vowel))
    {
        return code.to_owned();
    }
    let chars: Vec<char> = code.chars().collect();
    let mut rewritten = String::with_capacity(code.len());
    let mut index = 0;
    while index < chars.len() {
        let initial = chars[index];
        let next = chars.get(index + 1).copied();

        let matching_rule = PINYIN_RULES.uv_aliases.iter().find(|rule| {
            let suffix_length = rule.final_suffix.chars().count();
            let suffix_end = index + 2 + suffix_length;
            rule.initials.contains(initial)
                && next == Some(rule.typed_vowel)
                && chars
                    .get(index + 2..suffix_end)
                    .is_some_and(|suffix| suffix.iter().copied().eq(rule.final_suffix.chars()))
        });
        if let Some(rule) = matching_rule {
            rewritten.push(initial);
            rewritten.push(rule.canonical_vowel);
            let suffix_length = rule.final_suffix.chars().count();
            rewritten.extend(chars[index + 2..index + 2 + suffix_length].iter());
            index += 2 + suffix_length;
            continue;
        }

        rewritten.push(initial);
        index += 1;
    }
    rewritten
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

/// Returns whether the input has a complete path containing multiple syllables.
pub fn has_multi_syllable_path(code: &str) -> bool {
    !code.is_empty() && PinyinGraph::new(code, 0).has_multi_syllable_path()
}

#[cfg(test)]
mod tests;
