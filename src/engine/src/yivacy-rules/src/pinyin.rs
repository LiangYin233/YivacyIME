#[derive(Clone, Copy)]
pub enum AbbreviationRule {
    FirstLetter,
    InitialPrefixes(&'static [&'static str]),
}

pub struct UvAliasRule {
    pub initials: &'static str,
    pub legacy_vowel: char,
    pub canonical_vowel: char,
    pub final_suffix: &'static str,
}

pub struct FinalSpellingDerivation {
    pub initials: &'static [&'static str],
    pub canonical_suffix: &'static str,
    pub misspellings: &'static [&'static str],
}

pub struct InitialSpellingDerivation {
    pub typed_initial: &'static str,
    pub canonical_initial: &'static str,
    pub finals: &'static [&'static str],
}

/// One omitted vowel recovered before a configured final spelling.
pub struct MissingVowelDerivation {
    pub initials: &'static str,
    pub misspelled_final: &'static str,
    pub canonical_finals: &'static [&'static str],
}

/// Full-Pinyin boundaries, aliases, segmentation, abbreviation, and correction rules.
#[derive(Clone, Copy)]
pub struct PinyinRuleSet {
    pub max_syllable_length: usize,
    pub default_correction_edits: u8,
    pub max_correction_edits: u8,
    pub max_code_length: usize,
    pub max_split_paths_per_offset: usize,
    pub syllable_separator: char,
    pub syllables: &'static [&'static str],
    pub initials: &'static [&'static str],
    pub erased_spellings: &'static [&'static str],
    pub abbreviations: &'static [AbbreviationRule],
    pub uv_aliases: &'static [UvAliasRule],
    pub final_spelling_derivations: &'static [FinalSpellingDerivation],
    pub initial_spelling_derivations: &'static [InitialSpellingDerivation],
    pub missing_vowel_derivations: &'static [MissingVowelDerivation],
    pub keyboard_rows: &'static [&'static [u8]],
    pub single_vowel_initials: &'static [&'static str],
    pub single_vowel_finals: &'static [&'static str],
    pub min_abbreviation_syllables: usize,
    pub max_abbreviation_syllables: usize,
}

pub const PINYIN_RULES: PinyinRuleSet = PinyinRuleSet {
    max_syllable_length: 6,
    default_correction_edits: 1,
    max_correction_edits: 2,
    max_code_length: 64,
    max_split_paths_per_offset: 256,
    syllable_separator: '\'',
    syllables: PINYIN_SYLLABLE_LIST,
    initials: PINYIN_INITIALS,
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
    final_spelling_derivations: FINAL_SPELLING_DERIVATIONS,
    initial_spelling_derivations: &[
        InitialSpellingDerivation {
            typed_initial: "hz",
            canonical_initial: "zh",
            finals: RETROFLEX_FINALS,
        },
        InitialSpellingDerivation {
            typed_initial: "hc",
            canonical_initial: "ch",
            finals: RETROFLEX_FINALS,
        },
        InitialSpellingDerivation {
            typed_initial: "hs",
            canonical_initial: "sh",
            finals: RETROFLEX_FINALS,
        },
    ],
    missing_vowel_derivations: &[MissingVowelDerivation {
        initials: "qwrtypsdfghjklzxcbnm",
        misspelled_final: "ng",
        canonical_finals: &["ang", "eng", "ing", "ong"],
    }],
    keyboard_rows: &[b"qwertyuiop", b"asdfghjkl", b"zxcvbnm"],
    single_vowel_initials: PINYIN_INITIALS,
    single_vowel_finals: &["a", "o", "e", "i", "u", "v"],
    min_abbreviation_syllables: 2,
    max_abbreviation_syllables: 8,
};

