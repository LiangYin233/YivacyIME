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
fn pinyin_graph_intersects_dictionary_codes_and_preserves_raw_ranges() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("西安", "xian", 10),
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
            && matched.correction_edits == 0));

    let separated_graph = PinyinGraph::new("xi'an", 0);
    assert!(dictionary
        .codes_matching_pinyin_graph(&separated_graph, 0, 128, 32)
        .iter()
        .any(|matched| matched.start == 0
            && matched.end == 5
            && matched.code == "xian"
            && matched.correction_edits == 0));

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
        .any(|matched| matched.code == "shi"));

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
