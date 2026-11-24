use super::{
    canonicalize_code, canonicalize_syllable, flatten_code, has_multi_syllable_path,
    is_erased_spelling, is_pinyin_syllable, is_single_vowel_syllable, split_pinyin,
    split_pinyin_paths, PinyinGraph, SpellingRules, MAX_CODE_LENGTH, MAX_PINYIN_SYLLABLE_LENGTH,
};
use std::collections::BTreeSet;
use std::sync::Arc;
use yivacy_rules::{AbbreviationConfig, EngineParameters, RankingParameters};

#[test]
fn canonicalization_and_splitting_preserve_boundaries_and_aliases() {
    for (raw, canonical) in [
        ("lue", "lve"),
        ("nue", "nve"),
        ("luehao", "lvehao"),
        ("qvnue", "qunve"),
        ("jv'xv", "ju'xu"),
        ("lu'e", "lu'e"),
        ("luer", "luer"),
        ("nuer", "nuer"),
        ("nuerzi", "nuerzi"),
        ("lueshiluer", "lveshiluer"),
    ] {
        assert_eq!(canonicalize_code(raw), canonical, "raw={raw}");
    }
    assert_eq!(flatten_code(" Xi'An "), "xian");
    assert_eq!(
        split_pinyin_paths("xian"),
        vec![
            vec!["xian".to_owned()],
            vec!["xi".to_owned(), "an".to_owned()]
        ]
    );
    assert_eq!(
        split_pinyin(&"a".repeat(MAX_CODE_LENGTH)).unwrap().len(),
        MAX_CODE_LENGTH
    );

    for syllable in [
        "biang", "cei", "den", "dia", "fiao", "hng", "kei", "nun", "rua", "shei", "wong",
    ] {
        assert!(is_pinyin_syllable(syllable), "{syllable}");
        assert_eq!(split_pinyin(syllable), Some(vec![syllable.to_owned()]));
    }
    for bad in ["x", "xian'", "zhuangn"] {
        assert!(!is_pinyin_syllable(bad), "{bad}");
    }
    for erased in ["hm", "m", "n", "ng"] {
        assert!(is_erased_spelling(erased), "{erased}");
    }
}

#[test]
fn single_vowel_and_multi_syllable_predicates_agree_with_graph() {
    for s in ["a", "de", "shi", "ju", "wo", "lv", "nv"] {
        assert!(is_single_vowel_syllable(s), "{s}");
    }
    for s in ["ai", "xian", "lve", "er"] {
        assert!(!is_single_vowel_syllable(s), "{s}");
    }
    assert!(!has_multi_syllable_path("de"));
    assert!(has_multi_syllable_path("xian"));
    assert!(has_multi_syllable_path("xi'an"));
}

#[test]
fn apostrophes_enforce_hard_boundaries_and_max_syllable_length() {
    let sep = PinyinGraph::new("xi'an", 0);
    assert!(sep.edges_from(0).iter().all(|edge| edge.end <= 2));
    assert!(sep
        .edges_from(2)
        .iter()
        .any(|edge| edge.end == 3 && edge.syllable.is_none()));
    assert!(sep
        .edges_from(3)
        .iter()
        .any(|edge| edge.syllable == Some("an")));

    let long = PinyinGraph::new("zhuangn", 0);
    assert!(long
        .edges_from(0)
        .iter()
        .any(|edge| edge.end == MAX_PINYIN_SYLLABLE_LENGTH && edge.syllable == Some("zhuang")));
    assert!(!long.edges_from(0).iter().any(|edge| edge.end == 7));
    assert!(PinyinGraph::new("xqz", 0).edges_from(0).is_empty());
}

