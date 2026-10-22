use super::{decode_jsonl_entries, DictionaryEntry, MemoryDictionary};
use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap};
use yivacy_pinyin::{PinyinGraph, SPELLING_ABBREVIATION_PENALTY_Q16};
use yivacy_types::ErrorCode;

type LegacyGraphMatchIndex = BTreeMap<(usize, String, Vec<String>, bool), (i32, u8)>;

#[test]
fn corpus_weight_statistics_follow_merged_entries_and_empty_corpora() {
    let empty = MemoryDictionary::new([]);
    assert_eq!(empty.total_weight(), 0);
    assert_eq!(empty.minimum_positive_weight(), None);
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("清", ["qing"], 10),
        DictionaryEntry::from_syllables("清", ["qing"], 20),
        DictionaryEntry::from_syllables("请", ["qing"], 7),
        DictionaryEntry::from_syllables("罄", ["qing"], 0),
    ]);
    assert_eq!(dictionary.total_weight(), 27);
    assert_eq!(dictionary.minimum_positive_weight(), Some(7));
    assert_eq!(dictionary.zero_weight_count(), 1);
}

fn legacy_retain_graph_match(
    dictionary: &MemoryDictionary,
    matches: &mut LegacyGraphMatchIndex,
    end: usize,
    reading_index: usize,
    is_partial: bool,
    penalty: i32,
    edits: u8,
) {
    let reading = &dictionary.readings[reading_index];
    matches
        .entry((
            end,
            reading.code.clone(),
            reading.syllables.clone(),
            is_partial,
        ))
        .and_modify(|best| *best = (*best).min((penalty, edits)))
        .or_insert((penalty, edits));
}

fn legacy_schedule_graph_state(
    pending: &mut BinaryHeap<Reverse<(i32, u8, usize, usize)>>,
    best_seen: &mut BTreeMap<(usize, usize), (i32, u8)>,
    scheduled_states: &mut usize,
    state: (usize, usize),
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
        if *scheduled_states >= max_states {
            return;
        }
        best_seen.insert(state, score);
        *scheduled_states += 1;
    }
    pending.push(Reverse((penalty, edits, state.0, state.1)));
}

fn legacy_graph_matches_for_start(
    dictionary: &MemoryDictionary,
    graph: &PinyinGraph,
    string_children: &[BTreeMap<String, usize>],
    start: usize,
    max_edits: u8,
    max_states: usize,
    limit: usize,
) -> Vec<(super::PinyinCodeMatch, i32)> {
    let mut pending = BinaryHeap::from([Reverse((0i32, 0u8, start, 0usize))]);
    let mut best_seen = BTreeMap::from([((start, 0usize), (0i32, 0u8))]);
    let mut matches = BTreeMap::new();
    let mut scheduled_states = 1usize;
    let mut visited = 0usize;

    while let Some(Reverse((penalty, edits, position, node_index))) = pending.pop() {
        if best_seen
            .get(&(position, node_index))
            .is_some_and(|best| *best < (penalty, edits))
        {
            continue;
        }
        if visited >= max_states {
            break;
        }
        visited += 1;
        if let Some(reading_index) = dictionary.spelling_index[node_index].reading {
            legacy_retain_graph_match(
                dictionary,
                &mut matches,
                position,
                reading_index,
                false,
                penalty,
                edits,
            );
        }

        for edge in graph.matching_edges_from(position) {
            let next_edits = edits.saturating_add(edge.correction_edits);
            if next_edits > max_edits {
                continue;
            }
            let next_penalty = penalty.saturating_add(edge.match_penalty);
            let Some(syllable) = edge.syllable.as_deref() else {
                if let Some(reading_index) = dictionary.spelling_index[node_index].reading {
                    legacy_retain_graph_match(
                        dictionary,
                        &mut matches,
                        edge.end,
                        reading_index,
                        false,
                        next_penalty,
                        next_edits,
                    );
                }
                legacy_schedule_graph_state(
                    &mut pending,
                    &mut best_seen,
                    &mut scheduled_states,
                    (edge.end, node_index),
                    next_penalty,
                    next_edits,
                    max_states,
                );
                continue;
            };
            let Some(next_node) = string_children[node_index].get(syllable).copied() else {
                continue;
            };
            if edge.is_partial {
                if let Some(reading_index) = dictionary.spelling_index[next_node].reading {
                    legacy_retain_graph_match(
                        dictionary,
                        &mut matches,
                        edge.end,
                        reading_index,
                        true,
                        next_penalty,
                        next_edits,
                    );
                }
                continue;
            }
            legacy_schedule_graph_state(
                &mut pending,
                &mut best_seen,
                &mut scheduled_states,
                (edge.end, next_node),
                next_penalty,
                next_edits,
                max_states,
            );
        }
    }

    let mut ranked = matches
        .into_iter()
        .map(
            |((end, code, syllables, is_partial), (match_penalty, correction_edits))| {
                let weight = dictionary
                    .lookup_reading(&code, &syllables, 1)
                    .next()
                    .map_or(0, |entry| entry.weight);
                (
                    super::PinyinCodeMatch {
                        start,
                        end,
                        code,
                        correction_edits,
                        correction_syllables: correction_edits.min(syllables.len() as u8),
                        syllables,
                        match_penalty,
                        is_partial,
                    },
                    weight,
                )
            },
        )
        .collect::<Vec<_>>();
    let order = super::pinyin_code_match_order;
    if ranked.len() > limit {
        ranked.select_nth_unstable_by(limit, order);
        ranked.truncate(limit);
    }
    ranked.sort_unstable_by(order);
    ranked
}

