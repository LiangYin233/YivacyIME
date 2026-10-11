//! Built-in profile definitions and their validation boundary.

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::LazyLock;
use yivacy_types::{ErrorCode, YivacyError};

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
            max_code_length: 32,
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
        "luo", "ma", "mai", "man", "mang", "mao", "me", "mei", "men", "meng", "mi", "mian", "miao",
        "mie", "min", "ming", "miu", "mo", "mou", "mu", "na", "nai", "nan", "nang", "nao", "ne",
        "nei", "nen", "neng", "ni", "nian", "niang", "niao", "nie", "nin", "ning", "niu", "nong",
        "nou", "nu", "nuan", "nue", "nuo", "o", "ou", "pa", "pai", "pan", "pang", "pao", "pei",
        "pen", "peng", "pi", "pian", "piao", "pie", "pin", "ping", "po", "pou", "pu", "qi", "qia",
        "qian", "qiang", "qiao", "qie", "qin", "qing", "qiong", "qiu", "qu", "quan", "que", "qun",
        "ran", "rang", "rao", "re", "ren", "reng", "ri", "rong", "rou", "ru", "ruan", "rui", "run",
        "ruo", "sa", "sai", "san", "sang", "sao", "se", "sen", "seng", "sha", "shai", "shan",
        "shang", "shao", "she", "shen", "sheng", "shi", "shou", "shu", "shua", "shuai", "shuan",
        "shuang", "shui", "shun", "shuo", "si", "song", "sou", "su", "suan", "sui", "sun", "suo",
        "ta", "tai", "tan", "tang", "tao", "te", "teng", "ti", "tian", "tiao", "tie", "ting",
        "tong", "tou", "tu", "tuan", "tui", "tun", "tuo", "wa", "wai", "wan", "wang", "wei", "wen",
        "weng", "wo", "wu", "xi", "xia", "xian", "xiang", "xiao", "xie", "xin", "xing", "xiong",
        "xiu", "xu", "xuan", "xue", "xun", "ya", "yan", "yang", "yao", "ye", "yi", "yin", "ying",
        "yo", "yong", "you", "yu", "yuan", "yue", "yun", "za", "zai", "zan", "zang", "zao", "ze",
        "zei", "zen", "zeng", "zha", "zhai", "zhan", "zhang", "zhao", "zhe", "zhen", "zheng",
        "zhi", "zhong", "zhou", "zhu", "zhua", "zhuai", "zhuan", "zhuang", "zhui", "zhun", "zhuo",
        "zi", "zong", "zou", "zu", "zuan", "zui", "zun", "zuo",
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
    for end in (offset + 1..=code.len()).rev() {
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
mod tests {
    use super::InputProfile;
    use yivacy_types::ErrorCode;

    #[test]
    fn pinyin_profile_validates_and_rejects_unknown_ids() {
        assert!(InputProfile::pinyin().validate().is_ok());
        assert_eq!(
            InputProfile::builtin("unknown").err().map(|e| e.code()),
            Some(ErrorCode::UnsupportedProfile)
        );
    }

    #[test]
    fn pinyin_abbreviation_forms_cover_initial_and_hybrid_queries() {
        let profile = InputProfile::pinyin();
        assert_eq!(
            profile.split_pinyin("nihao"),
            Some(vec!["ni".to_owned(), "hao".to_owned()])
        );
        let forms = profile.abbreviation_forms("nihao");
        assert!(forms.contains(&"nh".to_owned()));
        assert!(forms.contains(&"nhao".to_owned()));
    }

    #[test]
    fn invalid_duplicate_alphabet_is_rejected() {
        let mut profile = InputProfile::pinyin();
        profile.alphabet = "aabc".to_owned();
        assert_eq!(
            profile.validate().err().map(|error| error.code()),
            Some(ErrorCode::InvalidProfile)
        );
    }
}
