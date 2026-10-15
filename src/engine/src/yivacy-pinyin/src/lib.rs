//! Full-Pinyin parsing, segmentation, and correction primitives.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::LazyLock;

use yivacy_rules::{
    pinyin::{AbbreviationRule, UvAliasRule},
    ENGINE_RULES,
};

/// Maximum number of letters in one built-in pinyin syllable.
pub const MAX_PINYIN_SYLLABLE_LENGTH: usize = ENGINE_RULES.pinyin.max_syllable_length;

/// Returns whether a complete dictionary spelling is erased from pinyin lookup.
#[doc(hidden)]
pub fn is_erased_spelling(spelling: &str) -> bool {
    ENGINE_RULES.pinyin.erased_spellings.contains(&spelling)
}

/// One legal syllable or apostrophe-boundary edge in a pinyin input graph.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinyinGraphEdge {
    /// Inclusive input offset in Unicode scalar values.
    pub start: usize,
    /// Exclusive input offset in Unicode scalar values.
    pub end: usize,
    /// Canonical dictionary spelling; `None` marks a hard apostrophe boundary.
    pub syllable: Option<String>,
    /// Number of spelling corrections used to produce this syllable.
    pub correction_edits: u8,
}

/// All legal bounded pinyin paths through one input string.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PinyinGraph {
    input_len: usize,
    edges_by_start: Vec<Vec<PinyinGraphEdge>>,
}

impl PinyinGraph {
    /// Builds every legal syllable path, preserving apostrophes as hard boundaries.
    pub fn new(code: &str, max_correction_edits: u8) -> Self {
        let chars: Vec<char> = code.chars().collect();
        let mut edges_by_start = vec![Vec::new(); chars.len() + 1];
        if max_correction_edits > ENGINE_RULES.pinyin.max_correction_edits {
            return Self {
                input_len: chars.len(),
                edges_by_start,
            };
        }

        for start in 0..chars.len() {
            if chars[start] == ENGINE_RULES.pinyin.syllable_separator {
                edges_by_start[start].push(PinyinGraphEdge {
                    start,
                    end: start + 1,
                    syllable: None,
                    correction_edits: 0,
                });
                continue;
            }
            if !chars[start].is_ascii_lowercase() {
                continue;
            }
            let mut end = start;
            let mut typed = String::new();
            while end < chars.len()
                && chars[end].is_ascii_lowercase()
                && end - start < ENGINE_RULES.pinyin.max_syllable_length
            {
                typed.push(chars[end]);
                end += 1;
                let variants = build_syllable_variants(&typed, max_correction_edits);
                for (syllable, correction_edits) in variants {
                    let syllable = canonicalize_code(&syllable);
                    if PINYIN_SYLLABLES.contains(syllable.as_str()) {
                        edges_by_start[start].push(PinyinGraphEdge {
                            start,
                            end,
                            syllable: Some(syllable),
                            correction_edits,
                        });
                    }
                }
            }
        }
        for edges in &mut edges_by_start {
            edges.sort_by(|left, right| {
                left.end
                    .cmp(&right.end)
                    .then_with(|| left.correction_edits.cmp(&right.correction_edits))
                    .then_with(|| left.syllable.cmp(&right.syllable))
            });
            edges.dedup();
        }
        Self {
            input_len: chars.len(),
            edges_by_start,
        }
    }

    /// Input length in Unicode scalar offsets.
    pub fn input_len(&self) -> usize {
        self.input_len
    }

    /// Outgoing syllable and boundary edges from one input position.
    pub fn edges_from(&self, position: usize) -> &[PinyinGraphEdge] {
        self.edges_by_start
            .get(position)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }
}

fn build_syllable_variants(typed: &str, max_edits: u8) -> Vec<(String, u8)> {
    let mut best_edits = BTreeMap::from([(typed.to_owned(), 0)]);
    let mut pending = VecDeque::from([(typed.to_owned(), 0)]);

    while let Some((spelling, edits)) = pending.pop_front() {
        if best_edits.get(&spelling).is_some_and(|best| *best < edits) || edits >= max_edits {
            continue;
        }

        let bytes = spelling.as_bytes();
        for position in 0..bytes.len() {
            let (neighbors, neighbor_count) = qwerty_row_neighbors(bytes[position]);
            for neighbor in neighbors.into_iter().take(neighbor_count) {
                let mut candidate = bytes.to_vec();
                candidate[position] = neighbor;
                let candidate = String::from_utf8(candidate)
                    .expect("keyboard substitutions preserve ASCII pinyin");
                enqueue_spelling_variant(candidate, edits + 1, &mut best_edits, &mut pending);
            }
        }

        let mut derived = Vec::new();
        derive_rime_spelling_corrections(&spelling, &mut derived);
        for candidate in derived {
            enqueue_spelling_variant(candidate, edits + 1, &mut best_edits, &mut pending);
        }
    }

    best_edits.into_iter().collect()
}

