macro_rules! dictionary_tests {
    (dictionary) => {
use super::{DictionaryEntry, MemoryDictionary, PinyinCodeMatch, SpellingCodeMatch};
use super::image::{
    align_to_eight, row_order, section, table, DATA_START, EMPTY_ID, HEADER_SIZE,
    NODE_LABEL_OFFSET, NODE_SIZE, SECTION_COUNT, SECTION_ENTRY_SIZE,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use yivacy_pinyin::{
    flatten_code, is_erased_spelling, is_pinyin_syllable, PinyinGraph, SpellingRules,
};
use yivacy_rules::RankingParameters;
use yivacy_types::ErrorCode;

fn match_spelling(
    dictionary: &MemoryDictionary,
    spelling: &str,
    rules: &SpellingRules,
    max_states: usize,
    limit: usize,
) -> Vec<SpellingCodeMatch> {
    dictionary
        .codes_matching_spelling(spelling, rules, max_states, limit, None)
        .unwrap()
}

fn match_graph(
    dictionary: &MemoryDictionary,
    graph: &PinyinGraph,
    max_edits: u8,
    max_states: usize,
    limit: usize,
) -> Vec<PinyinCodeMatch> {
    dictionary
        .codes_matching_pinyin_graph(graph, max_edits, max_states, limit, None, None)
        .unwrap()
        .0
}

#[test]
fn duplicate_entries_merge_by_max_and_sort_deterministically() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("词", ["ci"], 1),
        DictionaryEntry::from_syllables("字", ["ci"], 3),
        DictionaryEntry::from_syllables("词", ["ci"], 5),
    ]);
    let mut rows = dictionary.lookup("ci", 10);
    let first = rows.next().unwrap();
    assert_eq!(first.text(), "词");
    assert_eq!(first.weight(), 5);
    assert_eq!(dictionary.candidate_count(), 2);
}

#[test]
fn lexical_prefix_blocks_preserve_code_order_and_clip_duplicate_keys() {
    let dictionary = MemoryDictionary::new(
        [
            DictionaryEntry::from_syllables("先", ["xian"], 100),
            DictionaryEntry::from_syllables("西安", ["xi", "an"], 90),
            DictionaryEntry::from_literal_code("前界", "xb", 120),
            DictionaryEntry::from_literal_code("后界", "xo", 130),
            DictionaryEntry::from_literal_code("零权", "xianx", 0),
        ]
        .into_iter()
        .chain((0..133).map(|index| {
            DictionaryEntry::from_literal_code(format!("零{index}"), "xian", 10)
        })),
    );
    let root = dictionary.prefix_index_root().unwrap();
    let mut pending = vec![root];
    let mut leaves = Vec::new();
    while let Some(node) = pending.pop() {
        if let Some([left, right]) = node.children() {
            pending.extend([right, left]);
        } else {
            assert!(node.rows(node.key_range()).count() <= 64);
            leaves.push(node);
        }
    }
    assert_eq!(leaves.len(), 3);
    for (prefix, exact) in [("xi", false), ("xian", true), ("xo", true), ("xz", false)] {
        assert_eq!(dictionary.has_code_with_prefix(prefix), prefix != "xz");
        let range = if exact {
            dictionary.exact_code_range(prefix)
        } else {
            dictionary.prefix_code_range(prefix)
        };
        let actual = leaves
            .iter()
            .flat_map(|node| node.rows(range.clone()).map(|row| row.identity()))
            .collect::<Vec<_>>();
        let expected: Vec<_> = if exact {
            dictionary.lookup(prefix, usize::MAX).map(|row| row.identity()).collect()
        } else {
            (0..dictionary.key_count())
                .filter(|&key_id| dictionary.key_code(key_id as u32).starts_with(prefix))
                .flat_map(|key_id| {
                    dictionary
                        .lookup_key(key_id as u32, usize::MAX)
                        .map(|row| row.identity())
                })
                .collect()
        };
        assert_eq!(actual, expected, "prefix {prefix:?}");
    }
    let summary = root.summary();
    assert!(summary.contains_single);
    let words = summary.words.unwrap();
    assert!(words.has_zero_weight);
    assert_eq!(words.max_weight, 130);
    assert_eq!(words.min_code_len, 2);
}