fn legacy_codes_matching_pinyin_graph(
    dictionary: &MemoryDictionary,
    graph: &PinyinGraph,
    max_edits: u8,
    max_states_per_start: usize,
    limit: usize,
) -> Vec<super::PinyinCodeMatch> {
    let string_children = dictionary
        .spelling_index
        .iter()
        .map(|node| {
            node.children
                .iter()
                .map(|child| (child.syllable.clone(), child.node_index))
                .collect::<BTreeMap<_, _>>()
        })
        .collect::<Vec<_>>();
    let mut ranked = Vec::new();
    for start in 0..graph.input_len() {
        ranked.extend(legacy_graph_matches_for_start(
            dictionary,
            graph,
            &string_children,
            start,
            max_edits,
            max_states_per_start,
            limit,
        ));
    }
    if ranked.len() > limit {
        ranked.select_nth_unstable_by(limit, super::pinyin_code_match_order);
        ranked.truncate(limit);
    }
    ranked.sort_unstable_by(super::pinyin_code_match_order);
    ranked.into_iter().map(|(matched, _)| matched).collect()
}

#[test]
fn duplicate_entries_merge_by_max_and_sort_deterministically() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("词", ["ci"], 1),
        DictionaryEntry::from_syllables("字", ["ci"], 3),
        DictionaryEntry::from_syllables("词", ["ci"], 5),
    ]);
    assert_eq!(dictionary.lookup("ci", 10)[0].text, "词");
    assert_eq!(dictionary.lookup("ci", 10)[0].weight, 5);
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
    assert_eq!(dictionary.lookup("qu", 8)[0].text, "去");
    assert_eq!(dictionary.lookup("nve", 8)[0].text, "女");
    assert_eq!(dictionary.lookup("junve", 8)[0].text, "剧女");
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
    use std::sync::Arc;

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

    let mut edge_end = 0;
    for (index, node) in dictionary.pinyin_code_index.iter().enumerate() {
        assert_eq!(node.children.start, edge_end);
        let edges = &dictionary.pinyin_code_edges[node.children.clone()];
        assert!(edges.windows(2).all(|pair| pair[0].0 < pair[1].0));
        assert!(edges
            .iter()
            .all(|&(_, child)| index < child && child < dictionary.pinyin_code_index.len()));
        edge_end = node.children.end;
    }
    assert_eq!(edge_end, dictionary.pinyin_code_edges.len());
    assert_eq!(edge_end + 1, dictionary.pinyin_code_index.len());
    assert_eq!(
        dictionary.ranked_codes_with_prefix("a", 3, 3),
        vec!["ab", "abz", "a"]
    );

    let mut pending = vec![(0, Vec::new())];
    let mut terminal_codes = Vec::new();
    while let Some((index, path)) = pending.pop() {
        let node = &dictionary.pinyin_code_index[index];
        if let Some(code) = &node.code {
            assert_eq!(path, code.as_bytes());
            terminal_codes.push(code.as_str());
        }
        for &(byte, child) in &dictionary.pinyin_code_edges[node.children.clone()] {
            let mut child_path = path.clone();
            child_path.push(byte);
            pending.push((child, child_path));
        }
    }
    terminal_codes.sort();
    assert_eq!(
        terminal_codes,
        dictionary
            .entries
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>()
    );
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
            code: "ni",
            byte_len: 2,
        }]
    );
    assert!(prefixes.is_input_prefix());

    let mut diverged = dictionary.matching_code_prefixes("nihaox");
    let matches = diverged.by_ref().collect::<Vec<_>>();
    assert_eq!(
        matches
            .iter()
            .map(|matched| matched.code)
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
fn global_pinyin_top_k_matches_a_materialized_full_sort() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("你", ["ni"], 100),
        DictionaryEntry::from_syllables("好", ["hao"], 80),
        DictionaryEntry::from_syllables("你好", ["ni", "hao"], 500),
        DictionaryEntry::from_syllables("先", ["xian"], 60),
        DictionaryEntry::from_syllables("西安", ["xi", "an"], 400),
        DictionaryEntry::from_syllables("好你", ["hao", "ni"], 120),
    ]);
    let graph = PinyinGraph::new("nihaoxian", 1);
    let limit = 5;
    let mut materialized = Vec::new();
    let mut scratch = super::PinyinGraphSearchScratch::default();
    scratch
        .decode_graph_edges(&graph, &dictionary.syllable_id_by_text, None)
        .expect("uncancelled graph decoding");
    for start in 0..graph.input_len() {
        let cached = dictionary
            .search_pinyin_graph_start(start, 1, 512, limit, None, &mut scratch)
            .expect("uncancelled dictionary search");
        materialized.extend(cached.matches.iter().map(|matched| {
            let reading = &dictionary.readings[matched.reading_index];
            (
                super::PinyinCodeMatch {
                    start,
                    end: matched.end,
                    code: reading.code.clone(),
                    syllables: reading.syllables.clone(),
                    correction_edits: matched.correction_edits,
                    correction_syllables: matched.correction_syllables,
                    match_penalty: matched.match_penalty,
                    is_partial: matched.is_partial,
                },
                reading.max_weight,
            )
        }));
    }
    if materialized.len() > limit {
        materialized.select_nth_unstable_by(limit, super::pinyin_code_match_order);
        materialized.truncate(limit);
    }
    materialized.sort_unstable_by(super::pinyin_code_match_order);
    let expected = materialized
        .into_iter()
        .map(|(matched, _)| matched)
        .collect::<Vec<_>>();

    assert_eq!(
        dictionary.codes_matching_pinyin_graph(&graph, 1, 512, limit),
        expected
    );
}