const PINYIN_SYLLABLE_LIST: &[&str] = &[
    "a", "ai", "an", "ang", "ao", "ba", "bai", "ban", "bang", "bao", "bei", "ben", "beng", "bi",
    "bian", "biao", "bie", "bin", "bing", "bo", "bu", "ca", "cai", "can", "cang", "cao", "ce",
    "cei", "cen", "ceng", "cha", "chai", "chan", "chang", "chao", "che", "chen", "cheng", "chi",
    "chong", "chou", "chu", "chua", "chuai", "chuan", "chuang", "chui", "chun", "chuo", "ci",
    "cong", "cou", "cu", "cuan", "cui", "cun", "cuo", "da", "dai", "dan", "dang", "dao", "de",
    "dei", "den", "deng", "di", "dia", "dian", "diao", "die", "din", "ding", "diu", "dong", "dou",
    "du", "duan", "dui", "dun", "duo", "e", "ei", "en", "eng", "er", "fa", "fan", "fang", "fei",
    "fen", "feng", "fiao", "fo", "fou", "fu", "ga", "gai", "gan", "gang", "gao", "ge", "gei",
    "gen", "geng", "gong", "gou", "gu", "gua", "guai", "guan", "guang", "gui", "gun", "guo", "ha",
    "hai", "han", "hang", "hao", "he", "hei", "hen", "heng", "hng", "hong", "hou", "hu", "hua",
    "huai", "huan", "huang", "hui", "hun", "huo", "ji", "jia", "jian", "jiang", "jiao", "jie",
    "jin", "jing", "jiong", "jiu", "ju", "juan", "jue", "jun", "ka", "kai", "kan", "kang", "kao",
    "ke", "kei", "ken", "keng", "kong", "kou", "ku", "kua", "kuai", "kuan", "kuang", "kui", "kun",
    "kuo", "la", "lai", "lan", "lang", "lao", "le", "lei", "len", "leng", "li", "lia", "lian",
    "liang", "liao", "lie", "lin", "ling", "liu", "lo", "long", "lou", "lu", "luan", "lue", "lun",
    "luo", "lv", "lve", "ma", "mai", "man", "mang", "mao", "me", "mei", "men", "meng", "mi",
    "mian", "miao", "mie", "min", "ming", "miu", "mo", "mou", "mu", "na", "nai", "nan", "nang",
    "nao", "ne", "nei", "nen", "neng", "ni", "nian", "niang", "niao", "nie", "nin", "ning", "niu",
    "nong", "nou", "nu", "nuan", "nue", "nun", "nuo", "nv", "nve", "o", "ou", "pa", "pai", "pan",
    "pang", "pao", "pei", "pen", "peng", "pi", "pian", "piao", "pie", "pin", "ping", "po", "pou",
    "pu", "qi", "qia", "qian", "qiang", "qiao", "qie", "qin", "qing", "qiong", "qiu", "qu", "quan",
    "que", "qun", "ran", "rang", "rao", "re", "ren", "reng", "ri", "rong", "rou", "ru", "ruan",
    "rui", "run", "ruo", "sa", "sai", "san", "sang", "sao", "se", "sen", "seng", "sha", "shai",
    "shan", "shang", "shao", "she", "shei", "shen", "sheng", "shi", "shou", "shu", "shua", "shuai",
    "shuan", "shuang", "shui", "shun", "shuo", "si", "song", "sou", "su", "suan", "sui", "sun",
    "suo", "ta", "tai", "tan", "tang", "tao", "te", "tei", "teng", "ti", "tian", "tiao", "tie",
    "ting", "tong", "tou", "tu", "tuan", "tui", "tun", "tuo", "wa", "wai", "wan", "wang", "wei",
    "wen", "weng", "wo", "wong", "wu", "xi", "xia", "xian", "xiang", "xiao", "xie", "xin", "xing",
    "xiong", "xiu", "xu", "xuan", "xue", "xun", "ya", "yan", "yang", "yao", "ye", "yi", "yin",
    "ying", "yo", "yong", "you", "yu", "yuan", "yue", "yun", "za", "zai", "zan", "zang", "zao",
    "ze", "zei", "zen", "zeng", "zha", "zhai", "zhan", "zhang", "zhao", "zhe", "zhei", "zhen",
    "zheng", "zhi", "zhong", "zhou", "zhu", "zhua", "zhuai", "zhuan", "zhuang", "zhui", "zhun",
    "zhuo", "zi", "zong", "zou", "zu", "zuan", "zui", "zun", "zuo",
];

const PINYIN_INITIALS: &[&str] = &[
    "zh", "ch", "sh", "b", "p", "m", "f", "d", "t", "n", "l", "g", "k", "h", "j", "q", "x", "r",
    "z", "c", "s", "y", "w",
];

const RETROFLEX_FINALS: &[&str] = &[
    "a", "e", "i", "u", "ai", "ei", "an", "en", "ou", "uo", "ua", "un", "ui", "uan", "uai", "uang",
    "ang", "eng", "ong",
];

