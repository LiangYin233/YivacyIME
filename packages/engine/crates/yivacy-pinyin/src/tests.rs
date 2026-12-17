use super::{
    canonicalize_code, canonicalize_syllable, flatten_code, infer_reading, is_erased_spelling,
    is_pinyin_syllable, is_single_vowel_syllable, split_pinyin_paths, PinyinGraph,
    PinyinGraphMatch, SpellingRules, SyllableTrie, TrieSearchScratch, MAX_CODE_LENGTH,
    MAX_PINYIN_SYLLABLE_LENGTH,
};
use std::collections::BTreeSet;
use std::sync::Arc;
use yivacy_rules::{ranking_defaults, AbbreviationConfig, EngineParameters};

#[test]
fn leading_omissions_require_more_input() {
    for (code, first) in [("ima", "mi"), ("ama", "ma")] {
        let matches = match_single_reading(&PinyinGraph::new(code, 1), &[first, "ma"], 1, 1, 256);
        assert!(matches.iter().any(|item| item.start == 0 && item.end == 3));
    }
    assert!(match_single_reading(&PinyinGraph::new("i", 1), &["mi"], 1, 1, 256).is_empty());
}

fn match_single_reading(
    graph: &PinyinGraph,
    reading: &[&str],
    min_edits: u8,
    max_edits: u8,
    max_states_per_start: usize,
) -> Vec<PinyinGraphMatch> {
    let mut trie = SyllableTrie::default();
    let owned: Vec<String> = reading.iter().map(|s| (*s).to_owned()).collect();
    trie.insert(&owned, 0, 0);
    let mut scratch = TrieSearchScratch::default();
    graph
        .match_reading_trie(
            &trie,
            min_edits,
            max_edits,
            max_states_per_start,
            &mut scratch,
            || false,
        )
        .unwrap();
    let mut matches: Vec<_> = scratch.drain_matches().map(|(_, m)| m).collect();
    matches.sort_by(|left, right| {
        left.match_penalty
            .cmp(&right.match_penalty)
            .then_with(|| left.correction_edits.cmp(&right.correction_edits))
            .then_with(|| right.end.cmp(&left.end))
            .then_with(|| left.start.cmp(&right.start))
            .then_with(|| left.is_partial.cmp(&right.is_partial))
    });
    matches
}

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
        split_pinyin_paths(&"a".repeat(MAX_CODE_LENGTH)),
        vec![vec!["a".to_owned(); MAX_CODE_LENGTH]]
    );

    for syllable in [
        "biang", "cei", "den", "dia", "fiao", "hng", "kei", "nun", "rua", "shei", "wong",
    ] {
        assert!(is_pinyin_syllable(syllable), "{syllable}");
        assert_eq!(
            split_pinyin_paths(syllable).into_iter().next(),
            Some(vec![syllable.to_owned()])
        );
    }
    for bad in ["x", "xian'", "zhuangn"] {
        assert!(!is_pinyin_syllable(bad), "{bad}");
    }
    for erased in ["hm", "m", "n", "ng"] {
        assert!(is_erased_spelling(erased), "{erased}");
    }
}

#[test]
fn infer_reading_uses_equal_length_polyphone_splits() {
    assert_eq!(
        infer_reading("西安", "xian"),
        Some(vec!["xi".to_owned(), "an".to_owned()])
    );
    assert_eq!(
        infer_reading("方案", "fangan"),
        Some(vec!["fang".to_owned(), "an".to_owned()])
    );
    assert_eq!(infer_reading("先", "xian"), Some(vec!["xian".to_owned()]));
    assert_eq!(
        infer_reading("银行", "yinhang"),
        Some(vec!["yin".to_owned(), "hang".to_owned()])
    );
}