#[test]
fn incremental_graph_matches_cold_build_and_shares_closed_prefix_starts() {
    let cases = [
        ("nihaonihaonihao", "nihaonihaonihaoni"),
        ("nihaonihaonihao", "nihaonihaoniha"),
        ("nihaonihaonihao", "nihaonihaoxnihao"),
        ("nihaonihaonihao", "nihaonihaoniha'o"),
    ];
    for edits in 0..=2 {
        for (before, after) in cases {
            let old = PinyinGraph::new(before, edits);
            let inc = PinyinGraph::new_incremental(after, edits, Some(&old));
            let cold = PinyinGraph::new(after, edits);
            assert_eq!(inc, cold, "{before} -> {after}, edits={edits}");
            assert!(Arc::ptr_eq(&old.edges_by_start[0], &inc.edges_by_start[0]));
            assert!(Arc::ptr_eq(
                &old.abbreviation_edges_by_start[0],
                &inc.abbreviation_edges_by_start[0]
            ));
        }
        let same = PinyinGraph::new("nihaonihao", edits);
        let reused = PinyinGraph::new_incremental("nihaonihao", edits, Some(&same));
        for (old_edges, new_edges) in same.edges_by_start.iter().zip(reused.edges_by_start.iter()) {
            assert!(Arc::ptr_eq(old_edges, new_edges));
        }
    }
}

#[test]
fn abbreviations_and_terminal_partials_score_according_to_rules() {
    let mut params = EngineParameters::default();
    params.pinyin.abbreviations = vec![AbbreviationConfig::FirstLetter];
    let first_only = SpellingRules::new(&params);
    let collect = |rules: &SpellingRules, syl: &str| {
        let mut out = Vec::new();
        rules.for_each_abbreviation_prefix(syl, |len| out.push(len));
        out
    };
    assert_eq!(collect(&first_only, "shi"), vec![1]);
    assert_eq!(collect(&SpellingRules::default(), "shi"), vec![1, 2]);
    assert!(collect(&SpellingRules::default(), "a").is_empty());

    let abbr_penalty = RankingParameters::DEFAULT.spelling_abbreviation_penalty_q16;
    let zhi_1 = PinyinGraph::new("z", 0).matches_reading(&["zhi".into()], 0, 128, 16);
    assert!(zhi_1
        .iter()
        .any(|m| m.end == 1 && !m.is_partial && m.match_penalty == abbr_penalty));
    let chsh =
        PinyinGraph::new("chsh", 0).matches_reading(&["cheng".into(), "shi".into()], 0, 128, 16);
    assert!(chsh
        .iter()
        .any(|m| m.end == 4 && !m.is_partial && m.match_penalty == 2 * abbr_penalty));

    // Partial match is legal only for the final syllable at end-of-input.
    let no_interior = PinyinGraph::new("nihaosh", 0).matches_reading(
        &["ni".into(), "hao".into(), "shi".into(), "jie".into()],
        0,
        256,
        16,
    );
    assert!(no_interior.is_empty());
    let partial_last = PinyinGraph::new("ni", 0).matches_reading(&["niang".into()], 0, 128, 16);
    assert!(partial_last.iter().any(|m| {
        m.is_partial
            && m.match_penalty
                == 3 * RankingParameters::DEFAULT.spelling_omission_penalty_q16
                    + RankingParameters::DEFAULT.partial_prefix_penalty_q16
    }));
}

