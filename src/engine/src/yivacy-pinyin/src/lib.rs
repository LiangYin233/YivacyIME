//! Full-Pinyin parsing, segmentation, and correction primitives.

use std::collections::HashSet;
use std::sync::LazyLock;

#[derive(Clone, Copy)]
enum AbbreviationRule {
    FirstLetter,
    InitialPrefixes(&'static [&'static str]),
}

struct UvAliasRule {
    initials: &'static str,
    legacy_vowel: char,
    canonical_vowel: char,
    final_suffix: &'static str,
}

/// The built-in pinyin behavior is kept in one private rule set so it can be
/// moved to an internal configuration source without adding user-facing knobs.
struct PinyinRuleSet {
    max_syllable_length: usize,
    max_correction_edits: u8,
    max_code_length: usize,
    syllable_separator: char,
    syllables: &'static [&'static str],
    erased_spellings: &'static [&'static str],
    abbreviations: &'static [AbbreviationRule],
    uv_aliases: &'static [UvAliasRule],
    keyboard_rows: &'static [&'static [u8]],
    single_vowel_initials: &'static [&'static str],
    single_vowel_finals: &'static [&'static str],
    min_abbreviation_syllables: usize,
    max_abbreviation_syllables: usize,
}

const PINYIN_RULES: PinyinRuleSet = PinyinRuleSet {
    max_syllable_length: 6,
    max_correction_edits: 2,
    max_code_length: 64,
    syllable_separator: '\'',
    syllables: PINYIN_SYLLABLE_LIST,
    erased_spellings: &["hm", "m", "n", "ng"],
    abbreviations: &[
        AbbreviationRule::FirstLetter,
        AbbreviationRule::InitialPrefixes(&["zh", "ch", "sh"]),
    ],
    uv_aliases: &[
        UvAliasRule {
            initials: "ln",
            legacy_vowel: 'u',
            canonical_vowel: 'v',
            final_suffix: "e",
        },
        UvAliasRule {
            initials: "jqxy",
            legacy_vowel: 'v',
            canonical_vowel: 'u',
            final_suffix: "",
        },
    ],
    keyboard_rows: &[b"qwertyuiop", b"asdfghjkl", b"zxcvbnm"],
    single_vowel_initials: &[
        "zh", "ch", "sh", "b", "p", "m", "f", "d", "t", "n", "l", "g", "k", "h", "j", "q", "x",
        "r", "z", "c", "s", "y", "w",
    ],
    single_vowel_finals: &["a", "o", "e", "i", "u", "v"],
    min_abbreviation_syllables: 2,
    max_abbreviation_syllables: 8,
};

/// Maximum number of letters in one built-in pinyin syllable.
pub const MAX_PINYIN_SYLLABLE_LENGTH: usize = PINYIN_RULES.max_syllable_length;

