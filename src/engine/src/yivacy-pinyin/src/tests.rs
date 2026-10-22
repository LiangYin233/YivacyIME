use super::{
    abbreviation_forms, canonicalize_code, for_each_abbreviation_prefix, has_multi_syllable_path,
    is_pinyin_syllable, is_single_vowel_syllable, legacy_alias_code, split_pinyin,
    split_pinyin_paths, PinyinGraph,
};

fn legacy_matches_reading(
    graph: &PinyinGraph,
    reading: &[String],
    max_edits: u8,
    max_states_per_start: usize,
    limit: usize,
) -> Vec<super::PinyinGraphMatch> {
    if reading.is_empty()
        || graph.input_len == 0
        || max_edits > super::ENGINE_RULES.pinyin.max_correction_edits
        || max_states_per_start == 0
        || limit == 0
    {
        return Vec::new();
    }

    let mut matches = std::collections::BTreeMap::<(usize, usize, bool), (i32, u8, u8)>::new();
    for start in 0..graph.input_len {
        let mut pending = std::collections::BinaryHeap::new();
        pending.push(std::cmp::Reverse((0i32, 0u8, 0u8, start, 0usize)));
        let mut best_seen = std::collections::BTreeMap::from([((start, 0usize, 0u8), (0i32, 0u8))]);
        let mut scheduled = 1usize;
        let mut visited = 0usize;

        while let Some(std::cmp::Reverse((
            penalty,
            edits,
            corrected_syllables,
            position,
            reading_index,
        ))) = pending.pop()
        {
            if best_seen
                .get(&(position, reading_index, corrected_syllables))
                .is_some_and(|best| *best < (penalty, edits))
            {
                continue;
            }
            if visited >= max_states_per_start {
                break;
            }
            visited += 1;

            if reading_index == reading.len() {
                matches
                    .entry((start, position, false))
                    .and_modify(|best| *best = (*best).min((penalty, edits, corrected_syllables)))
                    .or_insert((penalty, edits, corrected_syllables));
            }

            for edge in graph.matching_edges_from(position) {
                let next_edits = edits.saturating_add(edge.correction_edits);
                let next_corrected_syllables =
                    corrected_syllables.saturating_add(edge.correction_syllables);
                if next_edits > max_edits {
                    continue;
                }
                let next_penalty = penalty.saturating_add(edge.match_penalty);
                let Some(syllable) = edge.syllable.as_deref() else {
                    if reading_index == reading.len() {
                        matches
                            .entry((start, edge.end, false))
                            .and_modify(|best| {
                                *best = (*best).min((
                                    next_penalty,
                                    next_edits,
                                    next_corrected_syllables,
                                ))
                            })
                            .or_insert((next_penalty, next_edits, next_corrected_syllables));
                    }
                    legacy_schedule_reading_state(
                        &mut pending,
                        &mut best_seen,
                        &mut scheduled,
                        (edge.end, reading_index, next_corrected_syllables),
                        next_penalty,
                        next_edits,
                        max_states_per_start,
                    );
                    continue;
                };

                if reading_index == reading.len() || reading[reading_index] != syllable {
                    continue;
                }
                if edge.is_partial {
                    if reading_index + 1 == reading.len() && edge.end == graph.input_len {
                        matches
                            .entry((start, edge.end, true))
                            .and_modify(|best| {
                                *best = (*best).min((
                                    next_penalty,
                                    next_edits,
                                    next_corrected_syllables,
                                ))
                            })
                            .or_insert((next_penalty, next_edits, next_corrected_syllables));
                    }
                    continue;
                }
                legacy_schedule_reading_state(
                    &mut pending,
                    &mut best_seen,
                    &mut scheduled,
                    (edge.end, reading_index + 1, next_corrected_syllables),
                    next_penalty,
                    next_edits,
                    max_states_per_start,
                );
            }
        }
    }

    let mut result: Vec<_> = matches
        .into_iter()
        .map(
            |(
                (start, end, is_partial),
                (match_penalty, correction_edits, correction_syllables),
            )| {
                super::PinyinGraphMatch {
                    start,
                    end,
                    correction_edits,
                    correction_syllables,
                    match_penalty,
                    is_partial,
                }
            },
        )
        .collect();
    result.sort_by(|left, right| {
        left.match_penalty
            .cmp(&right.match_penalty)
            .then_with(|| left.correction_edits.cmp(&right.correction_edits))
            .then_with(|| right.end.cmp(&left.end))
            .then_with(|| left.start.cmp(&right.start))
            .then_with(|| left.is_partial.cmp(&right.is_partial))
    });
    result.truncate(limit);
    result
}

fn legacy_schedule_reading_state(
    pending: &mut std::collections::BinaryHeap<std::cmp::Reverse<(i32, u8, u8, usize, usize)>>,
    best_seen: &mut std::collections::BTreeMap<(usize, usize, u8), (i32, u8)>,
    scheduled: &mut usize,
    state: (usize, usize, u8),
    penalty: i32,
    edits: u8,
    max_states: usize,
) {
    let score = (penalty, edits);
    if let Some(best) = best_seen.get_mut(&state) {
        if *best <= score {
            return;
        }
        *best = score;
    } else {
        if *scheduled >= max_states {
            return;
        }
        best_seen.insert(state, score);
        *scheduled += 1;
    }
    pending.push(std::cmp::Reverse((
        penalty, edits, state.2, state.0, state.1,
    )));
}