#[test]
fn dictionary_compilation_counts_unicode_characters_in_each_entry() {
    assert!(MemoryDictionary::try_new([DictionaryEntry::from_literal_code(
        "😀".repeat(256),
        "ci",
        1,
    )])
    .is_ok());
    assert_eq!(
        MemoryDictionary::try_new([DictionaryEntry::from_literal_code(
            "a".repeat(257),
            "ci",
            1,
        )])
        .err()
        .map(|error| error.code()),
        Some(ErrorCode::Parse)
    );
}

#[test]
fn spelling_index_matches_arbitrary_mixes_and_both_retroflex_initial_forms() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("今天吃什么", ["jin", "tian", "chi", "shen", "me"], 10),
        DictionaryEntry::from_syllables("当年也是", ["dang", "nian", "ye", "shi"], 20),
        DictionaryEntry::from_syllables("智慧", ["zhi", "hui"], 30),
        DictionaryEntry::from_syllables("吃饭", ["chi", "fan"], 40),
        DictionaryEntry::from_syllables("城市", ["cheng", "shi"], 50),
    ]);

    let rules = SpellingRules::default();
    let mixed = match_spelling(&dictionary, "jtchishenme", &rules, 4_096, 64);
    assert!(mixed.iter().any(|matched| {
        dictionary.key_code(matched.key_id) == "jintianchishenme" && matched.omitted_letters == 5
    }));
    let initials = match_spelling(&dictionary, "dnys", &rules, 4_096, 64);
    assert!(initials
        .iter()
        .any(|matched| dictionary.key_code(matched.key_id) == "dangnianyeshi"));

    let single_letter = match_spelling(&dictionary, "zh", &rules, 4_096, 64);
    let digraph = match_spelling(&dictionary, "zhh", &rules, 4_096, 64);
    let ch_digraph = match_spelling(&dictionary, "chf", &rules, 4_096, 64);
    let retroflex_initials = match_spelling(&dictionary, "chsh", &rules, 4_096, 64);
    assert!(single_letter
        .iter()
        .any(|matched| dictionary.key_code(matched.key_id) == "zhihui"));
    assert!(digraph
        .iter()
        .any(|matched| dictionary.key_code(matched.key_id) == "zhihui"));
    assert!(ch_digraph
        .iter()
        .any(|matched| dictionary.key_code(matched.key_id) == "chifan"));
    assert!(digraph
        .iter()
        .all(|matched| dictionary.key_code(matched.key_id) != "chifan"));
    assert!(retroflex_initials
        .iter()
        .any(|matched| dictionary.key_code(matched.key_id) == "chengshi"));
}

#[test]
fn configured_abbreviations_control_both_index_and_graph_matches() {
    use yivacy_rules::{AbbreviationConfig, EngineParameters};
    for first_letter in [false, true] {
        for retroflex in [false, true] {
            let mut parameters = EngineParameters::default();
            parameters.pinyin.abbreviations.clear();
            if first_letter {
                parameters
                    .pinyin
                    .abbreviations
                    .push(AbbreviationConfig::FirstLetter);
            }
            if retroflex {
                parameters
                    .pinyin
                    .abbreviations
                    .push(AbbreviationConfig::InitialPrefixes {
                        prefixes: ["zh", "ch", "sh"].map(str::to_owned).to_vec(),
                    });
            }
            let rules = Arc::new(SpellingRules::new(&parameters));
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 10),
                DictionaryEntry::from_syllables("招商", ["zhao", "shang"], 10),
            ]);
            for (input, expected, enabled) in [
                ("nihao", "nihao", true),
                ("nh", "nihao", first_letter),
                ("zhsh", "zhaoshang", retroflex),
            ] {
                assert_eq!(
                    if input == expected {
                        dictionary.lookup(input, 64).next().is_some()
                    } else {
                        match_spelling(&dictionary, input, &rules, 4096, 64)
                            .iter()
                            .any(|matched| dictionary.key_code(matched.key_id) == expected)
                    },
                    enabled,
                    "index: {input}, first={first_letter}, retroflex={retroflex}",
                );
                let graph = PinyinGraph::new_incremental_with_rules(
                    input,
                    0,
                    None,
                    Arc::clone(&rules),
                );
                assert_eq!(
                    match_graph(&dictionary, &graph, 0, 512, 64)
                        .iter()
                        .any(|matched| matched.code == expected && matched.end == input.len()),
                    enabled,
                    "graph: {input}, first={first_letter}, retroflex={retroflex}",
                );
            }
        }
    }
}