#[test]
fn corrections_cover_keyboard_neighbors_doubled_i_rimes_and_edit_budgets() {
    // Keyboard same-row neighbor vs cross-row non-neighbor
    let sji = PinyinGraph::new("sji", 1);
    assert!(sji
        .edges_from(0)
        .iter()
        .any(|e| e.end == 3 && e.syllable == Some("shi") && e.correction_edits == 1));
    assert!(!PinyinGraph::new("xian", 1)
        .edges_from(0)
        .iter()
        .any(|e| e.end == 4 && e.syllable == Some("jian")));

    // Doubled 'i' deduplication
    let xii = PinyinGraph::new("xii", 1);
    assert!(xii
        .matching_edges_from(0)
        .any(|e| e.end == 3 && e.syllable == Some("xi") && e.correction_edits == 1));
    assert!(!xii
        .matching_edges_from(0)
        .any(|e| e.end == 3 && e.syllable == Some("xi") && e.correction_edits == 0));

    // Edit depth vs corrected syllable count
    let one_syl_two_edits = PinyinGraph::new("dji", 2).matches_reading(&["shi".into()], 2, 128, 16);
    assert!(one_syl_two_edits
        .iter()
        .any(|m| m.correction_edits == 2 && m.correction_syllables == 1));
    let two_syl_two_edits =
        PinyinGraph::new("sjisji", 2).matches_reading(&["shi".into(), "shi".into()], 2, 256, 16);
    assert!(two_syl_two_edits
        .iter()
        .any(|m| m.correction_edits == 2 && m.correction_syllables == 2));

    // Initial/final/missing-vowel derivations and toned rejection
    for (typed, canonical) in [
        ("hzi", "zhi"),
        ("zih", "zhi"),
        ("qai", "qia"),
        ("shaui", "shuai"),
        ("lon", "long"),
        ("ten", "teng"),
        ("sheo", "shei"),
    ] {
        assert!(
            PinyinGraph::new(typed, 1)
                .edges_from(0)
                .iter()
                .any(|e| e.syllable == Some(canonical) && e.correction_edits == 1),
            "{typed} -> {canonical}"
        );
    }
    let lng = PinyinGraph::new("lng", 1);
    for canonical in ["lang", "leng", "ling", "long"] {
        assert!(lng
            .edges_from(0)
            .iter()
            .any(|e| e.syllable == Some(canonical) && e.correction_edits == 1));
    }
    assert!(PinyinGraph::new("ǎn", 1).edges_from(0).is_empty());
    assert!(PinyinGraph::new("xiǎn", 1)
        .edges_from(0)
        .iter()
        .all(|e| e.end <= 2));

    // State budget limits
    assert!(PinyinGraph::new("sji", 1)
        .matches_reading(&["shi".into()], 1, 1, 16)
        .is_empty());
    assert!(PinyinGraph::new("sji", 1)
        .matches_reading(&["shi".into()], 1, 128, 0)
        .is_empty());

    // Staggered 2D QWERTY neighbor, general transposition, extra/missing key, and cross-boundary swap
    for (typed, canonical) in [
        ("ehi", "shi"),
        ("whi", "shi"),
        ("zia", "zai"),
        ("mign", "ming"),
        ("yyi", "yi"),
        ("haoo", "hao"),
        ("zhonng", "zhong"),
        ("zhuangg", "zhuang"),
        ("zhoing", "zhong"),
        ("we", "wen"),
        ("gan", "guan"),
        ("zeh", "zhe"),
        ("hsi", "shi"),
        ("jui", "jiu"),
        ("jev", "jue"),
        ("qnv", "qun"),
        ("leu", "lve"),
        ("neu", "nve"),
    ] {
        assert!(
            PinyinGraph::new(typed, 1)
                .edges_from(0)
                .iter()
                .any(|e| e.end == typed.len()
                    && e.syllable == Some(canonical)
                    && e.correction_edits == 1),
            "{typed} -> {canonical}"
        );
    }
    assert!(PinyinGraph::new("bejiing", 1)
        .cross_boundary_transpositions(0)
        .contains(&(7, ["bei", "jing"])));
    assert!(PinyinGraph::new("zaloai", 1)
        .cross_boundary_transpositions(0)
        .contains(&(6, ["zao", "lai"])));
}

#[test]
fn covering_starts_retains_earlier_positions_under_tight_per_start_cap() {
    let reading = vec!["ni".to_owned(), "hao".to_owned()];
    let input = "nihao".repeat(5);
    let graph = PinyinGraph::new(&input, 0);
    let starts: BTreeSet<_> = graph
        .matches_reading_covering_starts(&reading, 0, 128, 1)
        .into_iter()
        .map(|m| m.start)
        .collect();
    assert_eq!(starts, [0, 5, 10, 15, 20].into_iter().collect());
}