/// Returns whether a complete dictionary spelling is erased from pinyin lookup.
#[doc(hidden)]
pub fn is_erased_spelling(spelling: &str) -> bool {
    PINYIN_RULES.erased_spellings.contains(&spelling)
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
    /// Number of adjacent-key substitutions used to produce this syllable.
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
        if max_correction_edits > PINYIN_RULES.max_correction_edits {
            return Self {
                input_len: chars.len(),
                edges_by_start,
            };
        }

        for start in 0..chars.len() {
            if chars[start] == PINYIN_RULES.syllable_separator {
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
                && end - start < PINYIN_RULES.max_syllable_length
            {
                typed.push(chars[end]);
                end += 1;
                let mut variants = Vec::new();
                build_syllable_variants(
                    typed.as_bytes(),
                    0,
                    0,
                    max_correction_edits,
                    &mut Vec::with_capacity(typed.len()),
                    &mut variants,
                );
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

fn build_syllable_variants(
    typed: &[u8],
    offset: usize,
    edits: u8,
    max_edits: u8,
    current: &mut Vec<u8>,
    output: &mut Vec<(String, u8)>,
) {
    if offset == typed.len() {
        if edits > 0 {
            output.push((String::from_utf8_lossy(current).into_owned(), edits));
        } else {
            output.push((String::from_utf8_lossy(typed).into_owned(), 0));
        }
        return;
    }
    let byte = typed[offset];
    current.push(byte);
    build_syllable_variants(typed, offset + 1, edits, max_edits, current, output);
    current.pop();
    if edits >= max_edits {
        return;
    }
    let (neighbors, neighbor_count) = qwerty_row_neighbors(byte);
    for neighbor in neighbors.into_iter().take(neighbor_count) {
        current.push(neighbor);
        build_syllable_variants(typed, offset + 1, edits + 1, max_edits, current, output);
        current.pop();
    }
}

fn qwerty_row_neighbors(byte: u8) -> ([u8; 2], usize) {
    for row in PINYIN_RULES.keyboard_rows {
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
pub const MAX_CODE_LENGTH: usize = PINYIN_RULES.max_code_length;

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
    ch.is_ascii_lowercase() || ch == PINYIN_RULES.syllable_separator
}

/// Splits one normalized full-Pinyin code into its longest valid syllable path.
pub fn split_pinyin(code: &str) -> Option<Vec<String>> {
    if code.is_empty() || !code.chars().all(|ch| ch.is_ascii_lowercase()) {
        return None;
    }
    let mut memo = vec![None; code.len() + 1];
    split_from(code, 0, &mut memo)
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

        let matching_rule = PINYIN_RULES.uv_aliases.iter().find(|rule| {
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
    let final_part = PINYIN_RULES
        .single_vowel_initials
        .iter()
        .find_map(|initial| syllable.strip_prefix(initial))
        .unwrap_or(syllable);
    PINYIN_RULES.single_vowel_finals.contains(&final_part)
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
    let Some(syllables) = split_pinyin(code) else {
        return Vec::new();
    };
    if syllables.len() < PINYIN_RULES.min_abbreviation_syllables
        || syllables.len() > PINYIN_RULES.max_abbreviation_syllables
    {
        return Vec::new();
    }
    let initials: String = syllables
        .iter()
        .filter_map(|syllable| abbreviation_initial(syllable))
        .collect();
    let mut forms = vec![initials];
    for split in 1..syllables.len() {
        let mut form = String::new();
        for syllable in syllables.iter().take(split) {
            if let Some(initial) = abbreviation_initial(syllable) {
                form.push(initial);
            }
        }
        form.push_str(&syllables[split..].concat());
        if !forms.contains(&form) {
            forms.push(form);
        }
    }
    forms
}

fn abbreviation_initial(syllable: &str) -> Option<char> {
    PINYIN_RULES
        .abbreviations
        .iter()
        .any(|rule| matches!(rule, AbbreviationRule::FirstLetter))
        .then(|| syllable.chars().next())
        .flatten()
}

/// Visits input-prefix lengths accepted by the built-in abbreviation rules for one syllable.
#[doc(hidden)]
pub fn for_each_abbreviation_prefix(syllable: &str, mut visit: impl FnMut(usize)) {
    if !syllable.is_ascii() {
        return;
    }
    for rule in PINYIN_RULES.abbreviations {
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

const PINYIN_SYLLABLE_LIST: &[&str] = &[
    "a", "ai", "an", "ang", "ao", "ba", "bai", "ban", "bang", "bao", "bei", "ben", "beng", "bi",
    "bian", "biao", "bie", "bin", "bing", "bo", "bu", "ca", "cai", "can", "cang", "cao", "ce",
    "cen", "ceng", "cha", "chai", "chan", "chang", "chao", "che", "chen", "cheng", "chi", "chong",
    "chou", "chu", "chua", "chuai", "chuan", "chuang", "chui", "chun", "chuo", "ci", "cong", "cou",
    "cu", "cuan", "cui", "cun", "cuo", "da", "dai", "dan", "dang", "dao", "de", "dei", "deng",
    "di", "dian", "diao", "die", "ding", "diu", "dong", "dou", "du", "duan", "dui", "dun", "duo",
    "e", "ei", "en", "eng", "er", "fa", "fan", "fang", "fei", "fen", "feng", "fo", "fou", "fu",
    "ga", "gai", "gan", "gang", "gao", "ge", "gei", "gen", "geng", "gong", "gou", "gu", "gua",
    "guai", "guan", "guang", "gui", "gun", "guo", "ha", "hai", "han", "hang", "hao", "he", "hei",
    "hen", "heng", "hong", "hou", "hu", "hua", "huai", "huan", "huang", "hui", "hun", "huo", "ji",
    "jia", "jian", "jiang", "jiao", "jie", "jin", "jing", "jiong", "jiu", "ju", "juan", "jue",
    "jun", "ka", "kai", "kan", "kang", "kao", "ke", "ken", "keng", "kong", "kou", "ku", "kua",
    "kuai", "kuan", "kuang", "kui", "kun", "kuo", "la", "lai", "lan", "lang", "lao", "le", "lei",
    "leng", "li", "lia", "lian", "liang", "liao", "lie", "lin", "ling", "liu", "long", "lou", "lu",
    "luan", "lue", "lun", "luo", "lv", "lve", "ma", "mai", "man", "mang", "mao", "me", "mei",
    "men", "meng", "mi", "mian", "miao", "mie", "min", "ming", "miu", "mo", "mou", "mu", "na",
    "nai", "nan", "nang", "nao", "ne", "nei", "nen", "neng", "ni", "nian", "niang", "niao", "nie",
    "nin", "ning", "niu", "nong", "nou", "nu", "nuan", "nue", "nuo", "nv", "nve", "o", "ou", "pa",
    "pai", "pan", "pang", "pao", "pei", "pen", "peng", "pi", "pian", "piao", "pie", "pin", "ping",
    "po", "pou", "pu", "qi", "qia", "qian", "qiang", "qiao", "qie", "qin", "qing", "qiong", "qiu",
    "qu", "quan", "que", "qun", "ran", "rang", "rao", "re", "ren", "reng", "ri", "rong", "rou",
    "ru", "ruan", "rui", "run", "ruo", "sa", "sai", "san", "sang", "sao", "se", "sen", "seng",
    "sha", "shai", "shan", "shang", "shao", "she", "shen", "sheng", "shi", "shou", "shu", "shua",
    "shuai", "shuan", "shuang", "shui", "shun", "shuo", "si", "song", "sou", "su", "suan", "sui",
    "sun", "suo", "ta", "tai", "tan", "tang", "tao", "te", "teng", "ti", "tian", "tiao", "tie",
    "ting", "tong", "tou", "tu", "tuan", "tui", "tun", "tuo", "wa", "wai", "wan", "wang", "wei",
    "wen", "weng", "wo", "wu", "xi", "xia", "xian", "xiang", "xiao", "xie", "xin", "xing", "xiong",
    "xiu", "xu", "xuan", "xue", "xun", "ya", "yan", "yang", "yao", "ye", "yi", "yin", "ying", "yo",
    "yong", "you", "yu", "yuan", "yue", "yun", "za", "zai", "zan", "zang", "zao", "ze", "zei",
    "zen", "zeng", "zha", "zhai", "zhan", "zhang", "zhao", "zhe", "zhen", "zheng", "zhi", "zhong",
    "zhou", "zhu", "zhua", "zhuai", "zhuan", "zhuang", "zhui", "zhun", "zhuo", "zi", "zong", "zou",
    "zu", "zuan", "zui", "zun", "zuo",
];

static PINYIN_SYLLABLES: LazyLock<HashSet<&'static str>> =
    LazyLock::new(|| PINYIN_RULES.syllables.iter().copied().collect());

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
    let max_end = (offset + PINYIN_RULES.max_syllable_length).min(code.len());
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
