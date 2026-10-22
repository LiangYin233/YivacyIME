use super::{
    decode_jsonl_entries, new_entry_owner_id, DictionaryBacking, DictionaryEntry, EntryIdentity,
    MemoryDictionary,
};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use yivacy_pinyin::{PinyinGraph, SPELLING_ABBREVIATION_PENALTY_Q16};
use yivacy_types::ErrorCode;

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
fn spelling_index_matches_arbitrary_mixes_and_both_retroflex_initial_forms() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("今天吃什么", ["jin", "tian", "chi", "shen", "me"], 10),
        DictionaryEntry::from_syllables("当年也是", ["dang", "nian", "ye", "shi"], 20),
        DictionaryEntry::from_syllables("智慧", ["zhi", "hui"], 30),
        DictionaryEntry::from_syllables("吃饭", ["chi", "fan"], 40),
        DictionaryEntry::from_syllables("城市", ["cheng", "shi"], 50),
    ]);

    let mixed = dictionary.codes_matching_spelling("jtchishenme", 4_096, 64);
    assert!(mixed
        .iter()
        .any(|matched| { matched.code == "jintianchishenme" && matched.omitted_letters == 5 }));
    let initials = dictionary.codes_matching_spelling("dnys", 4_096, 64);
    assert!(initials
        .iter()
        .any(|matched| matched.code == "dangnianyeshi"));

    let single_letter = dictionary.codes_matching_spelling("zh", 4_096, 64);
    let digraph = dictionary.codes_matching_spelling("zhh", 4_096, 64);
    let ch_digraph = dictionary.codes_matching_spelling("chf", 4_096, 64);
    let retroflex_initials = dictionary.codes_matching_spelling("chsh", 4_096, 64);
    assert!(single_letter.iter().any(|matched| matched.code == "zhihui"));
    assert!(digraph.iter().any(|matched| matched.code == "zhihui"));
    assert!(ch_digraph.iter().any(|matched| matched.code == "chifan"));
    assert!(digraph.iter().all(|matched| matched.code != "chifan"));
    assert!(retroflex_initials
        .iter()
        .any(|matched| matched.code == "chengshi"));
}

#[test]
fn spelling_index_reports_fixed_abbreviation_costs_matching_graph_paths() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("今天吃什么", ["jin", "tian", "chi", "shen", "me"], 10),
        DictionaryEntry::from_syllables("智", ["zhi"], 20),
        DictionaryEntry::from_syllables("庄", ["zhuang"], 15),
        DictionaryEntry::from_syllables("智慧", ["zhi", "hui"], 30),
    ]);

    let mixed = dictionary
        .codes_matching_spelling("jtchishenme", 4_096, 64)
        .into_iter()
        .find(|matched| matched.code == "jintianchishenme")
        .expect("mixed full and abbreviated spelling should match");
    assert_eq!(mixed.omitted_letters, 5);
    assert_eq!(mixed.match_penalty, 2 * SPELLING_ABBREVIATION_PENALTY_Q16);

    let graph = PinyinGraph::new("jtchishenme", 0);
    let graph_match = dictionary
        .codes_matching_pinyin_graph(&graph, 0, 512, 64)
        .into_iter()
        .find(|matched| matched.code == mixed.code && matched.start == 0)
        .expect("the graph should reach the same reading");
    assert_eq!(graph_match.match_penalty, mixed.match_penalty);

    let short = dictionary
        .codes_matching_spelling("z", 4_096, 64)
        .into_iter()
        .filter(|matched| matched.code == "zhi" || matched.code == "zhuang")
        .collect::<Vec<_>>();
    assert_eq!(short.len(), 2);
    assert!(short
        .iter()
        .all(|matched| { matched.match_penalty == SPELLING_ABBREVIATION_PENALTY_Q16 }));

    let retroflex = dictionary
        .codes_matching_spelling("zhh", 4_096, 64)
        .into_iter()
        .find(|matched| matched.code == "zhihui")
        .expect("zh and h should remain valid abbreviated initials");
    assert_eq!(retroflex.omitted_letters, 3);
    assert_eq!(
        retroflex.match_penalty,
        2 * SPELLING_ABBREVIATION_PENALTY_Q16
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

    let spelling_matches = dictionary.codes_matching_spelling("jnhs", 4_096, 10_000);
    let target = spelling_matches
        .iter()
        .find(|matched| matched.code == "jinahashi")
        .expect("the highest-weight full spelling path should survive the state budget");
    assert_eq!(spelling_matches[0].code, target.code);
    assert_eq!(target.syllables, ["ji", "na", "ha", "shi"]);
    assert_eq!(target.match_penalty, 4 * SPELLING_ABBREVIATION_PENALTY_Q16);

    let graph = PinyinGraph::new("jnhs", 0);
    let graph_matches = dictionary.codes_matching_pinyin_graph(&graph, 0, 4_096, 10_000);
    let graph_target = graph_matches
        .iter()
        .find(|matched| {
            matched.start == 0
                && matched.end == graph.input_len()
                && matched.code == target.code
                && !matched.is_partial
        })
        .expect("the complete graph path should also survive the state budget");
    assert_eq!(graph_target.syllables, target.syllables);
    assert_eq!(graph_target.match_penalty, target.match_penalty);
}