#[test]
fn single_vowel_and_multi_syllable_predicates_agree_with_graph() {
    for s in ["a", "de", "shi", "ju", "wo", "lv", "nv"] {
        assert!(is_single_vowel_syllable(s), "{s}");
    }
    for s in ["ai", "xian", "lve", "er"] {
        assert!(!is_single_vowel_syllable(s), "{s}");
    }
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

    let abbr_penalty = ranking_defaults::SPELLING_ABBREVIATION_PENALTY_Q16;
    let zhi_1 = match_single_reading(&PinyinGraph::new("z", 0), &["zhi"], 0, 0, 128);
    assert!(zhi_1
        .iter()
        .any(|m| m.end == 1 && !m.is_partial && m.match_penalty == abbr_penalty));
    let chsh = match_single_reading(&PinyinGraph::new("chsh", 0), &["cheng", "shi"], 0, 0, 128);
    assert!(chsh
        .iter()
        .any(|m| m.end == 4 && !m.is_partial && m.match_penalty == 2 * abbr_penalty));

    // Partial match is legal only for the final syllable at end-of-input.
    let no_interior = match_single_reading(
        &PinyinGraph::new("nihaosh", 0),
        &["ni", "hao", "shi", "jie"],
        0,
        0,
        256,
    );
    assert!(no_interior.is_empty());
    let partial_last = match_single_reading(&PinyinGraph::new("ni", 0), &["niang"], 0, 0, 128);
    assert!(partial_last.iter().any(|m| {
        m.is_partial
            && m.match_penalty
                == 3 * ranking_defaults::SPELLING_OMISSION_PENALTY_Q16
                    + ranking_defaults::PARTIAL_PREFIX_PENALTY_Q16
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
    let one_syl_two_edits = match_single_reading(&PinyinGraph::new("dji", 2), &["shi"], 0, 2, 128);
    assert!(one_syl_two_edits
        .iter()
        .any(|m| m.correction_edits == 2 && m.correction_syllables == 1));
    let two_syl_two_edits =
        match_single_reading(&PinyinGraph::new("sjisji", 2), &["shi", "shi"], 0, 2, 256);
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

    // State budget limits and priority-guided expansion under tight budgets
    assert!(match_single_reading(&PinyinGraph::new("sji", 1), &["shi"], 0, 1, 1).is_empty());

    let mut prio_trie = SyllableTrie::default();
    prio_trie.insert(&["ni".into(), "hao".into()], 0, 100);
    prio_trie.insert(&["ni".into(), "ha".into()], 1, 9_000);
    let mut prio_scratch = TrieSearchScratch::default();
    PinyinGraph::new("nihao", 0)
        .match_reading_trie(&prio_trie, 0, 0, 6, &mut prio_scratch, || false)
        .unwrap();
    let prio_groups: BTreeSet<usize> = prio_scratch
        .drain_matches()
        .map(|(group_idx, _)| group_idx)
        .collect();
    assert!(prio_groups.contains(&1));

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
fn two_edit_corrections_scan_two_extra_letters() {
    let typed = "zhuanggg";
    assert_eq!(typed.len(), MAX_PINYIN_SYLLABLE_LENGTH + 2);
    assert!(PinyinGraph::new(typed, 2).edges_from(0).iter().any(|edge| {
        edge.end == typed.len() && edge.syllable == Some("zhuang") && edge.correction_edits == 2
    }));
}

#[test]
fn cross_boundary_transpositions_support_short_syllables() {
    assert!(PinyinGraph::new("ea", 1)
        .cross_boundary_transpositions(0)
        .contains(&(2, ["a", "e"])));
    assert!(PinyinGraph::new("eai", 1)
        .cross_boundary_transpositions(0)
        .contains(&(3, ["a", "ei"])));
    assert!(PinyinGraph::new("aei", 1)
        .cross_boundary_transpositions(0)
        .contains(&(3, ["ai", "e"])));
}

#[test]
fn covering_starts_retains_earlier_positions_under_tight_per_start_cap() {
    let input = "nihao".repeat(5);
    let graph = PinyinGraph::new(&input, 0);
    let starts: BTreeSet<_> = match_single_reading(&graph, &["ni", "hao"], 0, 0, 128)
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

    let mixed = ["ad", "gai", "nai"];
    let adgn = match_single_reading(&PinyinGraph::new("adgn", 0), &mixed, 0, 0, 128);
    assert!(adgn
        .iter()
        .any(|m| m.start == 0 && m.end == 4 && !m.is_partial && m.match_penalty > 0));

    let exact_mixed = match_single_reading(&PinyinGraph::new("adgainai", 0), &mixed, 0, 0, 128);
    assert!(exact_mixed
        .iter()
        .any(|m| m.start == 0 && m.end == 8 && !m.is_partial && m.match_penalty == 0));

    let sep_mixed = match_single_reading(&PinyinGraph::new("ad'gai'nai", 0), &mixed, 0, 0, 128);
    assert!(sep_mixed
        .iter()
        .any(|m| m.start == 0 && m.end == 10 && !m.is_partial && m.match_penalty == 0));

    let in_sentence =
        match_single_reading(&PinyinGraph::new("woyaoheadgainai", 0), &mixed, 0, 0, 128);
    assert!(in_sentence
        .iter()
        .any(|m| m.start == 7 && m.end == 15 && !m.is_partial && m.match_penalty == 0));

    let literal_wug = ["wug"];
    let sep_literal = match_single_reading(&PinyinGraph::new("wu'g", 0), &literal_wug, 0, 0, 128);
    assert!(sep_literal
        .iter()
        .any(|m| m.start == 0 && m.end == 4 && !m.is_partial && m.match_penalty == 0));

    let partial_graph = PinyinGraph::new("marb", 0);
    assert!(partial_graph.has_literal_token_match("marblue"));
    assert!(partial_graph.has_literal_token_match("blue"));
    assert!(!partial_graph.has_literal_token_match("make"));
    assert!(!partial_graph.has_literal_token_match("java"));
    let partial_reading = ["san", "wu", "marblue"];
    let partial_matches = match_single_reading(
        &PinyinGraph::new("sanwumarb", 0),
        &partial_reading,
        0,
        0,
        128,
    );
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
    let span = match_single_reading(&zidao, &["zhi", "dao"], 0, 0, 128);
    assert!(span
        .iter()
        .any(|m| m.start == 0 && m.end == 5 && !m.is_partial && m.match_penalty > 0));

    let lue = PinyinGraph::new_incremental_with_rules("lue", 0, None, rules);
    assert!(lue
        .edges_from(0)
        .iter()
        .any(|e| e.end == 3 && e.syllable == Some("nve") && e.is_fuzzy));
}

#[test]
fn ambiguous_seam_penalizes_unseparated_triangle_only_and_matches_incremental() {
    let xian = PinyinGraph::new("xian", 0);
    let an_edge = xian
        .edges_from(2)
        .iter()
        .find(|e| e.end == 4 && e.syllable == Some("an"))
        .expect("an edge should exist");
    assert!(an_edge.is_ambiguous_seam);
    assert_eq!(
        an_edge.match_penalty,
        ranking_defaults::AMBIGUOUS_SEAM_PENALTY_Q16
    );
    let whole_edge = xian
        .edges_from(0)
        .iter()
        .find(|e| e.end == 4 && e.syllable == Some("xian"))
        .expect("xian edge should exist");
    assert!(!whole_edge.is_ambiguous_seam);
    assert_eq!(whole_edge.match_penalty, 0);

    let sep = PinyinGraph::new("xi'an", 0);
    let sep_an = sep
        .edges_from(3)
        .iter()
        .find(|e| e.end == 5 && e.syllable == Some("an"))
        .expect("separated an edge should exist");
    assert!(!sep_an.is_ambiguous_seam);
    assert_eq!(sep_an.match_penalty, 0);

    let cold = PinyinGraph::new("wozaixianren", 0);
    let base = PinyinGraph::new("wozaixia", 0);
    let inc = PinyinGraph::new_incremental("wozaixianren", 0, Some(&base));
    assert_eq!(inc, cold);
}

#[test]
fn ambiguous_seam_and_correction_trie_matches_are_not_abbreviations() {
    let xian = PinyinGraph::new("xian", 0);
    let xian_matches = match_single_reading(&xian, &["xi", "an"], 0, 0, 128);
    let xian_exact = xian_matches
        .iter()
        .find(|m| m.start == 0 && m.end == 4 && !m.is_partial)
        .expect("xi+an should match xian");
    assert!(!xian_exact.used_abbreviation);

    // Cross-row neighbor substitution ("beijint" -> "beijing", g/t cross-row).
    let corr = PinyinGraph::new("beijint", 1);
    let corr_matches = match_single_reading(&corr, &["bei", "jing"], 1, 1, 128);
    let corr_exact = corr_matches
        .iter()
        .find(|m| m.start == 0 && m.end == 7 && m.correction_edits == 1)
        .expect("cross-row neighbor correction should match beijing");
    assert!(!corr_exact.used_abbreviation);

    // Omission correction ("beijng" -> "beijing") also has match_penalty > 0 without being an abbreviation.
    let omit = PinyinGraph::new("beijng", 1);
    let omit_matches = match_single_reading(&omit, &["bei", "jing"], 1, 1, 128);
    let omit_exact = omit_matches
        .iter()
        .find(|m| m.start == 0 && m.end == 6 && m.correction_edits == 1)
        .expect("omission correction should match beijing");
    assert!(!omit_exact.used_abbreviation);
}