#[test]
fn spelling_index_reports_fixed_abbreviation_costs_matching_graph_paths() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("今天吃什么", ["jin", "tian", "chi", "shen", "me"], 10),
        DictionaryEntry::from_syllables("智", ["zhi"], 20),
        DictionaryEntry::from_syllables("庄", ["zhuang"], 15),
        DictionaryEntry::from_syllables("智慧", ["zhi", "hui"], 30),
    ]);

    let rules = SpellingRules::default();
    let mixed = match_spelling(&dictionary, "jtchishenme", &rules, 4_096, 64)
        .into_iter()
        .find(|matched| dictionary.key_code(matched.key_id) == "jintianchishenme")
        .expect("mixed full and abbreviated spelling should match");
    assert_eq!(mixed.omitted_letters, 5);
    assert_eq!(mixed.match_penalty, 2 * RankingParameters::DEFAULT.spelling_abbreviation_penalty_q16);

    let graph = PinyinGraph::new("jtchishenme", 0);
    let graph_match = match_graph(&dictionary, &graph, 0, 512, 64)
        .into_iter()
        .find(|matched| matched.code == dictionary.key_code(mixed.key_id) && matched.start == 0)
        .expect("the graph should reach the same reading");
    assert_eq!(graph_match.match_penalty, mixed.match_penalty);

    let short = match_spelling(&dictionary, "z", &rules, 4_096, 64)
        .into_iter()
        .filter(|matched| {
            let code = dictionary.key_code(matched.key_id);
            code == "zhi" || code == "zhuang"
        })
        .collect::<Vec<_>>();
    assert_eq!(short.len(), 2);
    assert!(short
        .iter()
        .all(|matched| { matched.match_penalty == RankingParameters::DEFAULT.spelling_abbreviation_penalty_q16 }));

    let retroflex = match_spelling(&dictionary, "zhh", &rules, 4_096, 64)
        .into_iter()
        .find(|matched| dictionary.key_code(matched.key_id) == "zhihui")
        .expect("zh and h should remain valid abbreviated initials");
    assert_eq!(retroflex.omitted_letters, 3);
    assert_eq!(
        retroflex.match_penalty,
        2 * RankingParameters::DEFAULT.spelling_abbreviation_penalty_q16
    );
}

#[test]
fn high_weight_deep_spelling_survives_the_bounded_initial_search() {
    let initials_j = [
        "ji", "jia", "jian", "jiang", "jiao", "jie", "jin", "jing", "jiong", "jiu", "ju", "juan",
        "jue", "jun",
    ];
    let initials_n = [
        "na", "nai", "nan", "nang", "nao", "ne", "nei", "nen", "neng", "ni", "nian", "niang",
        "niao", "nie", "nin", "ning", "niu", "nong", "nou", "nu",
    ];
    let initials_h = [
        "ha", "hai", "han", "hang", "hao", "he", "hei", "hen", "heng", "hng", "hong", "hou", "hu",
        "hua", "huai", "huan", "huang", "hui", "hun", "huo",
    ];
    let mut entries = Vec::with_capacity(14 * 20 * 20);
    for (j_index, j) in initials_j.iter().enumerate() {
        for (n_index, n) in initials_n.iter().enumerate() {
            for (h_index, h) in initials_h.iter().enumerate() {
                let is_target = (*j, *n, *h) == ("ji", "na", "ha");
                let weight = if is_target { 1_000_000 } else { 100 };
                entries.push(DictionaryEntry::from_syllables(
                    format!("候选{j_index}-{n_index}-{h_index}"),
                    [*j, *n, *h, "shi"],
                    weight,
                ));
            }
        }
    }
    let dictionary = MemoryDictionary::new(entries);
    assert_eq!(dictionary.candidate_count(), 14 * 20 * 20);

    let rules = SpellingRules::default();
    let spelling_matches = match_spelling(&dictionary, "jnhs", &rules, 4_096, 10_000);
    let target = spelling_matches
        .iter()
        .find(|matched| dictionary.key_code(matched.key_id) == "jinahashi")
        .expect("the highest-weight full spelling path should survive the state budget");
    assert_eq!(
        dictionary.key_code(spelling_matches[0].key_id),
        dictionary.key_code(target.key_id)
    );
    let target_syllables: Vec<_> = dictionary.key_syllables(target.key_id).collect();
    assert_eq!(target_syllables, ["ji", "na", "ha", "shi"]);
    assert_eq!(target.match_penalty, 4 * RankingParameters::DEFAULT.spelling_abbreviation_penalty_q16);

    let graph = PinyinGraph::new("jnhs", 0);
    let graph_matches = match_graph(&dictionary, &graph, 0, 4_096, 10_000);
    let graph_target = graph_matches
        .iter()
        .find(|matched| {
            matched.start == 0
                && matched.end == graph.input_len()
                && matched.code == dictionary.key_code(target.key_id)
                && !matched.is_partial
        })
        .expect("the complete graph path should also survive the state budget");
    assert_eq!(graph_target.syllables, ["ji", "na", "ha", "shi"]);
    assert_eq!(graph_target.match_penalty, target.match_penalty);
}

