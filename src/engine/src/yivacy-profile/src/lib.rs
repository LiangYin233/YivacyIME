//! Built-in profile definitions and their validation boundary.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::LazyLock;
use yivacy_types::{ErrorCode, YivacyError};

/// Maximum number of letters in one built-in pinyin syllable.
pub const MAX_PINYIN_SYLLABLE_LENGTH: usize = 6;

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
    pub fn new(profile: &InputProfile, code: &str, max_correction_edits: u8) -> Self {
        let chars: Vec<char> = code.chars().collect();
        let mut edges_by_start = vec![Vec::new(); chars.len() + 1];
        if profile.id != "pinyin" || max_correction_edits > 2 {
            return Self {
                input_len: chars.len(),
                edges_by_start,
            };
        }

        for start in 0..chars.len() {
            if chars[start] == '\'' {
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
                && end - start < MAX_PINYIN_SYLLABLE_LENGTH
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
    const QWERTY_ROW_1: &[u8] = b"qwertyuiop";
    const QWERTY_ROW_2: &[u8] = b"asdfghjkl";
    const QWERTY_ROW_3: &[u8] = b"zxcvbnm";
    for row in [QWERTY_ROW_1, QWERTY_ROW_2, QWERTY_ROW_3] {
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

/// Validated input and dictionary policy used by the core session.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InputProfile {
    /// Stable, lowercase profile id.
    pub id: String,
    /// Allowed code characters.
    pub alphabet: String,
    /// Input-code length cap in Unicode scalars.
    pub max_code_length: u16,
}

impl InputProfile {
    /// Returns the built-in full-pinyin profile.
    pub fn pinyin() -> Self {
        Self {
            id: "pinyin".to_owned(),
            alphabet: "abcdefghijklmnopqrstuvwxyz'".to_owned(),
            max_code_length: 64,
        }
    }

    /// Loads the built-in profile by its stable id and validates its contract.
    pub fn builtin(id: &str) -> Result<Self, YivacyError> {
        let profile = match id {
            "pinyin" => Self::pinyin(),
            _ => return Err(YivacyError::new(ErrorCode::UnsupportedProfile)),
        };
        profile.validate()?;
        Ok(profile)
    }

    /// Validates every bounded field before the profile enters a session.
    pub fn validate(&self) -> Result<(), YivacyError> {
        let valid_id = !self.id.is_empty()
            && self.id.len() <= 64
            && self.id.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte)
            });
        let mut seen = [false; 128];
        let valid_alphabet = !self.alphabet.is_empty()
            && self.alphabet.len() <= 64
            && self.alphabet.bytes().all(|byte| {
                let index = usize::from(byte);
                let ascii = index < seen.len();
                if !ascii || seen[index] || byte.is_ascii_whitespace() || byte.is_ascii_control() {
                    return false;
                }
                seen[index] = true;
                true
            });
        if !valid_id || !valid_alphabet || self.max_code_length == 0 || self.max_code_length > 64 {
            return Err(YivacyError::new(ErrorCode::InvalidProfile));
        }
        Ok(())
    }

    /// Normalizes one input scalar without changing the original fallback text.
    pub fn normalize_code_char(&self, ch: char) -> char {
        if !ch.is_ascii_alphabetic() {
            return ch;
        }
        ch.to_ascii_lowercase()
    }

    /// Splits one normalized full-pinyin code into the longest valid syllable path.
    pub fn split_pinyin(&self, code: &str) -> Option<Vec<String>> {
        if self.id != "pinyin" || code.is_empty() || !code.chars().all(|ch| ch.is_ascii_lowercase())
        {
            return None;
        }
        let mut memo = vec![None; code.len() + 1];
        split_from(code, 0, &mut memo)
    }

    /// Normalizes supported legacy spellings to the dictionary's canonical codes.
    /// Apostrophes remain hard boundaries, so `lu'e` is never rewritten as `lve`.
    pub fn canonicalize_code(&self, code: &str) -> String {
        if self.id != "pinyin" {
            return code.to_owned();
        }
        let mut normalized = String::with_capacity(code.len());
        let mut sections = code.split('\'').peekable();
        while let Some(section) = sections.next() {
            if let Some(syllables) = self.split_pinyin(section) {
                for syllable in syllables {
                    normalized.push_str(match syllable.as_str() {
                        "lue" => "lve",
                        "nue" => "nve",
                        other => other,
                    });
                }
            } else {
                normalized.push_str(section);
            }
            if sections.peek().is_some() {
                normalized.push('\'');
            }
        }
        normalized
    }

    /// Returns the former dictionary spelling for a code that uses a supported alias.
    pub fn legacy_alias_code(&self, code: &str) -> Option<String> {
        if self.id != "pinyin" {
            return None;
        }
        let mut legacy = String::with_capacity(code.len());
        let mut changed = false;
        let mut sections = code.split('\'').peekable();
        while let Some(section) = sections.next() {
            if let Some(syllables) = self.split_pinyin(section) {
                for syllable in syllables {
                    match syllable.as_str() {
                        "lve" => {
                            legacy.push_str("lue");
                            changed = true;
                        }
                        "nve" => {
                            legacy.push_str("nue");
                            changed = true;
                        }
                        other => legacy.push_str(other),
                    }
                }
            } else {
                legacy.push_str(section);
            }
            if sections.peek().is_some() {
                legacy.push('\'');
            }
        }
        changed.then_some(legacy)
    }

    /// Returns whether a valid full syllable has exactly one written vowel final.
    pub fn is_single_vowel_syllable(&self, syllable: &str) -> bool {
        if self.id != "pinyin" || !PINYIN_SYLLABLES.contains(syllable) {
            return false;
        }
        const INITIALS: &[&str] = &[
            "zh", "ch", "sh", "b", "p", "m", "f", "d", "t", "n", "l", "g", "k", "h", "j", "q", "x",
            "r", "z", "c", "s", "y", "w",
        ];
        let final_part = INITIALS
            .iter()
            .find_map(|initial| syllable.strip_prefix(initial))
            .unwrap_or(syllable);
        matches!(final_part, "a" | "o" | "e" | "i" | "u" | "v")
    }

    /// Returns whether the input has a complete path containing multiple syllables.
    pub fn has_multi_syllable_path(&self, code: &str) -> bool {
        if self.id != "pinyin" || code.is_empty() {
            return false;
        }
        let graph = PinyinGraph::new(self, code, 0);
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
    pub fn abbreviation_forms(&self, code: &str) -> Vec<String> {
        let Some(syllables) = self.split_pinyin(code) else {
            return Vec::new();
        };
        if syllables.len() < 2 || syllables.len() > 8 {
            return Vec::new();
        }
        let initials: String = syllables
            .iter()
            .filter_map(|syllable| syllable.chars().next())
            .collect();
        let mut forms = vec![initials];
        for split in 1..syllables.len() {
            let mut form = String::new();
            for syllable in syllables.iter().take(split) {
                if let Some(initial) = syllable.chars().next() {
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

    /// Returns whether one scalar belongs to this profile's alphabet.
    pub fn contains_code_char(&self, ch: char) -> bool {
        self.alphabet.contains(self.normalize_code_char(ch))
    }
}

static PINYIN_SYLLABLES: LazyLock<HashSet<&'static str>> = LazyLock::new(|| {
    [
        "a", "ai", "an", "ang", "ao", "ba", "bai", "ban", "bang", "bao", "bei", "ben", "beng",
        "bi", "bian", "biao", "bie", "bin", "bing", "bo", "bu", "ca", "cai", "can", "cang", "cao",
        "ce", "cen", "ceng", "cha", "chai", "chan", "chang", "chao", "che", "chen", "cheng", "chi",
        "chong", "chou", "chu", "chua", "chuai", "chuan", "chuang", "chui", "chun", "chuo", "ci",
        "cong", "cou", "cu", "cuan", "cui", "cun", "cuo", "da", "dai", "dan", "dang", "dao", "de",
        "dei", "deng", "di", "dian", "diao", "die", "ding", "diu", "dong", "dou", "du", "duan",
        "dui", "dun", "duo", "e", "ei", "en", "eng", "er", "fa", "fan", "fang", "fei", "fen",
        "feng", "fo", "fou", "fu", "ga", "gai", "gan", "gang", "gao", "ge", "gei", "gen", "geng",
        "gong", "gou", "gu", "gua", "guai", "guan", "guang", "gui", "gun", "guo", "ha", "hai",
        "han", "hang", "hao", "he", "hei", "hen", "heng", "hong", "hou", "hu", "hua", "huai",
        "huan", "huang", "hui", "hun", "huo", "ji", "jia", "jian", "jiang", "jiao", "jie", "jin",
        "jing", "jiong", "jiu", "ju", "juan", "jue", "jun", "ka", "kai", "kan", "kang", "kao",
        "ke", "ken", "keng", "kong", "kou", "ku", "kua", "kuai", "kuan", "kuang", "kui", "kun",
        "kuo", "la", "lai", "lan", "lang", "lao", "le", "lei", "leng", "li", "lia", "lian",
        "liang", "liao", "lie", "lin", "ling", "liu", "long", "lou", "lu", "luan", "lue", "lun",
        "luo", "lv", "lve", "ma", "mai", "man", "mang", "mao", "me", "mei", "men", "meng", "mi",
        "mian", "miao", "mie", "min", "ming", "miu", "mo", "mou", "mu", "na", "nai", "nan", "nang",
        "nao", "ne", "nei", "nen", "neng", "ni", "nian", "niang", "niao", "nie", "nin", "ning",
        "niu", "nong", "nou", "nu", "nuan", "nue", "nuo", "nv", "nve", "o", "ou", "pa", "pai",
        "pan", "pang", "pao", "pei", "pen", "peng", "pi", "pian", "piao", "pie", "pin", "ping",
        "po", "pou", "pu", "qi", "qia", "qian", "qiang", "qiao", "qie", "qin", "qing", "qiong",
        "qiu", "qu", "quan", "que", "qun", "ran", "rang", "rao", "re", "ren", "reng", "ri", "rong",
        "rou", "ru", "ruan", "rui", "run", "ruo", "sa", "sai", "san", "sang", "sao", "se", "sen",
        "seng", "sha", "shai", "shan", "shang", "shao", "she", "shen", "sheng", "shi", "shou",
        "shu", "shua", "shuai", "shuan", "shuang", "shui", "shun", "shuo", "si", "song", "sou",
        "su", "suan", "sui", "sun", "suo", "ta", "tai", "tan", "tang", "tao", "te", "teng", "ti",
        "tian", "tiao", "tie", "ting", "tong", "tou", "tu", "tuan", "tui", "tun", "tuo", "wa",
        "wai", "wan", "wang", "wei", "wen", "weng", "wo", "wu", "xi", "xia", "xian", "xiang",
        "xiao", "xie", "xin", "xing", "xiong", "xiu", "xu", "xuan", "xue", "xun", "ya", "yan",
        "yang", "yao", "ye", "yi", "yin", "ying", "yo", "yong", "you", "yu", "yuan", "yue", "yun",
        "za", "zai", "zan", "zang", "zao", "ze", "zei", "zen", "zeng", "zha", "zhai", "zhan",
        "zhang", "zhao", "zhe", "zhen", "zheng", "zhi", "zhong", "zhou", "zhu", "zhua", "zhuai",
        "zhuan", "zhuang", "zhui", "zhun", "zhuo", "zi", "zong", "zou", "zu", "zuan", "zui", "zun",
        "zuo",
    ]
    .into_iter()
    .collect()
});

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

#[cfg(test)]
mod tests;
