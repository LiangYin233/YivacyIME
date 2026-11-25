//! Single-edit and bounded multi-edit pinyin spelling correction generation.

use crate::rules::SpellingRules;
use crate::{intern_syllable, is_erased_spelling, PINYIN_RULES, PINYIN_SYLLABLES};
use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, VecDeque};

const LENGTH_CHANGING_CORRECTION_PENALTY_Q16: i32 = 32_768;
const CROSS_ROW_NEIGHBOR_PENALTY_Q16: i32 = 20_480;
const KEYBOARD_ROWS: [&str; 3] = ["qwertyuiop", "asdfghjkl", "zxcvbnm"];

const RETROFLEX_FINALS: &[&str] = &[
    "a", "e", "i", "u", "ai", "ei", "an", "en", "ou", "uo", "ua", "un", "ui", "uan", "uai", "uang",
    "ang", "eng", "ong",
];

// Active untoned typo derivations from Ice and Wanxiang, mapped back to the
// dictionary's canonical syllable spellings.
const FINAL_SPELLING_DERIVATIONS: &[(&[&str], &str, &[&str])] = &[
    (&["z", "c", "s"], "ha", &["ah"]),
    (&["z", "c", "s"], "he", &["eh"]),
    (&["z", "c", "s"], "hi", &["ih"]),
    (&["z", "c", "s"], "hu", &["uh"]),
    (&["w", "g", "h", "k"], "ai", &["ia"]),
    (&["q", "j", "x"], "ia", &["ai"]),
    (&["w", "t", "f", "g", "h", "k", "z"], "ei", &["ie"]),
    (&["j", "q", "x"], "ie", &["ei"]),
    (
        &[
            "r", "t", "y", "p", "s", "d", "g", "h", "k", "l", "z", "c", "b", "n", "m",
        ],
        "ao",
        &["oa"],
    ),
    (&["y", "p", "f", "m"], "ou", &["uo"]),
    (
        &[
            "w", "r", "t", "y", "p", "s", "d", "f", "g", "h", "k", "l", "z", "c", "b", "n", "m",
        ],
        "ang",
        &["nag", "agn"],
    ),
    (
        &[
            "w", "r", "t", "p", "s", "d", "f", "g", "h", "k", "l", "z", "c", "b", "n", "m",
        ],
        "eng",
        &["wng", "neg", "egn"],
    ),
    (
        &["q", "t", "y", "p", "d", "j", "l", "x", "b", "n", "m"],
        "ing",
        &["nig", "ign"],
    ),
    (
        &["r", "t", "y", "s", "d", "g", "h", "k", "l", "z", "c", "n"],
        "ong",
        &["nog", "ogn"],
    ),
    (
        &["q", "t", "p", "d", "j", "l", "x", "b", "n", "m"],
        "iao",
        &["ioa", "oia"],
    ),
    (&["r", "t", "s", "g", "h", "k", "z", "c"], "ui", &["iu"]),
    (&["q", "j", "l", "x", "n", "m"], "iu", &["ui"]),
    (&["q", "j", "l", "x", "n"], "iang", &["aing", "inag"]),
    (&["g", "k", "h", "zh", "sh"], "ua", &["au"]),
    (&["g", "h", "k", "zh", "ch", "sh"], "uai", &["aui", "uia"]),
    (
        &[
            "q", "r", "t", "y", "s", "d", "g", "h", "j", "k", "l", "z", "x", "c",
        ],
        "un",
        &["nu"],
    ),
    (&["n", "l"], "ve", &["eu"]),
    (&["y", "j", "q", "x"], "ue", &["eu"]),
    (
        &["g", "h", "k", "zh", "ch", "sh"],
        "uang",
        &["aung", "uagn", "unag", "augn"],
    ),
    (&["j", "q", "x"], "iong", &["inog", "oing", "iogn", "oign"]),
    (PINYIN_RULES.initials, "ong", &["on"]),
    (&["t", "l"], "eng", &["en"]),
];

const INITIAL_SPELLING_DERIVATIONS: &[(&str, &str, &[&str])] = &[
    ("hz", "zh", RETROFLEX_FINALS),
    ("hc", "ch", RETROFLEX_FINALS),
    ("hs", "sh", RETROFLEX_FINALS),
];

const MISSING_VOWEL_INITIALS: &str = "qwrtypsdfghjklzxcbnm";
const MISSING_VOWEL_MISSPELLED_FINAL: &str = "ng";
const MISSING_VOWEL_CANONICAL_FINALS: &[&str] = &["ang", "eng", "ing", "ong"];