#[test]
fn ambiguous_full_pinyin_codes_are_indexed_for_each_abbreviation_split() {
    let dictionary =
        MemoryDictionary::new([DictionaryEntry::from_syllables("西安", ["xi", "an"], 10)]);

    for spelling in ["xa", "xan"] {
        assert!(
            dictionary
                .codes_matching_spelling(spelling, 4_096, 64)
                .iter()
                .any(|matched| matched.code == "xian"),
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
        assert!(dictionary.lookup(code, 8).is_empty(), "{code}");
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
    assert!(dictionary
        .codes_matching_spelling("jtchishenme", 0, 64)
        .is_empty());
    assert!(dictionary
        .codes_matching_spelling("jtchishenme", 1, 64)
        .is_empty());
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
        .codes_matching_pinyin_graph_incremental(&old_graph, 0, 128, 1, None, None)
        .unwrap();
    let new_graph = PinyinGraph::new_incremental(&after, 0, Some(&old_graph));
    let (incremental, new_cache) = dictionary
        .codes_matching_pinyin_graph_incremental(&new_graph, 0, 128, 1, Some(&old_cache), None)
        .unwrap();
    let cold_graph = PinyinGraph::new(&after, 0);
    let cold = dictionary.codes_matching_pinyin_graph(&cold_graph, 0, 128, 1);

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

    let matches = dictionary.codes_matching_spelling("zg", 4_096, 64);
    assert_eq!(matches.len(), 64);
    assert_eq!(matches[0].code, "zhongguo");
}

#[test]
fn prefix_code_limit_retains_high_frequency_late_dictionary_keys() {
    let mut entries = (1..=80)
        .map(|index| {
            let code = format!("niha{:02}", index);
            DictionaryEntry::from_literal_code(code.clone(), code, 1)
        })
        .collect::<Vec<_>>();
    entries.push(DictionaryEntry::from_syllables(
        "你好",
        ["ni", "hao"],
        10_000,
    ));
    let dictionary = MemoryDictionary::new(entries);

    let codes = dictionary.ranked_codes_with_prefix("niha", 4_096, 64);
    assert_eq!(codes.len(), 64);
    assert_eq!(codes[0], "nihao");
    assert!(dictionary
        .ranked_codes_with_prefix("niha", 0, 64)
        .is_empty());
    let cancellation = std::sync::atomic::AtomicBool::new(true);
    assert!(dictionary
        .ranked_codes_with_prefix_cancellable("niha", 4_096, 64, &cancellation)
        .is_none());
}

#[test]
fn frozen_code_edges_preserve_sorted_branches_and_terminal_paths() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_literal_code("甲", "a", 10),
        DictionaryEntry::from_literal_code("乙", "ab", 20),
        DictionaryEntry::from_literal_code("庚", "abz", 20),
        DictionaryEntry::from_literal_code("丙", "ac", 20),
        DictionaryEntry::from_literal_code("丁", "b", 30),
        DictionaryEntry::from_literal_code("戊", "ba", 30),
        DictionaryEntry::from_literal_code("己", "猫", 40),
    ]);

    let codes = dictionary.codes().collect::<Vec<_>>();
    assert_eq!(codes, ["a", "ab", "abz", "ac", "b", "ba", "猫"]);
    assert_eq!(
        dictionary.ranked_codes_with_prefix("a", 3, 3),
        vec!["ab", "abz", "a"]
    );

    for code in codes {
        let mut prefixes = dictionary.matching_code_prefixes(&code);
        let matches = prefixes.by_ref().collect::<Vec<_>>();
        assert_eq!(
            matches.last().map(|matched| matched.code.as_str()),
            Some(code.as_str())
        );
        assert_eq!(
            matches.last().map(|matched| matched.byte_len),
            Some(code.len())
        );
        assert!(prefixes.is_input_prefix());
    }
}

