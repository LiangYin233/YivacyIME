use crate::FuzzyPinyinConfig;

pub struct UvAliasRule {
    pub initials: &'static str,
    pub typed_vowel: char,
    pub canonical_vowel: char,
    pub final_suffix: &'static str,
}

/// Canonical full-Pinyin language and dictionary invariants.
#[derive(Clone, Copy)]
pub struct PinyinRuleSet {
    pub max_syllable_length: usize,
    pub max_split_paths_per_offset: usize,
    pub syllable_separator: char,
    pub syllables: &'static [&'static str],
    pub initials: &'static [&'static str],
    pub erased_spellings: &'static [&'static str],
    pub uv_aliases: &'static [UvAliasRule],
    pub single_vowel_finals: &'static [&'static str],
}

pub const PINYIN_RULES: PinyinRuleSet = PinyinRuleSet {
    max_syllable_length: 6,
    max_split_paths_per_offset: 256,
    syllable_separator: '\'',
    syllables: PINYIN_SYLLABLE_LIST,
    initials: PINYIN_INITIALS,
    erased_spellings: &["hm", "m", "n", "ng"],
    uv_aliases: &[
        UvAliasRule {
            initials: "ln",
            typed_vowel: 'u',
            canonical_vowel: 'v',
            final_suffix: "e",
        },
        UvAliasRule {
            initials: "jqxy",
            typed_vowel: 'v',
            canonical_vowel: 'u',
            final_suffix: "",
        },
    ],
    single_vowel_finals: &["a", "o", "e", "i", "u", "v"],
};

const PINYIN_SYLLABLE_LIST: &[&str] = &[
    "a", "ai", "an", "ang", "ao", "ba", "bai", "ban", "bang", "bao", "bei", "ben", "beng", "bi",
    "bian", "biang", "biao", "bie", "bin", "bing", "bo", "bu", "ca", "cai", "can", "cang", "cao",
    "ce", "cei", "cen", "ceng", "cha", "chai", "chan", "chang", "chao", "che", "chen", "cheng",
    "chi", "chong", "chou", "chu", "chua", "chuai", "chuan", "chuang", "chui", "chun", "chuo",
    "ci", "cong", "cou", "cu", "cuan", "cui", "cun", "cuo", "da", "dai", "dan", "dang", "dao",
    "de", "dei", "den", "deng", "di", "dia", "dian", "diao", "die", "din", "ding", "diu", "dong",
    "dou", "du", "duan", "dui", "dun", "duo", "e", "ei", "en", "eng", "er", "fa", "fan", "fang",
    "fei", "fen", "feng", "fiao", "fo", "fou", "fu", "ga", "gai", "gan", "gang", "gao", "ge",
    "gei", "gen", "geng", "gong", "gou", "gu", "gua", "guai", "guan", "guang", "gui", "gun", "guo",
    "ha", "hai", "han", "hang", "hao", "he", "hei", "hen", "heng", "hng", "hong", "hou", "hu",
    "hua", "huai", "huan", "huang", "hui", "hun", "huo", "ji", "jia", "jian", "jiang", "jiao",
    "jie", "jin", "jing", "jiong", "jiu", "ju", "juan", "jue", "jun", "ka", "kai", "kan", "kang",
    "kao", "ke", "kei", "ken", "keng", "kong", "kou", "ku", "kua", "kuai", "kuan", "kuang", "kui",
    "kun", "kuo", "la", "lai", "lan", "lang", "lao", "le", "lei", "len", "leng", "li", "lia",
    "lian", "liang", "liao", "lie", "lin", "ling", "liu", "lo", "long", "lou", "lu", "luan", "lun",
    "luo", "lv", "lve", "ma", "mai", "man", "mang", "mao", "me", "mei", "men", "meng", "mi",
    "mian", "miao", "mie", "min", "ming", "miu", "mo", "mou", "mu", "na", "nai", "nan", "nang",
    "nao", "ne", "nei", "nen", "neng", "ni", "nian", "niang", "niao", "nie", "nin", "ning", "niu",
    "nong", "nou", "nu", "nuan", "nun", "nuo", "nv", "nve", "o", "ou", "pa", "pai", "pan", "pang",
    "pao", "pei", "pen", "peng", "pi", "pian", "piao", "pie", "pin", "ping", "po", "pou", "pu",
    "qi", "qia", "qian", "qiang", "qiao", "qie", "qin", "qing", "qiong", "qiu", "qu", "quan",
    "que", "qun", "ran", "rang", "rao", "re", "ren", "reng", "ri", "rong", "rou", "ru", "rua",
    "ruan", "rui", "run", "ruo", "sa", "sai", "san", "sang", "sao", "se", "sen", "seng", "sha",
    "shai", "shan", "shang", "shao", "she", "shei", "shen", "sheng", "shi", "shou", "shu", "shua",
    "shuai", "shuan", "shuang", "shui", "shun", "shuo", "si", "song", "sou", "su", "suan", "sui",
    "sun", "suo", "ta", "tai", "tan", "tang", "tao", "te", "tei", "teng", "ti", "tian", "tiao",
    "tie", "ting", "tong", "tou", "tu", "tuan", "tui", "tun", "tuo", "wa", "wai", "wan", "wang",
    "wei", "wen", "weng", "wo", "wong", "wu", "xi", "xia", "xian", "xiang", "xiao", "xie", "xin",
    "xing", "xiong", "xiu", "xu", "xuan", "xue", "xun", "ya", "yan", "yang", "yao", "ye", "yi",
    "yin", "ying", "yo", "yong", "you", "yu", "yuan", "yue", "yun", "za", "zai", "zan", "zang",
    "zao", "ze", "zei", "zen", "zeng", "zha", "zhai", "zhan", "zhang", "zhao", "zhe", "zhei",
    "zhen", "zheng", "zhi", "zhong", "zhou", "zhu", "zhua", "zhuai", "zhuan", "zhuang", "zhui",
    "zhun", "zhuo", "zi", "zong", "zou", "zu", "zuan", "zui", "zun", "zuo",
];