#[test]
fn ambiguous_full_pinyin_codes_are_indexed_for_each_abbreviation_split() {
    let dictionary =
        MemoryDictionary::new([DictionaryEntry::from_syllables("西安", ["xi", "an"], 10)]);

    let rules = SpellingRules::default();
    for spelling in ["xa", "xan"] {
        assert!(
            match_spelling(&dictionary, spelling, &rules, 4_096, 64)
                .iter()
                .any(|matched| dictionary.key_code(matched.key_id) == "xian"),
            "{spelling}"
        );
    }
}

#[test]
fn rime_erased_codes_are_omitted_and_u_v_alias_rows_are_canonicalized() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_literal_code("噷", "hm", 100),
        DictionaryEntry::from_literal_code("呣", "m", 100),
        DictionaryEntry::from_literal_code("嗯", "n", 100),
        DictionaryEntry::from_literal_code("嗯", "ng", 100),
        DictionaryEntry::from_syllables("去", ["qu"], 20),
        DictionaryEntry::from_syllables("女", ["nve"], 10),
        DictionaryEntry::from_syllables("剧女", ["ju", "nve"], 5),
    ]);

    for code in ["hm", "m", "n", "ng"] {
        assert!(dictionary.lookup(code, 8).next().is_none(), "{code}");
    }
    assert_eq!(dictionary.lookup("qu", 8).next().unwrap().text(), "去");
    assert_eq!(dictionary.lookup("nve", 8).next().unwrap().text(), "女");
    assert_eq!(dictionary.lookup("junve", 8).next().unwrap().text(), "剧女");
}

#[test]
fn spelling_index_respects_query_state_budget() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("今天吃什么", ["jin", "tian", "chi", "shen", "me"], 10),
        DictionaryEntry::from_syllables("当年也是", ["dang", "nian", "ye", "shi"], 20),
    ]);
    let rules = SpellingRules::default();
    assert!(match_spelling(&dictionary, "jtchishenme", &rules, 0, 64).is_empty());
    assert!(match_spelling(&dictionary, "jtchishenme", &rules, 1, 64).is_empty());
}

#[test]
fn incremental_pinyin_reuses_a_closed_start_and_remerges_global_top_k() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("你", ["ni"], 10),
        DictionaryEntry::from_syllables("好", ["hao"], 10_000),
    ]);
    let before = "ni".repeat(12);
    let after = format!("{before}hao");
    let old_graph = PinyinGraph::new(&before, 0);
    let (old_matches, old_cache) = dictionary
        .codes_matching_pinyin_graph(&old_graph, 0, 128, 1, None, None)
        .unwrap();
    let new_graph = PinyinGraph::new_incremental(&after, 0, Some(&old_graph));
    let (incremental, new_cache) = dictionary
        .codes_matching_pinyin_graph(&new_graph, 0, 128, 1, Some(&old_cache), None)
        .unwrap();
    let cold_graph = PinyinGraph::new(&after, 0);
    let cold = match_graph(&dictionary, &cold_graph, 0, 128, 1);

    assert_eq!(incremental, cold);
    assert_eq!(old_matches[0].code, "ni");
    assert_eq!(incremental[0].code, "hao");
    assert_eq!(incremental[0].start, before.len());
    assert!(old_cache.shares_start_with(&new_cache, 0));
}