type OneEditTable = HashMap<String, Vec<(&'static str, i32)>>;

fn insert_one_edit_variant(
    table: &mut OneEditTable,
    typed: String,
    canonical: &str,
    match_penalty: i32,
) {
    let Some(canonical) = intern_syllable(canonical) else {
        return;
    };
    if typed.is_empty() || typed == canonical || is_erased_spelling(canonical) {
        return;
    }
    table
        .entry(typed)
        .or_default()
        .push((canonical, match_penalty));
}

pub(crate) fn build_one_edit_table(
    abbreviations: &BTreeMap<&'static str, Vec<&'static str>>,
) -> OneEditTable {
    let mut table = OneEditTable::new();

    for syllable in PINYIN_RULES.syllables.iter().copied() {
        if syllable.len() < 2 || is_erased_spelling(syllable) {
            continue;
        }
        let bytes = syllable.as_bytes();
        add_transposition_variants(&mut table, syllable, bytes);
        add_neighbor_substitution_variants(&mut table, syllable, bytes);
        add_doubled_letter_variants(&mut table, syllable, bytes);
        add_extra_neighbor_variants(&mut table, syllable, bytes);
        add_omission_variants(&mut table, syllable, bytes, abbreviations);
    }

    add_explicit_derivation_variants(&mut table);

    for targets in table.values_mut() {
        targets.sort_by(|left, right| left.0.cmp(right.0).then_with(|| left.1.cmp(&right.1)));
        targets.dedup_by(|right, left| left.0 == right.0);
    }
    table
}

fn add_transposition_variants(table: &mut OneEditTable, syllable: &str, bytes: &[u8]) {
    for pos in 0..bytes.len() - 1 {
        if bytes[pos] == bytes[pos + 1] {
            continue;
        }
        let mut candidate = bytes.to_vec();
        candidate.swap(pos, pos + 1);
        if let Ok(typed) = String::from_utf8(candidate) {
            insert_one_edit_variant(table, typed, syllable, 0);
        }
    }
}

fn add_neighbor_substitution_variants(table: &mut OneEditTable, syllable: &str, bytes: &[u8]) {
    for (pos, &byte) in bytes.iter().enumerate() {
        let (neighbors, count) = qwerty_neighbors(byte);
        for (neighbor, row_penalty) in neighbors.into_iter().take(count) {
            let mut candidate = bytes.to_vec();
            candidate[pos] = neighbor;
            if let Ok(typed) = String::from_utf8(candidate) {
                insert_one_edit_variant(table, typed, syllable, row_penalty);
            }
        }
    }
}

fn add_doubled_letter_variants(table: &mut OneEditTable, syllable: &str, bytes: &[u8]) {
    for (pos, &byte) in bytes.iter().enumerate() {
        if !byte.is_ascii_lowercase() {
            continue;
        }
        let mut candidate = bytes.to_vec();
        candidate.insert(pos, byte);
        if candidate.len() >= 3 {
            if let Ok(typed) = String::from_utf8(candidate) {
                insert_one_edit_variant(table, typed, syllable, 0);
            }
        }
    }
}

fn add_extra_neighbor_variants(table: &mut OneEditTable, syllable: &str, bytes: &[u8]) {
    for pos in 0..=bytes.len() {
        let mut extra_keys = [0u8; 12];
        let mut extra_count = 0usize;
        for neighbor_pos in [pos.checked_sub(1), (pos < bytes.len()).then_some(pos)]
            .into_iter()
            .flatten()
        {
            let (neighbors, count) = qwerty_neighbors(bytes[neighbor_pos]);
            for &(key, _) in neighbors.iter().take(count) {
                if !extra_keys[..extra_count].contains(&key) {
                    extra_keys[extra_count] = key;
                    extra_count += 1;
                }
            }
        }
        for &key in extra_keys.iter().take(extra_count) {
            let mut candidate = bytes.to_vec();
            candidate.insert(pos, key);
            if let Ok(typed) = String::from_utf8(candidate) {
                if !PINYIN_SYLLABLES.contains(typed.as_str()) {
                    insert_one_edit_variant(
                        table,
                        typed,
                        syllable,
                        LENGTH_CHANGING_CORRECTION_PENALTY_Q16,
                    );
                }
            }
        }
    }
}

fn add_omission_variants(
    table: &mut OneEditTable,
    syllable: &str,
    bytes: &[u8],
    abbreviations: &BTreeMap<&'static str, Vec<&'static str>>,
) {
    if bytes.len() < 3 {
        return;
    }
    for pos in 0..bytes.len() {
        let mut candidate = bytes.to_vec();
        candidate.remove(pos);
        if let Ok(typed) = String::from_utf8(candidate) {
            if !abbreviations.contains_key(typed.as_str()) {
                insert_one_edit_variant(
                    table,
                    typed,
                    syllable,
                    LENGTH_CHANGING_CORRECTION_PENALTY_Q16,
                );
            }
        }
    }
}

fn add_explicit_derivation_variants(table: &mut OneEditTable) {
    for &(initials, canonical_suffix, misspellings) in FINAL_SPELLING_DERIVATIONS {
        for initial in initials {
            let canonical = format!("{initial}{canonical_suffix}");
            for misspelling in misspellings {
                insert_one_edit_variant(table, format!("{initial}{misspelling}"), &canonical, 0);
            }
        }
    }
    for &(typed_initial, canonical_initial, finals) in INITIAL_SPELLING_DERIVATIONS {
        for final_part in finals {
            let canonical = format!("{canonical_initial}{final_part}");
            let typed = format!("{typed_initial}{final_part}");
            insert_one_edit_variant(table, typed, &canonical, 0);
        }
    }
    for initial in MISSING_VOWEL_INITIALS.chars() {
        let typed = format!("{initial}{MISSING_VOWEL_MISSPELLED_FINAL}");
        for final_part in MISSING_VOWEL_CANONICAL_FINALS {
            let canonical = format!("{initial}{final_part}");
            insert_one_edit_variant(table, typed.clone(), &canonical, 0);
        }
    }
}

pub(crate) fn build_syllable_variants_with_rules<'a>(
    typed: &'a str,
    max_edits: u8,
    rules: &'a SpellingRules,
) -> Vec<(Cow<'a, str>, u8, i32)> {
    if max_edits == 0 {
        return vec![(Cow::Borrowed(typed), 0, 0)];
    }
    if max_edits == 1 {
        let mut variants =
            Vec::with_capacity(1 + rules.one_edit_variants.get(typed).map_or(0, Vec::len));
        variants.push((Cow::Borrowed(typed), 0, 0));
        if let Some(targets) = rules.one_edit_variants.get(typed) {
            variants.extend(
                targets
                    .iter()
                    .map(|&(target, penalty)| (Cow::Borrowed(target), 1, penalty)),
            );
        }
        return variants;
    }

    let mut best_edits = BTreeMap::from([(typed.to_owned(), (0u8, 0i32))]);
    let mut pending = VecDeque::from([(typed.to_owned(), 0u8, 0i32)]);

    while let Some((spelling, edits, match_penalty)) = pending.pop_front() {
        if best_edits
            .get(&spelling)
            .is_some_and(|best| *best < (edits, match_penalty))
            || edits >= max_edits
        {
            continue;
        }
        expand_multi_edit_step(
            &spelling,
            edits,
            match_penalty,
            rules,
            &mut best_edits,
            &mut pending,
        );
    }

    best_edits
        .into_iter()
        .map(|(spelling, (edits, match_penalty))| (Cow::Owned(spelling), edits, match_penalty))
        .collect()
}