// Active untoned typo derivations from Ice and Wanxiang, mapped back to the
// dictionary's canonical syllable spellings.
const FINAL_SPELLING_DERIVATIONS: &[FinalSpellingDerivation] = &[
    FinalSpellingDerivation {
        initials: &["z", "c", "s"],
        canonical_suffix: "ha",
        misspellings: &["ah"],
    },
    FinalSpellingDerivation {
        initials: &["z", "c", "s"],
        canonical_suffix: "he",
        misspellings: &["eh"],
    },
    FinalSpellingDerivation {
        initials: &["z", "c", "s"],
        canonical_suffix: "hi",
        misspellings: &["ih"],
    },
    FinalSpellingDerivation {
        initials: &["z", "c", "s"],
        canonical_suffix: "hu",
        misspellings: &["uh"],
    },
    FinalSpellingDerivation {
        initials: &["w", "g", "h", "k"],
        canonical_suffix: "ai",
        misspellings: &["ia"],
    },
    FinalSpellingDerivation {
        initials: &["q", "j", "x"],
        canonical_suffix: "ia",
        misspellings: &["ai"],
    },
    FinalSpellingDerivation {
        initials: &["w", "t", "f", "g", "h", "k", "z"],
        canonical_suffix: "ei",
        misspellings: &["ie"],
    },
    FinalSpellingDerivation {
        initials: &["j", "q", "x"],
        canonical_suffix: "ie",
        misspellings: &["ei"],
    },
    FinalSpellingDerivation {
        initials: &[
            "r", "t", "y", "p", "s", "d", "g", "h", "k", "l", "z", "c", "b", "n", "m",
        ],
        canonical_suffix: "ao",
        misspellings: &["oa"],
    },
    FinalSpellingDerivation {
        initials: &["y", "p", "f", "m"],
        canonical_suffix: "ou",
        misspellings: &["uo"],
    },
    FinalSpellingDerivation {
        initials: &[
            "w", "r", "t", "y", "p", "s", "d", "f", "g", "h", "k", "l", "z", "c", "b", "n", "m",
        ],
        canonical_suffix: "ang",
        misspellings: &["nag", "agn"],
    },
    FinalSpellingDerivation {
        initials: &[
            "w", "r", "t", "p", "s", "d", "f", "g", "h", "k", "l", "z", "c", "b", "n", "m",
        ],
        canonical_suffix: "eng",
        misspellings: &["wng", "neg", "egn"],
    },
    FinalSpellingDerivation {
        initials: &["q", "t", "y", "p", "d", "j", "l", "x", "b", "n", "m"],
        canonical_suffix: "ing",
        misspellings: &["nig", "ign"],
    },
    FinalSpellingDerivation {
        initials: &["r", "t", "y", "s", "d", "g", "h", "k", "l", "z", "c", "n"],
        canonical_suffix: "ong",
        misspellings: &["nog", "ogn"],
    },
    FinalSpellingDerivation {
        initials: &["q", "t", "p", "d", "j", "l", "x", "b", "n", "m"],
        canonical_suffix: "iao",
        misspellings: &["ioa", "oia"],
    },
    FinalSpellingDerivation {
        initials: &["r", "t", "s", "g", "h", "k", "z", "c"],
        canonical_suffix: "ui",
        misspellings: &["iu"],
    },
    FinalSpellingDerivation {
        initials: &["q", "j", "l", "x", "n", "m"],
        canonical_suffix: "iu",
        misspellings: &["ui"],
    },
    FinalSpellingDerivation {
        initials: &["q", "j", "l", "x", "n"],
        canonical_suffix: "iang",
        misspellings: &["aing", "inag"],
    },
    FinalSpellingDerivation {
        initials: &["g", "k", "h", "zh", "sh"],
        canonical_suffix: "ua",
        misspellings: &["au"],
    },
    FinalSpellingDerivation {
        initials: &["g", "h", "k", "zh", "ch", "sh"],
        canonical_suffix: "uai",
        misspellings: &["aui", "uia"],
    },
    FinalSpellingDerivation {
        initials: &[
            "q", "r", "t", "y", "s", "d", "g", "h", "j", "k", "l", "z", "x", "c",
        ],
        canonical_suffix: "un",
        misspellings: &["nu"],
    },
    FinalSpellingDerivation {
        initials: &["n", "l", "y", "j", "q", "x"],
        canonical_suffix: "ue",
        misspellings: &["eu"],
    },
    FinalSpellingDerivation {
        initials: &["g", "h", "k", "zh", "ch", "sh"],
        canonical_suffix: "uang",
        misspellings: &["aung", "uagn", "unag", "augn"],
    },
    FinalSpellingDerivation {
        initials: &["j", "q", "x"],
        canonical_suffix: "iong",
        misspellings: &["inog", "oing", "iogn", "oign"],
    },
    FinalSpellingDerivation {
        initials: PINYIN_INITIALS,
        canonical_suffix: "ong",
        misspellings: &["on"],
    },
    FinalSpellingDerivation {
        initials: &["t", "l"],
        canonical_suffix: "eng",
        misspellings: &["en"],
    },
];