#[test]
fn code_prefix_trie_yields_exact_spans_and_reports_partial_input() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("你", ["ni"], 10),
        DictionaryEntry::from_syllables("你好", ["ni", "hao"], 20),
        DictionaryEntry::from_syllables("你好么", ["ni", "hao", "me"], 30),
    ]);

    let mut prefixes = dictionary.matching_code_prefixes("niha");
    let matches = prefixes.by_ref().collect::<Vec<_>>();
    assert_eq!(
        matches,
        vec![super::CodePrefixMatch {
            code: "ni".to_owned(),
            byte_len: 2,
        }]
    );
    assert!(prefixes.is_input_prefix());

    let mut diverged = dictionary.matching_code_prefixes("nihaox");
    let matches = diverged.by_ref().collect::<Vec<_>>();
    assert_eq!(
        matches
            .iter()
            .map(|matched| matched.code.as_str())
            .collect::<Vec<_>>(),
        vec!["ni", "nihao"]
    );
    assert!(!diverged.is_input_prefix());
}

#[test]
fn ranked_prefix_codes_use_code_order_for_equal_weights() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("你好么", ["ni", "hao", "me"], 10),
        DictionaryEntry::from_syllables("你好", ["ni", "hao"], 10),
        DictionaryEntry::from_syllables("你好了", ["ni", "hao", "le"], 10),
        DictionaryEntry::from_syllables("你好的", ["ni", "hao", "de"], 10),
        DictionaryEntry::from_syllables("你好嘛", ["ni", "hao", "ma"], 10),
    ]);

    assert_eq!(
        dictionary.ranked_codes_with_prefix("niha", 4_096, 3),
        vec![
            "nihao".to_owned(),
            "nihaode".to_owned(),
            "nihaole".to_owned()
        ]
    );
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
    assert!(dictionary
        .codes_matching_pinyin_graph(&exact_graph, 0, 128, 32)
        .iter()
        .any(|matched| matched.start == 0
            && matched.end == 4
            && matched.code == "xian"
            && matched.syllables == ["xian"]
            && matched.correction_edits == 0));

    let separated_graph = PinyinGraph::new("xi'an", 0);
    let separated_matches = dictionary.codes_matching_pinyin_graph(&separated_graph, 0, 128, 32);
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
            .lookup_reading("xian", &["xi".to_owned(), "an".to_owned()], 8)
            .map(|entry| entry.text())
            .collect::<Vec<_>>(),
        vec!["西安"]
    );

    let trailing_separator = PinyinGraph::new("xian'", 0);
    assert!(dictionary
        .codes_matching_pinyin_graph(&trailing_separator, 0, 128, 32)
        .iter()
        .any(|matched| matched.start == 0 && matched.end == 5 && matched.code == "xian"));

    let correction_graph = PinyinGraph::new("sji", 1);
    assert!(dictionary
        .codes_matching_pinyin_graph(&correction_graph, 1, 128, 32)
        .iter()
        .any(|matched| matched.start == 0
            && matched.end == 3
            && matched.code == "shi"
            && matched.correction_edits == 1));
    assert!(!dictionary
        .codes_matching_pinyin_graph(&correction_graph, 0, 128, 32)
        .iter()
        .any(|matched| matched.start == 0
            && matched.end == correction_graph.input_len()
            && matched.code == "shi"));

    let derived_graph = PinyinGraph::new("hzi", 1);
    assert!(dictionary
        .codes_matching_pinyin_graph(&derived_graph, 1, 128, 32)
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

    let matches = dictionary.codes_matching_pinyin_graph(&graph, 0, 128, 16);
    assert_eq!(matches[0].syllables, ["xi", "an"]);
    assert_eq!(matches[0].code, "xian");
    assert_eq!(matches[0].end, graph.input_len());
}