#[test]
fn abbreviation_code_limit_retains_high_frequency_long_spellings() {
    let mut entries = Vec::new();
    for first in [
        "za", "zai", "zan", "zang", "zao", "ze", "zei", "zen", "zeng", "zi",
    ] {
        for second in ["ga", "gai", "gan", "gang", "gao", "ge", "gen", "gu"] {
            let code = format!("{first}{second}");
            entries.push(DictionaryEntry::from_syllables(
                code.clone(),
                [first, second],
                1,
            ));
        }
    }
    entries.push(DictionaryEntry::from_syllables(
        "中国",
        ["zhong", "guo"],
        10_000,
    ));
    let dictionary = MemoryDictionary::new(entries);

    let rules = SpellingRules::default();
    let matches = match_spelling(&dictionary, "zg", &rules, 4_096, 64);
    assert_eq!(matches.len(), 64);
    assert_eq!(dictionary.key_code(matches[0].key_id), "zhongguo");
}

#[test]
fn pinyin_graph_intersects_dictionary_codes_and_preserves_raw_ranges() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("先", ["xian"], 20),
        DictionaryEntry::from_syllables("西安", ["xi", "an"], 10),
        DictionaryEntry::from_syllables("是", ["shi"], 20),
        DictionaryEntry::from_syllables("智", ["zhi"], 30),
    ]);
    let exact_graph = PinyinGraph::new("xian", 0);
    assert!(match_graph(&dictionary, &exact_graph, 0, 128, 32)
        .iter()
        .any(|matched| matched.start == 0
            && matched.end == 4
            && matched.code == "xian"
            && matched.syllables == ["xian"]
            && matched.correction_edits == 0));

    let separated_graph = PinyinGraph::new("xi'an", 0);
    let separated_matches = match_graph(&dictionary, &separated_graph, 0, 128, 32);
    assert!(separated_matches.iter().any(|matched| matched.start == 0
        && matched.end == 5
        && matched.code == "xian"
        && matched.syllables == ["xi", "an"]
        && matched.correction_edits == 0));
    assert!(!separated_matches.iter().any(|matched| matched.start == 0
        && matched.end == separated_graph.input_len()
        && matched.code == "xian"
        && matched.syllables == ["xian"]));
    assert_eq!(
        dictionary
            .lookup_edge("xian", Some(&["xi".to_owned(), "an".to_owned()]), 8)
            .map(|entry| entry.text())
            .collect::<Vec<_>>(),
        vec!["西安"]
    );

    let trailing_separator = PinyinGraph::new("xian'", 0);
    assert!(match_graph(&dictionary, &trailing_separator, 0, 128, 32)
        .iter()
        .any(|matched| matched.start == 0 && matched.end == 5 && matched.code == "xian"));

    let correction_graph = PinyinGraph::new("sji", 1);
    assert!(match_graph(&dictionary, &correction_graph, 1, 128, 32)
        .iter()
        .any(|matched| matched.start == 0
            && matched.end == 3
            && matched.code == "shi"
            && matched.correction_edits == 1));
    assert!(!match_graph(&dictionary, &correction_graph, 0, 128, 32)
        .iter()
        .any(|matched| matched.start == 0
            && matched.end == correction_graph.input_len()
            && matched.code == "shi"));

    let derived_graph = PinyinGraph::new("hzi", 1);
    assert!(match_graph(&dictionary, &derived_graph, 1, 128, 32)
        .iter()
        .any(|matched| matched.code == "zhi" && matched.correction_edits == 1));
}