#[test]
fn matches_reading_reuses_start_state_without_changing_legacy_results() {
    let cases = [
        (
            "nihaosh",
            vec![
                vec!["ni", "hao"],
                vec!["ni", "hao", "shi"],
                vec!["ni", "hao", "shi", "jie"],
            ],
        ),
        ("ni'hao", vec![vec!["ni", "hao"], vec!["hao"]]),
        ("''ni", vec![vec!["ni"]]),
        ("nh", vec![vec!["ni", "hao"]]),
        ("sji", vec![vec!["shi"], vec!["zhi"]]),
        ("dji", vec![vec!["shi"]]),
        ("zih", vec![vec!["zhi"], vec!["shi"]]),
        ("xqz", vec![vec!["ni"]]),
    ];

    for (code, readings) in cases {
        let graph = PinyinGraph::new(code, 2);
        for syllables in readings {
            let reading: Vec<_> = syllables.into_iter().map(str::to_owned).collect();
            for max_edits in 0..=2 {
                for max_states in [0, 1, 2, 4, 32, 128] {
                    for limit in [0, 1, 4, 16] {
                        assert_eq!(
                            graph.matches_reading(&reading, max_edits, max_states, limit),
                            legacy_matches_reading(
                                &graph,
                                &reading,
                                max_edits,
                                max_states,
                                limit,
                            ),
                            "code={code}, reading={reading:?}, edits={max_edits}, states={max_states}, limit={limit}",
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn pinyin_abbreviation_forms_cover_initial_and_hybrid_queries() {
    assert_eq!(
        split_pinyin("nihao"),
        Some(vec!["ni".to_owned(), "hao".to_owned()])
    );
    let forms = abbreviation_forms("nihao");
    assert!(forms.contains(&"nh".to_owned()));
    assert!(forms.contains(&"nhao".to_owned()));
    assert_eq!(abbreviation_forms("woa"), vec!["wa".to_owned()]);
    assert!(abbreviation_forms("zhihui").contains(&"zhh".to_owned()));
    assert!(abbreviation_forms("chengshi").contains(&"chsh".to_owned()));
    assert!(abbreviation_forms("xian").contains(&"xa".to_owned()));
}

#[test]
fn pinyin_abbreviation_prefixes_include_single_and_retroflex_initials() {
    let prefixes = |syllable| {
        let mut lengths = Vec::new();
        for_each_abbreviation_prefix(syllable, |length| lengths.push(length));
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
    use std::sync::Arc;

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
    use yivacy_rules::decoder::{PARTIAL_PREFIX_PENALTY_Q16, SPELLING_OMISSION_PENALTY_Q16};

    let one_letter = PinyinGraph::new("z", 0);
    let zhi = one_letter.matches_reading(&["zhi".to_owned()], 0, 128, 16);
    assert!(zhi.iter().any(|matched| {
        matched.start == 0
            && matched.end == 1
            && !matched.is_partial
            && matched.match_penalty == super::SPELLING_ABBREVIATION_PENALTY_Q16
    }));

    let two_letter = PinyinGraph::new("zh", 0);
    let zhi = two_letter.matches_reading(&["zhi".to_owned()], 0, 128, 16);
    assert!(zhi.iter().any(|matched| {
        matched.start == 0
            && matched.end == 2
            && !matched.is_partial
            && matched.match_penalty == super::SPELLING_ABBREVIATION_PENALTY_Q16
    }));

    let retroflexes = PinyinGraph::new("chsh", 0);
    let cheng_shi =
        retroflexes.matches_reading(&["cheng".to_owned(), "shi".to_owned()], 0, 128, 16);
    assert!(cheng_shi.iter().any(|matched| {
        matched.start == 0
            && matched.end == 4
            && !matched.is_partial
            && matched.match_penalty == 2 * super::SPELLING_ABBREVIATION_PENALTY_Q16
    }));

    let strict_prefix = PinyinGraph::new("ni", 0);
    let niang = strict_prefix.matches_reading(&["niang".to_owned()], 0, 128, 16);
    assert!(niang.iter().any(|matched| {
        matched.start == 0
            && matched.end == 2
            && matched.is_partial
            && matched.match_penalty
                == 3 * SPELLING_OMISSION_PENALTY_Q16 + PARTIAL_PREFIX_PENALTY_Q16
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
    assert_eq!(legacy_alias_code("lve"), Some("lue".to_owned()));
    assert_eq!(legacy_alias_code("nvehao"), Some("nuehao".to_owned()));
    assert_eq!(legacy_alias_code("qunve"), Some("qvnue".to_owned()));
    assert_eq!(legacy_alias_code("lu'e"), None);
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
    let four_matches = PinyinGraph::new(&four, 0)
        .matches_reading_covering_starts(&reading, 0, 128, 1);
    assert_eq!(
        four_matches
            .iter()
            .map(|matched| matched.start)
            .collect::<std::collections::BTreeSet<_>>(),
        [0, 5, 10, 15].into_iter().collect()
    );

    let five = "nihao".repeat(5);
    let five_matches = PinyinGraph::new(&five, 0)
        .matches_reading_covering_starts(&reading, 0, 128, 1);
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