fn enqueue_spelling_variant(
    spelling: String,
    edits: u8,
    best_edits: &mut BTreeMap<String, u8>,
    pending: &mut VecDeque<(String, u8)>,
) {
    if best_edits.get(&spelling).is_some_and(|best| *best <= edits) {
        return;
    }
    best_edits.insert(spelling.clone(), edits);
    pending.push_back((spelling, edits));
}

fn derive_rime_spelling_corrections(spelling: &str, output: &mut Vec<String>) {
    let initial = pinyin_initial(spelling);
    let body = &spelling[initial.len()..];
    for rule in ENGINE_RULES.pinyin.final_spelling_derivations {
        if !rule.initials.contains(&initial) {
            continue;
        }
        for misspelling in rule.misspellings {
            if body == *misspelling {
                output.push(format!("{initial}{}", rule.canonical_suffix));
            }
        }
    }

    for rule in ENGINE_RULES.pinyin.initial_spelling_derivations {
        let Some(final_part) = spelling.strip_prefix(rule.typed_initial) else {
            continue;
        };
        if rule.finals.contains(&final_part) {
            output.push(format!("{}{final_part}", rule.canonical_initial));
        }
    }

    for rule in ENGINE_RULES.pinyin.missing_vowel_derivations {
        if initial.len() != 1 || !rule.initials.contains(initial) || body != rule.misspelled_final {
            continue;
        }
        output.extend(
            rule.canonical_finals
                .iter()
                .map(|final_part| format!("{initial}{final_part}")),
        );
    }
}

fn pinyin_initial(spelling: &str) -> &'static str {
    ENGINE_RULES
        .pinyin
        .initials
        .iter()
        .copied()
        .find(|initial| spelling.starts_with(initial))
        .unwrap_or("")
}

fn qwerty_row_neighbors(byte: u8) -> ([u8; 2], usize) {
    for row in ENGINE_RULES.pinyin.keyboard_rows {
        if let Some(index) = row.iter().position(|key| *key == byte) {
            let left = index.checked_sub(1).map(|neighbor| row[neighbor]);
            let right = row.get(index + 1).copied();
            let mut neighbors = [0; 2];
            let mut count = 0;
            if let Some(left) = left {
                neighbors[count] = left;
                count += 1;
            }
            if let Some(right) = right {
                neighbors[count] = right;
                count += 1;
            }
            return (neighbors, count);
        }
    }
    ([0; 2], 0)
}

/// Input code length cap, in Unicode scalar values.
pub const MAX_CODE_LENGTH: usize = ENGINE_RULES.pinyin.max_code_length;

/// Normalizes ASCII letters while leaving fallback text unchanged.
pub fn normalize_code_char(ch: char) -> char {
    if ch.is_ascii_alphabetic() {
        ch.to_ascii_lowercase()
    } else {
        ch
    }
}

/// Returns whether a scalar belongs to full-Pinyin input.
pub fn contains_code_char(ch: char) -> bool {
    let ch = normalize_code_char(ch);
    ch.is_ascii_lowercase() || ch == ENGINE_RULES.pinyin.syllable_separator
}