#[test]
fn pinyin_graph_match_uses_the_maximum_weight_for_each_reading() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("先", ["xian"], 10),
        DictionaryEntry::from_syllables("西安", ["xi", "an"], 900),
    ]);
    let graph = PinyinGraph::new("xian", 0);

    let matches = match_graph(&dictionary, &graph, 0, 128, 16);
    assert_eq!(matches[0].syllables, ["xi", "an"]);
    assert_eq!(matches[0].code, "xian");
    assert_eq!(matches[0].end, graph.input_len());
}

#[test]
fn authoritative_syllable_boundaries_are_not_rewritten_as_uv_aliases() {
    let dictionary =
        MemoryDictionary::new([DictionaryEntry::from_syllables("卢尔", ["lu", "er"], 10)]);

    assert_eq!(dictionary.candidate_count(), 1);
    let graph = PinyinGraph::new("lu'er", 0);
    assert!(match_graph(&dictionary, &graph, 0, 128, 16)
        .iter()
        .any(|matched| matched.code == "luer"
            && matched.syllables == ["lu", "er"]
            && matched.end == graph.input_len()));
}

#[test]
fn cloned_images_share_owner_identity_and_retain_the_backing() {
    let dictionary =
        MemoryDictionary::new([DictionaryEntry::from_syllables("你好", ["ni", "hao"], 9)]);
    assert_eq!(dictionary.backing_strong_count(), 1);
    let clone = dictionary.clone();
    assert_eq!(dictionary.backing_strong_count(), 2);
    let independent = MemoryDictionary::from_bytes(dictionary.to_image_bytes().to_vec())
        .expect("the same bytes can have a distinct image owner");

    assert_eq!(dictionary.owner_id(), clone.owner_id());
    assert_ne!(dictionary.owner_id(), independent.owner_id());
    let identity = dictionary.lookup("nihao", 1).next().unwrap().identity();
    assert_eq!(
        identity,
        clone.lookup("nihao", 1).next().unwrap().identity()
    );
    assert_ne!(
        identity,
        independent.lookup("nihao", 1).next().unwrap().identity()
    );
    drop(dictionary);
    assert_eq!(clone.backing_strong_count(), 1);
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

fn write_u16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn write_u32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_u24(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 3].copy_from_slice(&value.to_le_bytes()[..3]);
}

fn section_range(bytes: &[u8], section_index: usize) -> (usize, usize) {
    let length = |index: usize| read_u32(bytes, HEADER_SIZE + index * SECTION_ENTRY_SIZE) as usize;
    let offset = (0..section_index).fold(DATA_START, |offset, index| {
        align_to_eight(offset + length(index))
    });
    (offset, length(section_index))
}

fn assert_corrupt_image(bytes: Vec<u8>) {
    assert_eq!(
        MemoryDictionary::from_bytes(bytes)
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::CorruptPack)
    );
}

fn corruption_fixture() -> MemoryDictionary {
    MemoryDictionary::new([
        DictionaryEntry::from_syllables("你", ["ni"], 20),
        DictionaryEntry::from_syllables("你好", ["ni", "hao"], 10),
        DictionaryEntry::from_literal_code("快捷", "@shortcut", 2),
    ])
}

