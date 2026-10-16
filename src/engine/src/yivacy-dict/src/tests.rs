use super::{decode_jsonl_entries, DictionaryEntry, MemoryDictionary};
use yivacy_pinyin::PinyinGraph;
use yivacy_types::ErrorCode;

#[test]
fn duplicate_entries_merge_by_max_and_sort_deterministically() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("词", "ci", 1),
        DictionaryEntry::new("字", "ci", 3),
        DictionaryEntry::new("词", "ci", 5),
    ]);
    assert_eq!(dictionary.lookup("ci", 10)[0].text, "词");
    assert_eq!(dictionary.lookup("ci", 10)[0].weight, 5);
    assert_eq!(dictionary.candidate_count(), 2);
}

#[test]
fn spelling_index_matches_arbitrary_mixes_and_both_retroflex_initial_forms() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("今天吃什么", "jintianchishenme", 10),
        DictionaryEntry::new("当年也是", "dangnianyeshi", 20),
        DictionaryEntry::new("智慧", "zhihui", 30),
        DictionaryEntry::new("吃饭", "chifan", 40),
        DictionaryEntry::new("城市", "chengshi", 50),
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
fn ambiguous_full_pinyin_codes_are_indexed_for_each_abbreviation_split() {
    let dictionary = MemoryDictionary::new([DictionaryEntry::new("西安", "xian", 10)]);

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
        DictionaryEntry::new("噷", "hm", 100),
        DictionaryEntry::new("呣", "m", 100),
        DictionaryEntry::new("嗯", "n", 100),
        DictionaryEntry::new("嗯", "ng", 100),
        DictionaryEntry::new("去", "qv", 20),
        DictionaryEntry::new("女", "nue", 10),
        DictionaryEntry::new("剧女", "jvnue", 5),
    ]);

    for code in ["hm", "m", "n", "ng"] {
        assert!(dictionary.lookup(code, 8).is_empty(), "{code}");
    }
    assert_eq!(dictionary.lookup("qu", 8)[0].text, "去");
    assert_eq!(dictionary.lookup("nve", 8)[0].text, "女");
    assert_eq!(dictionary.lookup("junve", 8)[0].text, "剧女");
}

#[test]
fn spelling_index_respects_query_state_budget() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("今天吃什么", "jintianchishenme", 10),
        DictionaryEntry::new("当年也是", "dangnianyeshi", 20),
    ]);
    assert!(dictionary
        .codes_matching_spelling("jtchishenme", 0, 64)
        .is_empty());
    assert!(dictionary
        .codes_matching_spelling("jtchishenme", 1, 64)
        .is_empty());
}

#[test]
fn incremental_pinyin_matches_equal_cold_results_for_edits_and_partial_tails() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("你好", "nihao", 100),
        DictionaryEntry::new("你", "ni", 80),
        DictionaryEntry::new("好", "hao", 70),
        DictionaryEntry::new("你你", "nini", 60),
        DictionaryEntry::new("西安", "xian", 50),
    ]);
    let cases = [
        ("nihaonihaonihao", "nihaonihaonihaoni"),
        ("nihaonihaonihao", "nihaonihaoniha"),
        ("nihaonihaonihao", "nihaoxnihaonihao"),
        ("nihaonihaonihao", "nihaonihaoniha'o"),
    ];

    for max_edits in 0..=2 {
        for (before, after) in cases {
            let old_graph = PinyinGraph::new(before, max_edits);
            let (_, old_cache) = dictionary
                .codes_matching_pinyin_graph_incremental(&old_graph, max_edits, 512, 64, None, None)
                .unwrap();
            let new_graph = PinyinGraph::new_incremental(after, max_edits, Some(&old_graph));
            let (incremental, _) = dictionary
                .codes_matching_pinyin_graph_incremental(
                    &new_graph,
                    max_edits,
                    512,
                    64,
                    Some(&old_cache),
                    None,
                )
                .unwrap();
            let cold_graph = PinyinGraph::new(after, max_edits);
            let cold = dictionary.codes_matching_pinyin_graph(&cold_graph, max_edits, 512, 64);
            assert_eq!(incremental, cold, "{before} -> {after}, edits={max_edits}");
        }
    }
}

#[test]
fn incremental_pinyin_reuses_a_closed_start_and_remerges_global_top_k() {
    use std::sync::Arc;

    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("你", "ni", 10),
        DictionaryEntry::new("好", "hao", 10_000),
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
    assert!(Arc::ptr_eq(
        &old_cache.starts[0].matches,
        &new_cache.starts[0].matches
    ));
}

#[test]
fn abbreviation_code_limit_retains_high_frequency_long_spellings() {
    let mut entries = Vec::new();
    for first in [
        "za", "zai", "zan", "zang", "zao", "ze", "zei", "zen", "zeng", "zi",
    ] {
        for second in ["ga", "gai", "gan", "gang", "gao", "ge", "gen", "gu"] {
            let code = format!("{first}{second}");
            entries.push(DictionaryEntry::new(code.clone(), code, 1));
        }
    }
    entries.push(DictionaryEntry::new("中国", "zhongguo", 10_000));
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
            DictionaryEntry::new(code.clone(), code, 1)
        })
        .collect::<Vec<_>>();
    entries.push(DictionaryEntry::new("你好", "nihao", 10_000));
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
fn ranked_prefix_codes_use_code_order_for_equal_weights() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("你好么", "nihaome", 10),
        DictionaryEntry::new("你好", "nihao", 10),
        DictionaryEntry::new("你好了", "nihaole", 10),
        DictionaryEntry::new("你好的", "nihaode", 10),
        DictionaryEntry::new("你好嘛", "nihaoma", 10),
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
        DictionaryEntry::new("是", "shi", 20),
        DictionaryEntry::new("智", "zhi", 30),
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
            .map(|entry| entry.text.as_str())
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
fn jsonl_fixtures_round_trip_with_strict_row_diagnostics() {
    let dictionary = MemoryDictionary::new([DictionaryEntry::new("输入法\n", "shurufa", 7)]);
    let jsonl = dictionary.to_jsonl();
    assert_eq!(
        decode_jsonl_entries(&jsonl).expect("entry decoder should be valid"),
        vec![DictionaryEntry::new("输入法\n", "shurufa", 7)]
    );
    let restored = MemoryDictionary::from_jsonl(&jsonl).expect("fixture should be valid");
    assert_eq!(restored, dictionary);
    assert_eq!(
        MemoryDictionary::from_jsonl("{\"code\":\"x\"}")
            .err()
            .map(|e| e.code()),
        Some(ErrorCode::Parse)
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
        dictionary.lookup("luer", 1).to_vec()
    );
    assert!(super::decode_jsonl_entries(
        r#"{"text":"先","code":"xi'an","weight":1,"syllables":["xian"]}"#
    )
    .is_err());
}