#[test]
fn syllable_canonicalization_preserves_non_pinyin_and_matches_mixed_readings() {
    assert_eq!(canonicalize_syllable("lue"), "lve");
    assert_eq!(canonicalize_syllable("NUE"), "nve");
    assert_eq!(canonicalize_syllable("jv"), "ju");
    assert_eq!(canonicalize_syllable("jve"), "jue");
    assert_eq!(canonicalize_syllable("blue"), "blue");
    assert_eq!(canonicalize_syllable("Bluetooth"), "bluetooth");
    assert_eq!(canonicalize_syllable("value"), "value");
    assert_eq!(canonicalize_syllable("Marblue"), "marblue");
    assert_eq!(canonicalize_syllable("jvm"), "jvm");

    let mixed = vec!["ad".to_owned(), "gai".to_owned(), "nai".to_owned()];
    let adgn = PinyinGraph::new("adgn", 0).matches_reading(&mixed, 0, 128, 16);
    assert!(adgn
        .iter()
        .any(|m| m.start == 0 && m.end == 4 && !m.is_partial && m.match_penalty > 0));

    let exact_mixed = PinyinGraph::new("adgainai", 0).matches_reading(&mixed, 0, 128, 16);
    assert!(exact_mixed
        .iter()
        .any(|m| m.start == 0 && m.end == 8 && !m.is_partial && m.match_penalty == 0));

    let sep_mixed = PinyinGraph::new("ad'gai'nai", 0).matches_reading(&mixed, 0, 128, 16);
    assert!(sep_mixed
        .iter()
        .any(|m| m.start == 0 && m.end == 10 && !m.is_partial && m.match_penalty == 0));

    let in_sentence = PinyinGraph::new("woyaoheadgainai", 0).matches_reading(&mixed, 0, 128, 16);
    assert!(in_sentence
        .iter()
        .any(|m| m.start == 7 && m.end == 15 && !m.is_partial && m.match_penalty == 0));

    let literal_wug = vec!["wug".to_owned()];
    let sep_literal = PinyinGraph::new("wu'g", 0).matches_reading(&literal_wug, 0, 128, 16);
    assert!(sep_literal
        .iter()
        .any(|m| m.start == 0 && m.end == 4 && !m.is_partial && m.match_penalty == 0));

    let partial_graph = PinyinGraph::new("marb", 0);
    assert!(partial_graph.has_literal_token_match("marblue"));
    assert!(partial_graph.has_literal_token_match("blue"));
    assert!(!partial_graph.has_literal_token_match("make"));
    assert!(!partial_graph.has_literal_token_match("java"));
    let partial_reading = vec!["san".to_owned(), "wu".to_owned(), "marblue".to_owned()];
    let partial_matches =
        PinyinGraph::new("sanwumarb", 0).matches_reading(&partial_reading, 0, 128, 16);
    assert!(partial_matches
        .iter()
        .any(|m| m.start == 0 && m.end == 9 && m.is_partial));
}

#[test]
fn fuzzy_pinyin_respects_flags_and_combines_initial_with_final() {
    let disabled = PinyinGraph::new("zidao", 0);
    assert!(!disabled
        .edges_from(0)
        .iter()
        .any(|e| e.is_fuzzy || e.syllable == Some("zhi")));

    let mut params = EngineParameters::default();
    params.pinyin.fuzzy.zh_z = true;
    params.pinyin.fuzzy.an_ang = true;
    params.pinyin.fuzzy.n_l = true;
    let rules = Arc::new(SpellingRules::new(&params));

    let zhan = PinyinGraph::new_incremental_with_rules("zhan", 0, None, Arc::clone(&rules));
    let targets: BTreeSet<&str> = zhan
        .edges_from(0)
        .iter()
        .filter(|e| e.end == 4 && e.is_fuzzy)
        .filter_map(|e| e.syllable)
        .collect();
    assert_eq!(targets, BTreeSet::from(["zan", "zang", "zhang"]));
    assert!(!zhan
        .edges_from(0)
        .iter()
        .any(|e| e.end == 4 && e.syllable == Some("zhan") && e.is_fuzzy));

    let zidao = PinyinGraph::new_incremental_with_rules("zidao", 0, None, Arc::clone(&rules));
    let span = zidao.matches_reading_full_span(&["zhi".into(), "dao".into()], 128);
    assert!(matches!(span, Some((penalty, false)) if penalty > 0));

    let lue = PinyinGraph::new_incremental_with_rules("lue", 0, None, rules);
    assert!(lue
        .edges_from(0)
        .iter()
        .any(|e| e.end == 3 && e.syllable == Some("nve") && e.is_fuzzy));
}