#[test]
fn compiler_preserves_image_invariants() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("先", ["xian"], 20),
        DictionaryEntry::from_syllables("西安", ["xi", "an"], 900),
        DictionaryEntry::from_literal_code("鲜", "xian", 500),
        DictionaryEntry::from_literal_code("字", "ci", 10),
        DictionaryEntry::from_literal_code("词", "ci", 10),
        DictionaryEntry::from_literal_code("次", "ci", 5),
        DictionaryEntry::from_syllables("你好", ["ni", "hao"], 100),
    ]);
    let layout = dictionary.layout;
    let bytes = dictionary.bytes();

    // Syllables are valid pinyin syllables in strictly ascending order.
    let mut prev_syllable: Option<&str> = None;
    for index in 0..layout.syllable_count {
        let syllable = dictionary.syllable_text(index);
        assert!(is_pinyin_syllable(syllable), "invalid syllable {syllable:?}");
        if let Some(prev) = prev_syllable {
            assert!(prev < syllable, "syllables out of order: {prev:?} >= {syllable:?}");
        }
        prev_syllable = Some(syllable);
    }

    // Keys are globally ordered by (code, syllables); rows within each key follow strict row_order.
    let mut reading_keys = Vec::new();
    let mut prev_key: Option<(&str, Vec<&str>)> = None;
    let mut max_reading_weight = 0i32;
    for key_id in 0..dictionary.key_count() {
        let key = key_id as u32;
        let code = dictionary.key_code(key);
        assert!(!code.is_empty());
        assert_eq!(flatten_code(code), code);
        assert!(!is_erased_spelling(code));
        let syllables: Vec<_> = dictionary.key_syllables(key).collect();
        if dictionary.key_is_authoritative(key) {
            assert!(!syllables.is_empty());
            assert_eq!(syllables.concat(), code);
            reading_keys.push(key_id);
            max_reading_weight = max_reading_weight.max(dictionary.key_max_weight(key));
        } else {
            assert!(syllables.is_empty());
        }
        if let Some((prev_code, prev_syls)) = prev_key {
            assert!(
                (prev_code, prev_syls.as_slice()) < (code, syllables.as_slice()),
                "keys out of order"
            );
        }
        prev_key = Some((code, syllables));

        let mut prev_row: Option<(i32, &[u8])> = None;
        for row_id in dictionary.key_rows(key) {
            let text = dictionary.row_text(row_id).as_bytes();
            let weight = dictionary.row_weight(row_id);
            if let Some(prev) = prev_row {
                assert!(row_order(prev, (weight, text)).is_lt(), "rows out of order");
            }
            prev_row = Some((weight, text));
        }
    }

    // Trie has max_weight monotonicity, sorted child labels, and 1-to-1 reading terminals.
    assert_eq!(dictionary.node(0).max_weight, max_reading_weight);
    let mut seen_readings = vec![false; dictionary.key_count()];
    for node_index in 0..layout.spelling_node_count {
        let node = dictionary.node(node_index);
        if node.terminal_id != EMPTY_ID {
            let tid = node.terminal_id as usize;
            assert!(dictionary.key_is_authoritative(node.terminal_id));
            assert!(!seen_readings[tid], "duplicate terminal for key {tid}");
            seen_readings[tid] = true;
            assert!(node.max_weight >= dictionary.key_max_weight(node.terminal_id));
        }
        let mut prev_symbol = None;
        for child_idx in node.child_start..node.child_start + node.child_count {
            let child = dictionary.node(child_idx);
            assert!(node.max_weight >= child.max_weight);
            let sym = layout.u16_at(bytes, section::SPELLING_LABELS, child.label_start);
            if let Some(prev) = prev_symbol {
                assert!(prev < sym, "trie children not strictly ordered");
            }
            prev_symbol = Some(sym);
        }
    }
    for key_id in reading_keys {
        assert!(seen_readings[key_id], "reading {key_id} missing trie terminal");
    }
    // Literal rows in code "xian" exist separately from authoritative reading "xian".
    let literal_count = layout.item_count(table::KEY_CODES.offsets, 4) - 1;
    assert_eq!(literal_count, dictionary.key_count());
}

#[test]
fn image_rejects_corrupt_offsets_and_references() {
    let image = corruption_fixture().to_image_bytes().to_vec();
    for section_index in [
        section::KEY_ROW_OFFSETS,
        section::KEY_SYLLABLE_OFFSETS,
        section::SYLLABLE_OFFSETS,
        section::KEY_CODE_OFFSETS,
        section::ROW_TEXT_OFFSETS,
    ] {
        let mut corrupted = image.clone();
        let (start, _) = section_range(&image, section_index);
        write_u32(&mut corrupted, start, u32::MAX);
        assert_corrupt_image(corrupted);
    }

    let mut invalid_syllable_id = image.clone();
    let (syllable_ids, _) = section_range(&image, section::KEY_SYLLABLE_IDS);
    write_u16(&mut invalid_syllable_id, syllable_ids, u16::MAX);
    assert_corrupt_image(invalid_syllable_id);

    let mut invalid_child_range = image.clone();
    let (nodes, _) = section_range(&image, section::SPELLING_NODES);
    write_u24(&mut invalid_child_range, nodes, 0x00ff_ffff);
    assert_corrupt_image(invalid_child_range);

    let mut disconnected_trie = image.clone();
    write_u16(&mut disconnected_trie, nodes + 3, 0);
    assert_corrupt_image(disconnected_trie);

    let mut invalid_spelling_label = image.clone();
    let (labels, _) = section_range(&image, section::SPELLING_LABELS);
    write_u16(&mut invalid_spelling_label, labels, u16::MAX);
    assert_corrupt_image(invalid_spelling_label);
}