#[test]
fn jsonl_fixtures_round_trip_with_strict_row_diagnostics() {
    let entry = DictionaryEntry::from_syllables("输入法\n", ["shu", "ru", "fa"], 7);
    let dictionary = MemoryDictionary::new([entry.clone()]);
    let jsonl = dictionary.to_jsonl();
    assert_eq!(
        decode_jsonl_entries(&jsonl).expect("entry decoder should be valid"),
        vec![entry]
    );
    let restored = MemoryDictionary::from_jsonl(&jsonl).expect("fixture should be valid");
    assert_eq!(restored, dictionary);
    assert_eq!(
        MemoryDictionary::from_jsonl("{\"code\":\"x\"}")
            .err()
            .map(|e| e.code()),
        Some(ErrorCode::Parse)
    );
    let inferred = decode_jsonl_entries("{\"text\":\"输入法\",\"code\":\"shurufa\",\"weight\":7}")
        .expect("legacy Rime row should infer syllable boundaries");
    assert_eq!(
        inferred,
        vec![DictionaryEntry::from_syllables(
            "输入法",
            ["shu", "ru", "fa"],
            7
        )]
    );
}

#[test]
fn authoritative_readings_round_trip_without_collapsing_flat_code_collisions() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("先", ["xian"], 10),
        DictionaryEntry::from_syllables("西安", ["xi", "an"], 7),
    ]);
    assert_eq!(dictionary.candidate_count(), 2);
    let jsonl = dictionary.to_jsonl();
    assert!(jsonl.contains("\"syllables\":[\"xian\"]"));
    assert!(jsonl.contains("\"syllables\":[\"xi\",\"an\"]"));
    let restored = MemoryDictionary::from_jsonl(&jsonl).expect("authoritative readings decode");
    assert_eq!(restored, dictionary);
    assert_eq!(restored.lookup("xian", 8).len(), 2);
}

#[test]
fn authoritative_syllable_boundaries_are_not_rewritten_as_uv_aliases() {
    let dictionary =
        MemoryDictionary::new([DictionaryEntry::from_syllables("卢尔", ["lu", "er"], 10)]);

    assert_eq!(dictionary.candidate_count(), 1);
    let graph = PinyinGraph::new("lu'er", 0);
    assert!(dictionary
        .codes_matching_pinyin_graph(&graph, 0, 128, 16)
        .iter()
        .any(|matched| matched.code == "luer"
            && matched.syllables == ["lu", "er"]
            && matched.end == graph.input_len()));

    let jsonl = dictionary.to_jsonl();
    assert_eq!(
        super::decode_jsonl_entries(&jsonl).expect("flat code matches syllables"),
        dictionary
            .lookup("luer", 1)
            .map(|entry| entry.to_owned())
            .collect::<Vec<_>>()
    );
    assert!(super::decode_jsonl_entries(
        r#"{"text":"先","code":"xi'an","weight":1,"syllables":["xian"]}"#
    )
    .is_err());
}

#[test]
fn empty_fixture_uses_the_same_image_schema_and_has_stable_bytes() {
    let first = MemoryDictionary::try_new([]).expect("empty dictionary compiles");
    let second = MemoryDictionary::try_new([]).expect("second empty dictionary compiles");

    assert_eq!(first.to_image_bytes(), second.to_image_bytes());
    assert_eq!(first.candidate_count(), 0);
    assert_eq!(first.image_section_sizes().count(), 21);
    assert!(first.entries().is_empty());
    assert!(first.lookup("ni", 8).is_empty());
    assert!(first.codes_matching_spelling("n", 64, 8).is_empty());
    assert!(first.ranked_codes_with_prefix("n", 64, 8).is_empty());
}

#[derive(Debug)]
struct DropBacking {
    bytes: Vec<u8>,
    dropped: Arc<AtomicBool>,
}

impl DictionaryBacking for DropBacking {
    fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

impl Drop for DropBacking {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Release);
    }
}