const PINYIN_INITIALS: &[&str] = &[
    "zh", "ch", "sh", "b", "p", "m", "f", "d", "t", "n", "l", "g", "k", "h", "j", "q", "x", "r",
    "z", "c", "s", "y", "w",
];

fn intern_canonical_syllable(syllable: &str) -> Option<&'static str> {
    if PINYIN_RULES.erased_spellings.contains(&syllable) {
        return None;
    }
    PINYIN_RULES
        .syllables
        .iter()
        .copied()
        .find(|&candidate| candidate == syllable)
}

/// Returns all distinct canonical fuzzy-pinyin equivalents for `syllable` under `fuzzy`.
#[must_use]
pub fn fuzzy_syllable_equivalents(syllable: &str, fuzzy: FuzzyPinyinConfig) -> Vec<&'static str> {
    if !fuzzy.is_any_enabled() || PINYIN_RULES.erased_spellings.contains(&syllable) {
        return Vec::new();
    }
    let swapped_initial = swap_fuzzy_initial(syllable, fuzzy);
    let mut targets = Vec::new();
    let mut push_if_valid = |candidate: &str| {
        if candidate != syllable {
            if let Some(canonical) = intern_canonical_syllable(candidate) {
                targets.push(canonical);
            }
        }
    };
    for variant in std::iter::once(syllable).chain(swapped_initial.as_deref()) {
        push_if_valid(variant);
        if let Some(final_swapped) = swap_fuzzy_final(variant, fuzzy) {
            push_if_valid(&final_swapped);
        }
    }
    targets.sort_unstable();
    targets.dedup();
    targets
}

fn swap_fuzzy_initial(syllable: &str, fuzzy: FuzzyPinyinConfig) -> Option<String> {
    if fuzzy.zh_z {
        if let Some(rest) = syllable.strip_prefix("zh") {
            return Some(format!("z{rest}"));
        }
        if let Some(rest) = syllable.strip_prefix('z') {
            return Some(format!("zh{rest}"));
        }
    }
    if fuzzy.ch_c {
        if let Some(rest) = syllable.strip_prefix("ch") {
            return Some(format!("c{rest}"));
        }
        if let Some(rest) = syllable.strip_prefix('c') {
            return Some(format!("ch{rest}"));
        }
    }
    if fuzzy.sh_s {
        if let Some(rest) = syllable.strip_prefix("sh") {
            return Some(format!("s{rest}"));
        }
        if let Some(rest) = syllable.strip_prefix('s') {
            return Some(format!("sh{rest}"));
        }
    }
    if fuzzy.n_l {
        if let Some(rest) = syllable.strip_prefix('n') {
            return Some(format!("l{rest}"));
        }
        if let Some(rest) = syllable.strip_prefix('l') {
            return Some(format!("n{rest}"));
        }
    }
    if fuzzy.f_h {
        if let Some(rest) = syllable.strip_prefix('f') {
            return Some(format!("h{rest}"));
        }
        if let Some(rest) = syllable.strip_prefix('h') {
            return Some(format!("f{rest}"));
        }
    }
    None
}

fn swap_fuzzy_final(syllable: &str, fuzzy: FuzzyPinyinConfig) -> Option<String> {
    if fuzzy.an_ang {
        if let Some(stem) = syllable.strip_suffix("ang") {
            return Some(format!("{stem}an"));
        }
        if let Some(stem) = syllable.strip_suffix("an") {
            return Some(format!("{stem}ang"));
        }
    }
    if fuzzy.en_eng {
        if let Some(stem) = syllable.strip_suffix("eng") {
            return Some(format!("{stem}en"));
        }
        if let Some(stem) = syllable.strip_suffix("en") {
            return Some(format!("{stem}eng"));
        }
    }
    if fuzzy.in_ing {
        if let Some(stem) = syllable.strip_suffix("ing") {
            return Some(format!("{stem}in"));
        }
        if let Some(stem) = syllable.strip_suffix("in") {
            return Some(format!("{stem}ing"));
        }
    }
    None
}