/// Splits one normalized full-Pinyin code into its longest valid syllable path.
pub fn split_pinyin(code: &str) -> Option<Vec<String>> {
    if code.is_empty() || !code.chars().all(|ch| ch.is_ascii_lowercase()) {
        return None;
    }
    let mut memo = vec![None; code.len() + 1];
    split_from(code, 0, &mut memo)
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
        let max_end = (offset + ENGINE_RULES.pinyin.max_syllable_length).min(code.len());
        for end in (offset + 1..=max_end).rev() {
            let syllable = &code[offset..end];
            if !PINYIN_SYLLABLES.contains(syllable) {
                continue;
            }
            for path in &paths {
                if paths_by_offset[end].len() >= ENGINE_RULES.pinyin.max_split_paths_per_offset {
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

/// Normalizes supported legacy spellings to the dictionary's canonical codes.
/// The supported u/v aliases are normalized within each syllable, without
/// crossing explicit apostrophe boundaries.
pub fn canonicalize_code(code: &str) -> String {
    rewrite_pinyin_aliases(code, false).0
}

/// Returns the alternate u/v spelling for a code that uses a supported alias.
pub fn legacy_alias_code(code: &str) -> Option<String> {
    let (legacy, changed) = rewrite_pinyin_aliases(code, true);
    changed.then_some(legacy)
}

fn rewrite_pinyin_aliases(code: &str, to_alias: bool) -> (String, bool) {
    let chars: Vec<char> = code.chars().collect();
    let mut rewritten = String::with_capacity(code.len());
    let mut changed = false;
    let mut index = 0;
    while index < chars.len() {
        let initial = chars[index];
        let next = chars.get(index + 1).copied();

        let matching_rule = ENGINE_RULES.pinyin.uv_aliases.iter().find(|rule| {
            let (source_vowel, _) = alias_vowels(rule, to_alias);
            let suffix_length = rule.final_suffix.chars().count();
            let suffix_end = index + 2 + suffix_length;
            rule.initials.contains(initial)
                && next == Some(source_vowel)
                && chars
                    .get(index + 2..suffix_end)
                    .is_some_and(|suffix| suffix.iter().copied().eq(rule.final_suffix.chars()))
        });
        if let (Some(current), Some(rule)) = (next, matching_rule) {
            let (_, replacement) = alias_vowels(rule, to_alias);
            rewritten.push(initial);
            rewritten.push(replacement);
            let suffix_length = rule.final_suffix.chars().count();
            rewritten.extend(chars[index + 2..index + 2 + suffix_length].iter());
            changed |= current != replacement;
            index += 2 + suffix_length;
            continue;
        }

        rewritten.push(initial);
        index += 1;
    }
    (rewritten, changed)
}

fn alias_vowels(rule: &UvAliasRule, to_alias: bool) -> (char, char) {
    if to_alias {
        (rule.canonical_vowel, rule.legacy_vowel)
    } else {
        (rule.legacy_vowel, rule.canonical_vowel)
    }
}

/// Returns whether a valid full syllable has exactly one written vowel final.
pub fn is_single_vowel_syllable(syllable: &str) -> bool {
    if !PINYIN_SYLLABLES.contains(syllable) {
        return false;
    }
    let final_part = ENGINE_RULES
        .pinyin
        .single_vowel_initials
        .iter()
        .find_map(|initial| syllable.strip_prefix(initial))
        .unwrap_or(syllable);
    ENGINE_RULES
        .pinyin
        .single_vowel_finals
        .contains(&final_part)
}

/// Returns whether the input has a complete path containing multiple syllables.
pub fn has_multi_syllable_path(code: &str) -> bool {
    if code.is_empty() {
        return false;
    }
    let graph = PinyinGraph::new(code, 0);
    let mut reachable = vec![[false; 3]; graph.input_len() + 1];
    reachable[0][0] = true;
    for position in 0..graph.input_len() {
        for edge in graph.edges_from(position) {
            let increment = usize::from(edge.syllable.is_some());
            for syllable_count in 0..3 {
                if reachable[position][syllable_count] {
                    let next_count = (syllable_count + increment).min(2);
                    reachable[edge.end][next_count] = true;
                }
            }
        }
    }
    reachable[graph.input_len()][2]
}

/// Returns bounded abbreviation forms: initials and initial-plus-tail hybrids.
pub fn abbreviation_forms(code: &str) -> Vec<String> {
    let mut forms = Vec::new();
    for syllables in split_pinyin_paths(code) {
        if syllables.len() < ENGINE_RULES.pinyin.min_abbreviation_syllables
            || syllables.len() > ENGINE_RULES.pinyin.max_abbreviation_syllables
        {
            continue;
        }
        for split in 1..=syllables.len() {
            let mut prefixes = vec![String::new()];
            for syllable in syllables.iter().take(split) {
                let initials = abbreviation_initials(syllable);
                let initials = if initials.is_empty() {
                    vec![syllable.as_str()]
                } else {
                    initials
                };
                let mut next_prefixes = Vec::with_capacity(prefixes.len() * initials.len());
                for prefix in &prefixes {
                    for initial in &initials {
                        let mut next = prefix.clone();
                        next.push_str(initial);
                        next_prefixes.push(next);
                    }
                }
                prefixes = next_prefixes;
            }
            let suffix = syllables[split..].concat();
            for mut form in prefixes {
                form.push_str(&suffix);
                if !forms.contains(&form) {
                    forms.push(form);
                }
            }
        }
    }
    forms
}

fn abbreviation_initials(syllable: &str) -> Vec<&str> {
    if !syllable.is_ascii() {
        return Vec::new();
    }
    let mut initials = Vec::new();
    for rule in ENGINE_RULES.pinyin.abbreviations {
        match rule {
            AbbreviationRule::FirstLetter if syllable.len() > 1 => {
                initials.push(&syllable[..1]);
            }
            AbbreviationRule::InitialPrefixes(prefixes) => {
                initials.extend(prefixes.iter().copied().filter(|prefix| {
                    syllable.len() > prefix.len() && syllable.starts_with(prefix)
                }));
            }
            _ => {}
        }
    }
    initials
}

/// Visits input-prefix lengths accepted by the built-in abbreviation rules for one syllable.
#[doc(hidden)]
pub fn for_each_abbreviation_prefix(syllable: &str, mut visit: impl FnMut(usize)) {
    if !syllable.is_ascii() {
        return;
    }
    for rule in ENGINE_RULES.pinyin.abbreviations {
        match rule {
            AbbreviationRule::FirstLetter if syllable.len() > 1 => visit(1),
            AbbreviationRule::InitialPrefixes(prefixes) => {
                for prefix in *prefixes {
                    if syllable.len() > prefix.len() && syllable.starts_with(prefix) {
                        visit(prefix.len());
                    }
                }
            }
            _ => {}
        }
    }
}

static PINYIN_SYLLABLES: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| ENGINE_RULES.pinyin.syllables.iter().copied().collect());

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
    let max_end = (offset + ENGINE_RULES.pinyin.max_syllable_length).min(code.len());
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

#[cfg(test)]
mod tests;