#[test]
fn image_rejects_invalid_child_label_offset() {
    let dictionary = MemoryDictionary::new([DictionaryEntry::from_syllables("你", ["ni"], 1)]);
    let mut invalid = dictionary.to_image_bytes().to_vec();
    let (nodes, _) = section_range(&invalid, section::SPELLING_NODES);
    let first_child = (read_u32(&invalid, nodes) & 0x00ff_ffff) as usize;
    let label_offset = nodes + first_child * NODE_SIZE + NODE_LABEL_OFFSET;
    invalid[label_offset..label_offset + 3].fill(0xff);

    assert_corrupt_image(invalid);
}

#[test]
fn image_round_trips_through_the_header() {
    let dictionary = corruption_fixture();
    let image = dictionary.to_image_bytes().to_vec();
    assert_eq!(&image[..4], b"YVDI");
    assert_eq!(SECTION_ENTRY_SIZE, 4);
    assert_eq!(
        align_to_eight(HEADER_SIZE + SECTION_COUNT * SECTION_ENTRY_SIZE),
        DATA_START
    );
    assert_eq!(DATA_START % 8, 0);

    let parsed = MemoryDictionary::from_bytes(image).expect("a fresh image should parse");
    assert_eq!(parsed, dictionary);
    assert_eq!(parsed.candidate_count(), dictionary.candidate_count());
    assert_eq!(parsed.entries().count(), dictionary.candidate_count());
}

#[test]
fn image_rejects_corrupt_magic() {
    let image = corruption_fixture().to_image_bytes().to_vec();

    let mut corrupt_magic = image.clone();
    corrupt_magic[0] = b'X';
    assert_corrupt_image(corrupt_magic);

    let mut legacy_magic = image;
    legacy_magic[..4].copy_from_slice(b"YDI1");
    assert_corrupt_image(legacy_magic);
}

#[test]
fn image_rejects_a_truncated_section_table() {
    let image = corruption_fixture().to_image_bytes().to_vec();
    assert_corrupt_image(image[..HEADER_SIZE].to_vec());
    assert_corrupt_image(image[..HEADER_SIZE + SECTION_ENTRY_SIZE].to_vec());
    assert_corrupt_image(image[..DATA_START - 1].to_vec());
}

fn temporary_image_path(label: &str) -> std::path::PathBuf {
    static NEXT_IMAGE: AtomicU64 = AtomicU64::new(1);
    std::env::temp_dir().join(format!(
        "yivacy-image-{label}-{}-{}.bin",
        std::process::id(),
        NEXT_IMAGE.fetch_add(1, Ordering::Relaxed)
    ))
}

#[test]
fn mapped_image_file_loads_the_whole_file_as_the_image() {
    let path = temporary_image_path("mapped");
    let dictionary = corruption_fixture();
    std::fs::write(&path, dictionary.to_image_bytes()).expect("image fixture should write");

    let mapped = crate::load_image_file(&path).expect("mapped image should load");
    assert_eq!(mapped, dictionary);
    assert_eq!(mapped.to_image_bytes(), dictionary.to_image_bytes());
    assert_eq!(mapped.lookup("nihao", 8).next().unwrap().text(), "你好");
    drop(mapped);
    let _ = std::fs::remove_file(path);
}

#[test]
fn mapped_image_file_rejects_missing_and_truncated_files() {
    let missing = temporary_image_path("missing");
    assert_eq!(
        crate::load_image_file(&missing)
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::Io)
    );

    let path = temporary_image_path("truncated");
    std::fs::write(&path, b"YVDI").expect("truncated fixture should write");
    assert_eq!(
        crate::load_image_file(&path)
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::CorruptPack)
    );
    let _ = std::fs::remove_file(path);
}

    };
}