#[test]
fn cloned_images_share_owner_identity_and_retain_the_backing() {
    let fixture =
        MemoryDictionary::new([DictionaryEntry::from_syllables("你好", ["ni", "hao"], 9)]);
    let dropped = Arc::new(AtomicBool::new(false));
    let backing = Arc::new(DropBacking {
        bytes: fixture.to_image_bytes().to_vec(),
        dropped: Arc::clone(&dropped),
    });
    let dictionary = MemoryDictionary::from_backing(backing.clone()).expect("valid image backing");
    let clone = dictionary.clone();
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
    drop(backing);
    assert!(!dropped.load(Ordering::Acquire));
    drop(dictionary);
    assert!(!dropped.load(Ordering::Acquire));
    drop(clone);
    assert!(dropped.load(Ordering::Acquire));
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

fn write_i32(bytes: &mut [u8], offset: usize, value: i32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn write_u24(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 3].copy_from_slice(&value.to_le_bytes()[..3]);
}

fn section_range(bytes: &[u8], section_index: usize) -> (usize, usize) {
    const DIRECTORY_START: usize = 64;
    const DIRECTORY_ENTRY_SIZE: usize = 20;
    let entry = DIRECTORY_START + section_index * DIRECTORY_ENTRY_SIZE;
    (
        read_u32(bytes, entry + 4) as usize,
        read_u32(bytes, entry + 8) as usize,
    )
}

fn refresh_section_crc(bytes: &mut [u8], section_index: usize) {
    const DIRECTORY_START: usize = 64;
    const DIRECTORY_ENTRY_SIZE: usize = 20;
    let entry = DIRECTORY_START + section_index * DIRECTORY_ENTRY_SIZE;
    let (start, length) = section_range(bytes, section_index);
    let checksum = crc32fast::hash(&bytes[start..start + length]);
    write_u32(bytes, entry + 16, checksum);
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
fn image_checksums_and_referenced_ranges_reject_corruption() {
    use super::image::section;

    let image = corruption_fixture().to_image_bytes().to_vec();
    for section_index in 0..21 {
        let (start, length) = section_range(&image, section_index);
        let mut corrupted = image.clone();
        if length == 0 {
            corrupted[64 + section_index * 20 + 16] ^= 1;
        } else {
            corrupted[start] ^= 0x80;
        }
        assert_corrupt_image(corrupted);
    }

    for section_index in [
        section::ROW_TEXT_OFFSETS,
        section::READING_SYLLABLE_OFFSETS,
        section::SYLLABLE_OFFSETS,
        section::CODE_BUCKET_OFFSETS,
        section::LITERAL_CODE_OFFSETS,
        section::SINGLE_SYLLABLE_OFFSETS,
    ] {
        let mut corrupted = image.clone();
        let (start, _) = section_range(&image, section_index);
        write_u32(&mut corrupted, start, u32::MAX);
        refresh_section_crc(&mut corrupted, section_index);
        assert_corrupt_image(corrupted);
    }

    for (section_index, value_offset) in [
        (section::ROW_READING_IDS, 4usize),
        (section::READING_REPRESENTATIVE_ROWS, 0),
        (section::SINGLE_SYLLABLE_CODE_IDS, 0),
    ] {
        let mut corrupted = image.clone();
        let (start, _) = section_range(&image, section_index);
        write_u32(&mut corrupted, start + value_offset, u32::MAX);
        refresh_section_crc(&mut corrupted, section_index);
        assert_corrupt_image(corrupted);
    }

    let mut invalid_syllable_id = image.clone();
    let (syllable_ids, _) = section_range(&image, section::READING_SYLLABLE_IDS);
    write_u16(&mut invalid_syllable_id, syllable_ids, u16::MAX);
    refresh_section_crc(&mut invalid_syllable_id, section::READING_SYLLABLE_IDS);
    assert_corrupt_image(invalid_syllable_id);

    let mut invalid_bitmap = image.clone();
    let (bitmap, _) = section_range(&image, section::AUTHORITY_BITMAP);
    invalid_bitmap[bitmap] |= 0x80;
    refresh_section_crc(&mut invalid_bitmap, section::AUTHORITY_BITMAP);
    assert_corrupt_image(invalid_bitmap);

    for section_index in [section::SPELLING_NODES, section::CODE_NODES] {
        let mut invalid_child_range = image.clone();
        let (nodes, _) = section_range(&image, section_index);
        write_u24(&mut invalid_child_range, nodes, 0x00ff_ffff);
        refresh_section_crc(&mut invalid_child_range, section_index);
        assert_corrupt_image(invalid_child_range);
    }

    let mut invalid_spelling_label = image.clone();
    let (labels, _) = section_range(&image, section::SPELLING_LABELS);
    write_u16(&mut invalid_spelling_label, labels, u16::MAX);
    refresh_section_crc(&mut invalid_spelling_label, section::SPELLING_LABELS);
    assert_corrupt_image(invalid_spelling_label);
}

#[test]
fn image_rejects_valid_crc_reading_and_terminal_cross_reference_mismatches() {
    use super::image::section;

    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("你", ["ni"], 20),
        DictionaryEntry::from_syllables("好", ["hao"], 10),
    ]);
    let image = dictionary.to_image_bytes().to_vec();

    let mut reading_code_mismatch = image.clone();
    let (reading_ids, _) = section_range(&reading_code_mismatch, section::READING_SYLLABLE_IDS);
    write_u16(&mut reading_code_mismatch, reading_ids + 2, 0);
    refresh_section_crc(&mut reading_code_mismatch, section::READING_SYLLABLE_IDS);
    assert_eq!(
        MemoryDictionary::from_bytes(reading_code_mismatch)
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::CorruptPack),
        "reading syllable IDs must match both trie and row code"
    );

    let mut swapped_terminals = image.clone();
    let (code_nodes, _) = section_range(&swapped_terminals, section::CODE_NODES);
    const NODE_SIZE: usize = 16;
    write_u24(&mut swapped_terminals, code_nodes + NODE_SIZE + 9, 1);
    write_u24(&mut swapped_terminals, code_nodes + 2 * NODE_SIZE + 9, 0);
    refresh_section_crc(&mut swapped_terminals, section::CODE_NODES);
    assert_eq!(
        MemoryDictionary::from_bytes(swapped_terminals)
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::CorruptPack),
        "code trie terminal IDs must match sorted code buckets"
    );
}

