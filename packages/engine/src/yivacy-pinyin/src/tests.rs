use super::{
    canonicalize_code, has_multi_syllable_path, is_pinyin_syllable, is_single_vowel_syllable,
    split_pinyin, split_pinyin_paths, PinyinGraph, SpellingRules,
};
use std::sync::Arc;
use yivacy_rules::{EngineParameters, RankingParameters};

/// Golden results for the reading search.
///
/// Each row is `(start, end, penalty, correction edits, corrected syllables, partial)`.
#[test]
fn reading_search_matches_the_frozen_golden_table() {
    type Row = (usize, usize, i32, u8, u8, bool);
    type GoldenCase = (
        &'static str,
        &'static [&'static str],
        u8,
        usize,
        usize,
        &'static [Row],
    );
    let cases: &[GoldenCase] = &[
        (
            "nihaosh",
            &["ni", "hao"],
            0,
            128,
            16,
            &[(0, 5, 0, 0, 0, false), (0, 3, 2048, 0, 0, false)],
        ),
        (
            "nihaosh",
            &["ni", "hao", "shi"],
            0,
            128,
            16,
            &[
                (0, 7, 2048, 0, 0, false),
                (0, 6, 2048, 0, 0, false),
                (0, 7, 8192, 0, 0, true),
            ],
        ),
        ("nihaosh", &["ni", "hao", "shi", "jie"], 0, 256, 16, &[]),
        (
            "ni'hao",
            &["ni", "hao"],
            0,
            128,
            16,
            &[(0, 6, 0, 0, 0, false), (0, 4, 2048, 0, 0, false)],
        ),
        (
            "ni'hao",
            &["hao"],
            0,
            128,
            16,
            &[
                (2, 6, 0, 0, 0, false),
                (3, 6, 0, 0, 0, false),
                (2, 4, 2048, 0, 0, false),
                (3, 4, 2048, 0, 0, false),
            ],
        ),
        (
            "nh",
            &["ni", "hao"],
            0,
            128,
            16,
            &[(0, 2, 4096, 0, 0, false), (0, 2, 14336, 0, 0, true)],
        ),
        ("nh", &["ni", "hao"], 0, 2, 16, &[(0, 2, 14336, 0, 0, true)]),
        (
            "zhh",
            &["zhi", "hui"],
            0,
            128,
            16,
            &[
                (0, 3, 4096, 0, 0, false),
                (0, 2, 4096, 0, 0, false),
                (0, 3, 14336, 0, 0, true),
            ],
        ),
        (
            "sji",
            &["shi"],
            1,
            128,
            16,
            &[
                (0, 3, 0, 1, 1, false),
                (0, 1, 2048, 0, 0, false),
                (0, 2, 2048, 1, 1, false),
            ],
        ),
        ("sji", &["shi"], 1, 128, 1, &[(0, 3, 0, 1, 1, false)]),
        ("sji", &["shi"], 1, 1, 16, &[]),
        ("sji", &["shi"], 1, 0, 16, &[]),
        ("sji", &["shi"], 1, 128, 0, &[]),
        (
            "dji",
            &["shi"],
            2,
            128,
            16,
            &[
                (0, 3, 0, 2, 1, false),
                (0, 1, 2048, 1, 1, false),
                (0, 2, 2048, 2, 1, false),
            ],
        ),
        (
            "zih",
            &["zhi"],
            1,
            128,
            16,
            &[(0, 3, 0, 1, 1, false), (0, 1, 2048, 0, 0, false)],
        ),
        (
            "''ni",
            &["ni"],
            0,
            128,
            16,
            &[
                (0, 4, 0, 0, 0, false),
                (1, 4, 0, 0, 0, false),
                (2, 4, 0, 0, 0, false),
                (0, 3, 2048, 0, 0, false),
                (1, 3, 2048, 0, 0, false),
                (2, 3, 2048, 0, 0, false),
            ],
        ),
        ("xqz", &["ni"], 0, 128, 16, &[]),
        ("nihao", &["ni", "hao"], 0, 1, 1, &[]),
    ];

    for (code, syllables, edits, states, limit, expected) in cases {
        let reading = syllables
            .iter()
            .map(|part| (*part).to_owned())
            .collect::<Vec<_>>();
        let graph = PinyinGraph::new(code, *edits);
        let matches = graph.matches_reading(&reading, *edits, *states, *limit);
        let actual = matches
            .iter()
            .map(|matched| {
                (
                    matched.start,
                    matched.end,
                    matched.match_penalty,
                    matched.correction_edits,
                    matched.correction_syllables,
                    matched.is_partial,
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(
            actual, *expected,
            "code={code}, reading={syllables:?}, edits={edits}, states={states}, limit={limit}"
        );
    }
}

#[test]
fn pinyin_abbreviation_prefixes_include_single_and_retroflex_initials() {
    let rules = SpellingRules::new(&EngineParameters::default());
    let prefixes = |syllable| {
        let mut lengths = Vec::new();
        rules.for_each_abbreviation_prefix(syllable, |length| lengths.push(length));
        lengths
    };
    assert_eq!(prefixes("cheng"), vec![1, 2]);
    assert_eq!(prefixes("shi"), vec![1, 2]);
    assert_eq!(prefixes("ni"), vec![1]);
    assert_eq!(prefixes("zh"), vec![1]);
    assert!(prefixes("a").is_empty());
}

#[test]
fn pinyin_graph_preserves_full_and_split_syllable_paths() {
    let graph = PinyinGraph::new("xian", 0);
    assert!(graph
        .edges_from(0)
        .iter()
        .any(|edge| edge.end == 4 && edge.syllable.as_deref() == Some("xian")));
    assert!(graph
        .edges_from(0)
        .iter()
        .any(|edge| edge.end == 2 && edge.syllable.as_deref() == Some("xi")));
    assert!(graph
        .edges_from(2)
        .iter()
        .any(|edge| edge.end == 4 && edge.syllable.as_deref() == Some("an")));
}

#[test]
fn incremental_pinyin_graph_matches_cold_builds_and_shares_closed_starts() {
    let cases = [
        ("nihaonihaonihao", "nihaonihaonihaoni"),
        ("nihaonihaonihao", "nihaonihaoniha"),
        ("nihaonihaonihao", "nihaonihaoxnihao"),
        ("nihaonihaonihao", "nihaonihaoniha'o"),
    ];

    for max_edits in 0..=2 {
        for (before, after) in cases {
            let old = PinyinGraph::new(before, max_edits);
            let incremental = PinyinGraph::new_incremental(after, max_edits, Some(&old));
            let cold = PinyinGraph::new(after, max_edits);
            assert_eq!(incremental, cold, "{before} -> {after}, edits={max_edits}");
            assert!(
                Arc::ptr_eq(&old.edges_by_start[0], &incremental.edges_by_start[0]),
                "closed graph start should be shared for {before} -> {after}"
            );
            assert!(Arc::ptr_eq(
                &old.abbreviation_edges_by_start[0],
                &incremental.abbreviation_edges_by_start[0]
            ));
        }
    }
}

#[test]
fn apostrophes_are_hard_syllable_boundaries_and_invalid_syllables_make_no_edge() {
    let separated = PinyinGraph::new("xi'an", 0);
    assert!(separated.edges_from(0).iter().all(|edge| edge.end <= 2));
    assert!(separated
        .edges_from(2)
        .iter()
        .any(|edge| edge.end == 3 && edge.syllable.is_none()));
    assert!(separated
        .edges_from(3)
        .iter()
        .any(|edge| edge.syllable.as_deref() == Some("an")));

    let invalid = PinyinGraph::new("xqz", 0);
    assert!(invalid.edges_from(0).is_empty());
}

#[test]
fn pinyin_graph_matches_full_mixed_initials_and_terminal_partial_readings() {
    let reading = vec!["ni".to_owned(), "hao".to_owned()];
    let initials = PinyinGraph::new("nh", 0).matches_reading(&reading, 0, 128, 16);
    assert!(initials.iter().any(|matched| {
        matched.start == 0 && matched.end == 2 && matched.match_penalty > 0 && !matched.is_partial
    }));

    let mixed_full_and_initial = PinyinGraph::new("nih", 0).matches_reading(&reading, 0, 128, 16);
    assert!(mixed_full_and_initial
        .iter()
        .any(|matched| matched.start == 0 && matched.end == 3 && !matched.is_partial));

    for (typed, syllables) in [
        ("zhh", vec!["zhi".to_owned(), "hui".to_owned()]),
        ("chsh", vec!["cheng".to_owned(), "shi".to_owned()]),
    ] {
        assert!(PinyinGraph::new(typed, 0)
            .matches_reading(&syllables, 0, 128, 16)
            .iter()
            .any(|matched| matched.start == 0 && matched.end == typed.len()));
    }

    let mixed_reading = vec!["ni".to_owned(), "hao".to_owned(), "shi".to_owned()];
    let mixed = PinyinGraph::new("nihaosh", 0).matches_reading(&mixed_reading, 0, 256, 16);
    assert!(mixed
        .iter()
        .any(|matched| { matched.start == 0 && matched.end == 7 && matched.is_partial }));

    let too_long_reading = vec![
        "ni".to_owned(),
        "hao".to_owned(),
        "shi".to_owned(),
        "jie".to_owned(),
    ];
    let no_interior_partial =
        PinyinGraph::new("nihaosh", 0).matches_reading(&too_long_reading, 0, 256, 16);
    assert!(!no_interior_partial
        .iter()
        .any(|matched| matched.start == 0 && matched.end == 7 && matched.is_partial));

    let trailing_separator = PinyinGraph::new("nihao'", 0).matches_reading(&reading, 0, 128, 16);
    assert!(trailing_separator
        .iter()
        .any(|matched| matched.start == 0 && matched.end == 6 && !matched.is_partial));
}

#[test]
fn legal_abbreviations_have_fixed_per_syllable_cost_and_partials_keep_letter_cost() {
    let one_letter = PinyinGraph::new("z", 0);
    let zhi = one_letter.matches_reading(&["zhi".to_owned()], 0, 128, 16);
    assert!(zhi.iter().any(|matched| {
        matched.start == 0
            && matched.end == 1
            && !matched.is_partial
            && matched.match_penalty == RankingParameters::DEFAULT.spelling_abbreviation_penalty_q16
    }));

    let two_letter = PinyinGraph::new("zh", 0);
    let zhi = two_letter.matches_reading(&["zhi".to_owned()], 0, 128, 16);
    assert!(zhi.iter().any(|matched| {
        matched.start == 0
            && matched.end == 2
            && !matched.is_partial
            && matched.match_penalty == RankingParameters::DEFAULT.spelling_abbreviation_penalty_q16
    }));

    let retroflexes = PinyinGraph::new("chsh", 0);
    let cheng_shi =
        retroflexes.matches_reading(&["cheng".to_owned(), "shi".to_owned()], 0, 128, 16);
    assert!(cheng_shi.iter().any(|matched| {
        matched.start == 0
            && matched.end == 4
            && !matched.is_partial
            && matched.match_penalty
                == 2 * RankingParameters::DEFAULT.spelling_abbreviation_penalty_q16
    }));

    let strict_prefix = PinyinGraph::new("ni", 0);
    let niang = strict_prefix.matches_reading(&["niang".to_owned()], 0, 128, 16);
    assert!(niang.iter().any(|matched| {
        matched.start == 0
            && matched.end == 2
            && matched.is_partial
            && matched.match_penalty
                == 3 * RankingParameters::DEFAULT.spelling_omission_penalty_q16
                    + RankingParameters::DEFAULT.partial_prefix_penalty_q16
    }));
}

#[test]
fn pinyin_syllable_validation_accepts_only_complete_canonical_syllables() {
    assert!(is_pinyin_syllable("xian"));
    assert!(is_pinyin_syllable("nve"));
    assert!(!is_pinyin_syllable("x"));
    assert!(!is_pinyin_syllable("xian'"));
}

#[test]
fn pinyin_graph_generates_same_row_adjacent_key_substitutions() {
    let graph = PinyinGraph::new("sji", 1);
    assert!(graph.edges_from(0).iter().any(|edge| {
        edge.end == 3 && edge.syllable.as_deref() == Some("shi") && edge.correction_edits == 1
    }));
    let cross_row = PinyinGraph::new("xian", 1);
    assert!(!cross_row
        .edges_from(0)
        .iter()
        .any(|edge| edge.end == 4 && edge.syllable.as_deref() == Some("jian")));

    let two_edits = PinyinGraph::new("dji", 2);
    assert!(two_edits.edges_from(0).iter().any(|edge| {
        edge.end == 3 && edge.syllable.as_deref() == Some("shi") && edge.correction_edits == 2
    }));
}

#[test]
fn pinyin_graph_corrects_a_doubled_i_inside_a_valid_syllable() {
    let graph = PinyinGraph::new("xii", 1);
    assert!(graph.matching_edges_from(0).any(|edge| {
        edge.end == 3 && edge.syllable.as_deref() == Some("xi") && edge.correction_edits == 1
    }));
    assert!(!graph.matching_edges_from(0).any(|edge| {
        edge.end == 3 && edge.syllable.as_deref() == Some("xi") && edge.correction_edits == 0
    }));
}

#[test]
fn pinyin_graph_counts_corrected_syllables_separately_from_edit_depth() {
    let two_edits_one_syllable =
        PinyinGraph::new("dji", 2).matches_reading(&["shi".to_owned()], 2, 128, 16);
    assert!(two_edits_one_syllable
        .iter()
        .any(|matched| { matched.correction_edits == 2 && matched.correction_syllables == 1 }));

    let two_corrected_syllables = PinyinGraph::new("sjisji", 2).matches_reading(
        &["shi".to_owned(), "shi".to_owned()],
        2,
        256,
        16,
    );
    assert!(two_corrected_syllables
        .iter()
        .any(|matched| { matched.correction_edits == 2 && matched.correction_syllables == 2 }));
}

#[test]
fn pinyin_graph_applies_untoned_rime_spelling_corrections() {
    for (typed, canonical) in [
        ("hzi", "zhi"),
        ("zih", "zhi"),
        ("qai", "qia"),
        ("wia", "wai"),
        ("shaui", "shuai"),
        ("lon", "long"),
        ("ten", "teng"),
    ] {
        let graph = PinyinGraph::new(typed, 1);
        assert!(
            graph.edges_from(0).iter().any(|edge| {
                edge.syllable.as_deref() == Some(canonical) && edge.correction_edits == 1
            }),
            "{typed} should derive {canonical}"
        );
    }

    let missing_nasal_vowel = PinyinGraph::new("lng", 1);
    for canonical in ["lang", "leng", "ling", "long"] {
        assert!(
            missing_nasal_vowel.edges_from(0).iter().any(|edge| {
                edge.syllable.as_deref() == Some(canonical) && edge.correction_edits == 1
            }),
            "lng should derive {canonical}"
        );
    }

    let toned = PinyinGraph::new("xiǎn", 1);
    assert!(!toned
        .edges_from(0)
        .iter()
        .any(|edge| { edge.end == 4 && edge.syllable.as_deref() == Some("xian") }));
}

#[test]
fn untoned_split_enumerator_keeps_ambiguous_syllabifications() {
    assert_eq!(
        split_pinyin_paths("xian"),
        vec![
            vec!["xian".to_owned()],
            vec!["xi".to_owned(), "an".to_owned()]
        ]
    );
}

#[test]
fn pinyin_graph_accepts_u_v_aliases_as_canonical_syllables() {
    let graph = PinyinGraph::new("qvnue", 0);
    assert!(graph
        .edges_from(0)
        .iter()
        .any(|edge| edge.end == 2 && edge.syllable.as_deref() == Some("qu")));
    assert!(graph
        .edges_from(2)
        .iter()
        .any(|edge| edge.end == 5 && edge.syllable.as_deref() == Some("nve")));
}

#[test]
fn pinyin_graph_limits_syllables_to_six_letters() {
    let graph = PinyinGraph::new("zhuang", 0);
    assert!(graph
        .edges_from(0)
        .iter()
        .any(|edge| edge.end == 6 && edge.syllable.as_deref() == Some("zhuang")));
    let longer = PinyinGraph::new("zhuangn", 0);
    assert!(!longer.edges_from(0).iter().any(|edge| edge.end == 7));
}

#[test]
fn pinyin_split_handles_maximum_length_input_as_short_syllables() {
    let code = "a".repeat(64);
    let syllables = split_pinyin(&code).expect("repeated one-letter syllables should split");
    assert_eq!(syllables, vec!["a".to_owned(); 64]);
}

#[test]
fn pinyin_aliases_are_canonicalized_without_crossing_apostrophes() {
    assert_eq!(canonicalize_code("lue"), "lve");
    assert_eq!(canonicalize_code("nue"), "nve");
    assert_eq!(canonicalize_code("luehao"), "lvehao");
    assert_eq!(canonicalize_code("qvnue"), "qunve");
    assert_eq!(canonicalize_code("jv'xv"), "ju'xu");
    assert_eq!(canonicalize_code("qunve"), "qunve");
    assert_eq!(canonicalize_code("lu'e"), "lu'e");
    assert_eq!(split_pinyin("lve"), Some(vec!["lve".to_owned()]));
    assert_eq!(split_pinyin("nve"), Some(vec!["nve".to_owned()]));
}

#[test]
fn pinyin_queries_distinguish_single_vowel_and_multi_syllable_paths() {
    for syllable in ["a", "de", "shi", "ju", "wo", "lv", "nv"] {
        assert!(is_single_vowel_syllable(syllable), "{syllable}");
    }
    for syllable in ["ai", "xian", "lve", "er"] {
        assert!(!is_single_vowel_syllable(syllable), "{syllable}");
    }
    assert!(!has_multi_syllable_path("de"));
    assert!(has_multi_syllable_path("xian"));
    assert!(has_multi_syllable_path("xi'an"));
}

#[test]
fn dictionary_readings_form_complete_syllables_and_reach_correction() {
    for syllable in [
        "cei", "den", "dia", "din", "fiao", "hng", "kei", "len", "lo", "nun", "shei", "tei",
        "wong", "zhei",
    ] {
        assert_eq!(split_pinyin(syllable), Some(vec![syllable.to_owned()]));
        assert!(
            PinyinGraph::new(syllable, 0)
                .edges_from(0)
                .iter()
                .any(|edge| {
                    edge.end == syllable.len() && edge.syllable.as_deref() == Some(syllable)
                }),
            "{syllable}"
        );
    }
    assert!(PinyinGraph::new("sheo", 1)
        .edges_from(0)
        .iter()
        .any(|edge| {
            edge.end == 4 && edge.syllable.as_deref() == Some("shei") && edge.correction_edits == 1
        }));
}

#[test]
fn covering_start_matches_keep_every_repeated_reading_position() {
    let reading = vec!["ni".to_owned(), "hao".to_owned()];
    let expected: std::collections::BTreeSet<usize> = [0, 5, 10, 15, 20].into_iter().collect();

    let four = "nihao".repeat(4);
    let four_matches =
        PinyinGraph::new(&four, 0).matches_reading_covering_starts(&reading, 0, 128, 1);
    assert_eq!(
        four_matches
            .iter()
            .map(|matched| matched.start)
            .collect::<std::collections::BTreeSet<_>>(),
        [0, 5, 10, 15].into_iter().collect()
    );

    let five = "nihao".repeat(5);
    let five_matches =
        PinyinGraph::new(&five, 0).matches_reading_covering_starts(&reading, 0, 128, 1);
    assert_eq!(
        five_matches
            .iter()
            .map(|matched| matched.start)
            .collect::<std::collections::BTreeSet<_>>(),
        expected
    );

    let capped = PinyinGraph::new(&five, 0).matches_reading(&reading, 0, 128, 4);
    assert!(!capped.iter().any(|matched| matched.start == 0));
}