fn enqueue_ascii_bytes(
    bytes: &[u8],
    edits: u8,
    match_penalty: i32,
    best_edits: &mut BTreeMap<String, (u8, i32)>,
    pending: &mut VecDeque<(String, u8, i32)>,
) {
    if let Ok(candidate) = std::str::from_utf8(bytes) {
        enqueue_spelling_variant(
            candidate.to_owned(),
            edits,
            match_penalty,
            best_edits,
            pending,
        );
    }
}

fn expand_multi_edit_step(
    spelling: &str,
    edits: u8,
    match_penalty: i32,
    rules: &SpellingRules,
    best_edits: &mut BTreeMap<String, (u8, i32)>,
    pending: &mut VecDeque<(String, u8, i32)>,
) {
    let bytes = spelling.as_bytes();
    let next_edits = edits + 1;
    let mut buf = Vec::with_capacity(bytes.len());
    if bytes.len() >= 3 {
        for position in 1..bytes.len() {
            if bytes[position - 1] == bytes[position] && bytes[position].is_ascii_lowercase() {
                buf.clear();
                buf.extend_from_slice(&bytes[..position]);
                buf.extend_from_slice(&bytes[position + 1..]);
                enqueue_ascii_bytes(&buf, next_edits, match_penalty, best_edits, pending);
            }
        }
    }
    if bytes.len() >= 2 {
        for position in 0..bytes.len() - 1 {
            if bytes[position] != bytes[position + 1] {
                buf.clear();
                buf.extend_from_slice(bytes);
                buf.swap(position, position + 1);
                enqueue_ascii_bytes(&buf, next_edits, match_penalty, best_edits, pending);
            }
        }
        for (position, &byte) in bytes.iter().enumerate() {
            let (neighbors, neighbor_count) = qwerty_neighbors(byte);
            for (neighbor, row_penalty) in neighbors.into_iter().take(neighbor_count) {
                buf.clear();
                buf.extend_from_slice(bytes);
                buf[position] = neighbor;
                enqueue_ascii_bytes(
                    &buf,
                    next_edits,
                    match_penalty.saturating_add(row_penalty),
                    best_edits,
                    pending,
                );
            }
        }
    }
    for candidate in collect_spelling_derivations(spelling) {
        enqueue_spelling_variant(candidate, next_edits, match_penalty, best_edits, pending);
    }
    if let Some(targets) = rules.one_edit_variants.get(spelling) {
        for &(target, step_penalty) in targets {
            enqueue_spelling_variant(
                target.to_owned(),
                next_edits,
                match_penalty.saturating_add(step_penalty),
                best_edits,
                pending,
            );
        }
    }
}