#[test]
fn indexed_graph_walk_matches_legacy_string_trie_across_budgets_and_limits() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("你", ["ni"], 100),
        DictionaryEntry::from_syllables("尼", ["ni"], 70),
        DictionaryEntry::from_syllables("好", ["hao"], 80),
        DictionaryEntry::from_syllables("你好", ["ni", "hao"], 500),
        DictionaryEntry::from_syllables("先", ["xian"], 60),
        DictionaryEntry::from_syllables("西安", ["xi", "an"], 400),
        DictionaryEntry::from_syllables("中", ["zhong"], 90),
        DictionaryEntry::from_syllables("国", ["guo"], 85),
        DictionaryEntry::from_syllables("中国", ["zhong", "guo"], 600),
    ]);

    for (input, graph_edits) in [("nihaoxian", 0), ("nihaoxian", 1), ("zhongguo", 2)] {
        let graph = PinyinGraph::new(input, graph_edits);
        for max_edits in 0..=graph_edits {
            for max_states in [1, 3, 17, 512] {
                for limit in [1, 3, 16] {
                    assert_eq!(
                        dictionary.codes_matching_pinyin_graph(
                            &graph,
                            max_edits,
                            max_states,
                            limit
                        ),
                        legacy_codes_matching_pinyin_graph(
                            &dictionary,
                            &graph,
                            max_edits,
                            max_states,
                            limit
                        ),
                        "input={input}, graph_edits={graph_edits}, max_edits={max_edits}, states={max_states}, limit={limit}"
                    );
                }
            }
        }
    }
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
        dictionary.lookup("luer", 1).to_vec()
    );
    assert!(super::decode_jsonl_entries(
        r#"{"text":"先","code":"xi'an","weight":1,"syllables":["xian"]}"#
    )
    .is_err());
}