#[test]
fn image_rejects_valid_crc_trie_priority_and_single_syllable_index_mismatches() {
    use super::image::section;

    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("你", ["ni"], 20),
        DictionaryEntry::from_syllables("好", ["hao"], 10),
    ]);
    let image = dictionary.to_image_bytes().to_vec();

    for section_index in [section::SPELLING_NODES, section::CODE_NODES] {
        let mut invalid_weight = image.clone();
        let (nodes, _) = section_range(&invalid_weight, section_index);
        write_i32(&mut invalid_weight, nodes + 12, 19);
        refresh_section_crc(&mut invalid_weight, section_index);
        assert_corrupt_image(invalid_weight);
    }

    let mut wrong_single_code = image;
    let (single_codes, _) = section_range(&wrong_single_code, section::SINGLE_SYLLABLE_CODE_IDS);
    write_u32(&mut wrong_single_code, single_codes, 1);
    refresh_section_crc(&mut wrong_single_code, section::SINGLE_SYLLABLE_CODE_IDS);
    assert_corrupt_image(wrong_single_code);
}

#[test]
fn image_rejects_duplicate_canonical_rows_even_with_valid_section_crc() {
    use super::image::section;

    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_literal_code("a", "ci", 10),
        DictionaryEntry::from_literal_code("b", "ci", 10),
    ]);
    let mut corrupted = dictionary.to_image_bytes().to_vec();
    let (text_pool, text_length) = section_range(&corrupted, section::TEXT_POOL);
    assert_eq!(text_length, 2);
    corrupted[text_pool + 1] = b'a';
    refresh_section_crc(&mut corrupted, section::TEXT_POOL);

    assert_corrupt_image(corrupted);
}

#[test]
fn owned_row_view_preserves_the_explicit_owner_and_row_identity() {
    let owner_id = new_entry_owner_id();
    let entry = DictionaryEntry::from_literal_code("快捷", "@shortcut", 4);
    let view = entry.view(EntryIdentity {
        owner_id,
        row_id: 17,
    });

    assert_eq!(
        view.identity(),
        EntryIdentity {
            owner_id,
            row_id: 17
        }
    );
    assert_eq!(view.text(), "快捷");
    assert_eq!(view.code(), "@shortcut");
    assert_eq!(view.to_owned(), entry);
}