fn collect_spelling_derivations(spelling: &str) -> Vec<String> {
    let initial = pinyin_initial(spelling);
    let body = &spelling[initial.len()..];
    let mut derived = Vec::new();
    for &(initials, canonical_suffix, misspellings) in FINAL_SPELLING_DERIVATIONS {
        if initials.contains(&initial) && misspellings.contains(&body) {
            derived.push(format!("{initial}{canonical_suffix}"));
        }
    }
    for &(typed_initial, canonical_initial, finals) in INITIAL_SPELLING_DERIVATIONS {
        let Some(final_part) = spelling.strip_prefix(typed_initial) else {
            continue;
        };
        if finals.contains(&final_part) {
            derived.push(format!("{canonical_initial}{final_part}"));
        }
    }
    if initial.len() == 1
        && MISSING_VOWEL_INITIALS.contains(initial)
        && body == MISSING_VOWEL_MISSPELLED_FINAL
    {
        derived.extend(
            MISSING_VOWEL_CANONICAL_FINALS
                .iter()
                .map(|final_part| format!("{initial}{final_part}")),
        );
    }
    derived
}

fn enqueue_spelling_variant(
    spelling: String,
    edits: u8,
    match_penalty: i32,
    best_edits: &mut BTreeMap<String, (u8, i32)>,
    pending: &mut VecDeque<(String, u8, i32)>,
) {
    let score = (edits, match_penalty);
    if best_edits.get(&spelling).is_some_and(|best| *best <= score) {
        return;
    }
    best_edits.insert(spelling.clone(), score);
    pending.push_back((spelling, edits, match_penalty));
}

fn pinyin_initial(spelling: &str) -> &'static str {
    PINYIN_RULES
        .initials
        .iter()
        .copied()
        .find(|initial| spelling.starts_with(initial))
        .unwrap_or("")
}

fn qwerty_neighbors(byte: u8) -> ([(u8, i32); 6], usize) {
    for (row_index, row) in KEYBOARD_ROWS.iter().enumerate() {
        let row_bytes = row.as_bytes();
        let Some(col) = row_bytes.iter().position(|key| *key == byte) else {
            continue;
        };
        let mut neighbors = [(0u8, 0i32); 6];
        let mut count = 0usize;
        let mut push = |key: Option<u8>, penalty: i32| {
            if let Some(key) = key {
                if !neighbors[..count]
                    .iter()
                    .any(|&(existing, _)| existing == key)
                {
                    neighbors[count] = (key, penalty);
                    count += 1;
                }
            }
        };
        push(col.checked_sub(1).map(|idx| row_bytes[idx]), 0);
        push(row_bytes.get(col + 1).copied(), 0);
        if let Some(upper) = row_index
            .checked_sub(1)
            .and_then(|idx| KEYBOARD_ROWS.get(idx))
            .map(|s| s.as_bytes())
        {
            push(upper.get(col).copied(), CROSS_ROW_NEIGHBOR_PENALTY_Q16);
            push(upper.get(col + 1).copied(), CROSS_ROW_NEIGHBOR_PENALTY_Q16);
        }
        if let Some(lower) = KEYBOARD_ROWS.get(row_index + 1).map(|s| s.as_bytes()) {
            push(
                col.checked_sub(1).and_then(|idx| lower.get(idx).copied()),
                CROSS_ROW_NEIGHBOR_PENALTY_Q16,
            );
            push(lower.get(col).copied(), CROSS_ROW_NEIGHBOR_PENALTY_Q16);
        }
        return (neighbors, count);
    }
    ([(0, 0); 6], 0)
}
