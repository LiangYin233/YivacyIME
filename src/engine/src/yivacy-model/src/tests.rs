macro_rules! yivacy_tests {
    (model) => {
        use super::{
            abbreviation_candidates, beam_candidates, best_segments,
            beam_candidates_with_octagram_cancellable,
            beam_candidates_with_user_context_analysis,
            beam_candidates_with_user_context_analysis_cached,
            beam_candidates_with_user_context_settings, best_segments_cancellable,
            best_segments_with_analysis_cancellable, correction_candidates_with_analysis,
            correction_candidates_with_context, correction_candidates_with_context_cancellable,
            correction_candidates_with_user_context_analysis,
            correction_candidates_with_user_context_analysis_cached,
            exact_candidates, exact_candidates_with_ranking, prefix_candidates, prefix_candidates_with_analysis,
            prefix_unit_candidates, prefix_unit_candidates_with_analysis, prefix_unit_candidates_with_ranking, BeamSearchSettings,
            SegmentationAnalysis, segment_edges, segment_edges_cancellable,
            correction_candidates_from_paths, BeamScoreCache, ContextModel, PartialPath, SharedPathNode,
            CORRECTION_EDIT_PENALTY_Q16, MAX_CORRECTION_CANDIDATES, MAX_PREFIX_ENTRIES,
        };
        use std::sync::atomic::AtomicBool;
        use std::sync::{Arc, OnceLock};
        use yivacy_dict::{DictionaryEntry, MemoryDictionary};
        use yivacy_types::{CandidateKind, ContextScoreSnapshot, SegmentKind};

        struct LearnedWordSnapshot(Vec<yivacy_types::LearnedWord>);

        impl ContextScoreSnapshot for LearnedWordSnapshot {
            fn score_q16(&self, _previous_word: &str, _next_word: &str) -> i32 {
                0
            }

            fn learned_words(&self) -> &[yivacy_types::LearnedWord] {
                &self.0
            }
        }

        #[test]
        fn learned_phrase_reading_can_differ_from_raw_input_code() {
            let dictionary = MemoryDictionary::new(std::iter::empty::<DictionaryEntry>());
            let snapshot = LearnedWordSnapshot(vec![yivacy_types::LearnedWord {
                code: "nh".to_owned(),
                text: "你好".to_owned(),
                reading: vec!["ni".to_owned(), "hao".to_owned()],
                preference_q16: 4_096,
            }]);

            let candidates = beam_candidates_with_user_context_settings(
                &dictionary,
                "nihao",
                BeamSearchSettings::new(8, 8),
                None,
                &[],
                Some(&snapshot),
            );

            assert!(candidates
                .iter()
                .any(|candidate| candidate.candidate.text == "你好"));
        }

        #[test]
        fn unrelated_popular_learned_words_do_not_hide_a_matching_phrase() {
            let dictionary = MemoryDictionary::new(std::iter::empty::<DictionaryEntry>());
            let mut learned_words = (0..super::MAX_LEARNED_WORDS_PER_SEARCH)
                .map(|index| yivacy_types::LearnedWord {
                    code: "wo".to_owned(),
                    text: format!("无关{index}"),
                    reading: vec!["wo".to_owned()],
                    preference_q16: 100_000,
                })
                .collect::<Vec<_>>();
            learned_words.push(yivacy_types::LearnedWord {
                code: "nihao".to_owned(),
                text: "目标词".to_owned(),
                reading: vec!["ni".to_owned(), "hao".to_owned()],
                preference_q16: 1,
            });
            let snapshot = LearnedWordSnapshot(learned_words);

            let candidates = beam_candidates_with_user_context_settings(
                &dictionary,
                "nihao",
                BeamSearchSettings::new(8, 8),
                None,
                &[],
                Some(&snapshot),
            );

            assert!(candidates
                .iter()
                .any(|candidate| candidate.candidate.text == "目标词"));
        }

        #[test]
        fn cancelled_model_search_stops_before_returning_partial_results() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("中", "zhong", 100),
                DictionaryEntry::new("国", "guo", 90),
            ]);
            let cancellation = AtomicBool::new(true);

            assert!(segment_edges_cancellable(&dictionary, "zhongguo", &cancellation).is_none());
            assert!(best_segments_cancellable(&dictionary, "zhongguo", &cancellation)
                .unwrap()
                .is_none());
            assert!(beam_candidates_with_octagram_cancellable(
                &dictionary,
                "zhongguo",
                64,
                64,
                None,
                &cancellation,
            )
            .is_none());
            assert!(correction_candidates_with_context_cancellable(
                &dictionary,
                "zhongguo",
                64,
                8,
                1,
                None,
                &cancellation,
            )
            .is_none());
        }

        struct PairContextScore(i32);

        #[test]
        fn ranked_recall_discards_choices_when_cancelled_during_scoring() {
            let dictionary = MemoryDictionary::new([DictionaryEntry::new("书", "shu", 100)]);
            let analysis = SegmentationAnalysis::new(&dictionary, "shufu", 0);
            let cancellation = AtomicBool::new(false);
            assert!(exact_candidates_with_ranking(
                &dictionary,
                "shu",
                CandidateKind::Character,
                35,
                |_| cancellation.store(true, std::sync::atomic::Ordering::Release),
                Some(&cancellation),
            ).is_none());
            cancellation.store(false, std::sync::atomic::Ordering::Release);
            assert!(prefix_unit_candidates_with_ranking(
                &dictionary,
                &analysis,
                CandidateKind::Character,
                35,
                |_| cancellation.store(true, std::sync::atomic::Ordering::Release),
                Some(&cancellation),
            ).is_none());
        }

        impl ContextScoreSnapshot for PairContextScore {
            fn score_q16(&self, previous_word: &str, next_word: &str) -> i32 {
                if previous_word == "你" && next_word == "好" {
                    self.0
                } else {
                    0
                }
            }
        }

        #[test]
        fn context_weight_is_an_independent_percentage_control() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("你", "ni", 100),
                DictionaryEntry::new("好", "hao", 100),
            ]);
            let context = PairContextScore(50_000);
            let score_at_zero = beam_candidates_with_user_context_settings(
                &dictionary,
                "nihao",
                BeamSearchSettings::new(64, 8).with_context_settings(0, 32, 3),
                None,
                &[],
                Some(&context),
            )[0]
                .candidate
                .score_q16;
            let score_at_twenty = beam_candidates_with_user_context_settings(
                &dictionary,
                "nihao",
                BeamSearchSettings::new(64, 8).with_context_settings(20, 32, 3),
                None,
                &[],
                Some(&context),
            )[0]
                .candidate
                .score_q16;
            assert_eq!(score_at_twenty - score_at_zero, 10_000);
        }

        #[test]
        fn boundary_penalty_controls_the_preferred_segmentation() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("甲乙", "nihao", 100),
                DictionaryEntry::new("甲", "ni", 10_000),
                DictionaryEntry::new("乙", "hao", 10_000),
            ]);
            let without_penalty = beam_candidates_with_user_context_settings(
                &dictionary,
                "nihao",
                BeamSearchSettings::new(64, 8).with_context_settings(20, 0, 3),
                None,
                &[],
                None,
            );
            let with_high_penalty = beam_candidates_with_user_context_settings(
                &dictionary,
                "nihao",
                BeamSearchSettings::new(64, 8).with_context_settings(20, 64, 3),
                None,
                &[],
                None,
            );
            assert_eq!(without_penalty[0].candidate.text, "甲乙");
            assert_eq!(without_penalty[0].token_path.len(), 2);
            assert_eq!(with_high_penalty[0].candidate.text, "甲乙");
            assert_eq!(with_high_penalty[0].token_path.len(), 1);
        }

        #[test]
        fn beam_keeps_multiple_text_paths_for_each_two_word_context() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("你", "ni", 100),
                DictionaryEntry::new("泥", "ni", 100),
                DictionaryEntry::new("好", "hao", 100),
                DictionaryEntry::new("中", "zhong", 100),
                DictionaryEntry::new("国", "guo", 100),
            ]);
            let candidates = beam_candidates_with_user_context_settings(
                &dictionary,
                "nihaozhongguo",
                BeamSearchSettings::new(64, 64).with_context_settings(20, 32, 2),
                None,
                &[],
                None,
            );
            let texts = candidates
                .iter()
                .map(|candidate| candidate.candidate.text.as_str())
                .collect::<Vec<_>>();
            assert!(texts.contains(&"你好中国"));
            assert!(texts.contains(&"泥好中国"));
            assert!(candidates.len() >= 2);
        }

        struct BenchmarkContext {
            previous: String,
            next: String,
            score_q16: i32,
        }

        impl ContextScoreSnapshot for BenchmarkContext {
            fn score_q16(&self, previous_word: &str, next_word: &str) -> i32 {
                if previous_word == self.previous && next_word == self.next {
                    self.score_q16
                } else {
                    0
                }
            }
        }

        #[test]
        fn hand_labeled_decoder_benchmark_selects_balanced_scoring_parameters() {
            let fixture: serde_json::Value = serde_json::from_str(include_str!(
                "../tests/fixtures/decoder-benchmark.json"
            ))
            .expect("decoder benchmark fixture should be valid JSON");
            let cases = fixture["cases"]
                .as_array()
                .expect("benchmark cases should be an array");
            assert!(cases.len() >= 30);
            for tag in ["homophone", "segmentation", "context"] {
                assert!(cases.iter().filter(|case| case["tag"] == tag).count() >= 6);
            }

            fn evaluate(
                cases: &[serde_json::Value],
                paths_per_context: usize,
                context_weight_percent: u8,
                boundary_penalty_units: u8,
                length_bonus_per_character_q16: i32,
                octagram_q16_per_score_point: f64,
            ) -> (usize, usize, usize, usize) {
                let mut top1 = 0;
                let mut top3 = 0;
                let mut preferred_paths = 0;
                let mut diverse_texts = 0;
                for case in cases {
                    let entries = case["entries"]
                        .as_array()
                        .expect("each case should include dictionary entries")
                        .iter()
                        .map(|entry| {
                            DictionaryEntry::new(
                                entry[0].as_str().unwrap().to_owned(),
                                entry[1].as_str().unwrap().to_owned(),
                                i32::try_from(entry[2].as_i64().unwrap()).unwrap(),
                            )
                        });
                    let dictionary = MemoryDictionary::new(entries);
                    let history = case["history"]
                        .as_array()
                        .map(|history| {
                            history
                                .iter()
                                .map(|word| super::LearningToken {
                                    code: String::new(),
                                    text: word.as_str().unwrap().to_owned(),
                                    reading: Vec::new(),
                                })
                                .collect::<Vec<_>>()
                        })
                        .unwrap_or_default();
                    let context = case.get("boost").map(|boost| BenchmarkContext {
                        previous: boost["previous"].as_str().unwrap().to_owned(),
                        next: boost["next"].as_str().unwrap().to_owned(),
                        score_q16: i32::try_from(boost["score_q16"].as_i64().unwrap()).unwrap(),
                    });
                    let candidates = super::beam_candidates_with_model_settings(
                        &dictionary,
                        case["code"].as_str().unwrap(),
                        super::BeamScoringContext {
                            context_model: None,
                            octagram: None,
                            initial_context: &history,
                            user_context: context
                                .as_ref()
                                .map(|context| context as &dyn ContextScoreSnapshot),
                        },
                        super::BeamModelSettings {
                            search: BeamSearchSettings::new(64, 64).with_context_settings(
                                context_weight_percent,
                                boundary_penalty_units,
                                paths_per_context,
                            ),
                            length_bonus_per_character_q16,
                            octagram_q16_per_score_point,
                        },
                        None,
                        None,
                    )
                    .expect("offline benchmark search should complete");
                    let preferred = case["preferred"].as_str().unwrap();
                    if candidates
                        .first()
                        .is_some_and(|candidate| candidate.candidate.text == preferred)
                    {
                        top1 += 1;
                    }
                    if let Some(preferred_path) = case["preferred_path"].as_array() {
                        if candidates.first().is_some_and(|candidate| {
                            candidate
                                .token_path
                                .iter()
                                .map(|token| token.text.as_str())
                                .eq(preferred_path.iter().filter_map(serde_json::Value::as_str))
                        }) {
                            preferred_paths += 1;
                        }
                    }
                    let acceptable = case["acceptable_top3"].as_array().unwrap();
                    if candidates.iter().take(3).any(|candidate| {
                        acceptable.iter().any(|text| {
                            text.as_str() == Some(candidate.candidate.text.as_str())
                        })
                    }) {
                        top3 += 1;
                    }
                    diverse_texts += candidates
                        .iter()
                        .take(3)
                        .map(|candidate| candidate.candidate.text.as_str())
                        .collect::<std::collections::BTreeSet<_>>()
                        .len();
                }
                (top1, top3, preferred_paths, diverse_texts)
            }

            const DEFAULT_CONTEXT_WEIGHT: u8 = 20;
            const DEFAULT_BOUNDARY_PENALTY: u8 = 32;
            const DEFAULT_LENGTH_BONUS: i32 = 16_384;
            const DEFAULT_OCTAGRAM_SCALE: f64 = 1_024.0;
            let baseline = evaluate(
                cases,
                1,
                DEFAULT_CONTEXT_WEIGHT,
                DEFAULT_BOUNDARY_PENALTY,
                DEFAULT_LENGTH_BONUS,
                DEFAULT_OCTAGRAM_SCALE,
            );

            let mut best: Option<(
                (usize, usize, usize, usize, std::cmp::Reverse<u64>),
                (u8, u8, i32),
                (usize, usize, usize, usize),
            )> = None;
            for context_weight in [0, 10, 20, 30, 40, 50] {
                for boundary_penalty in [0, 16, 32, 48, 64] {
                    for length_bonus in [0, 8_192, 16_384, 24_576, 32_768] {
                        let metrics = evaluate(
                            cases,
                            3,
                            context_weight,
                            boundary_penalty,
                            length_bonus,
                            DEFAULT_OCTAGRAM_SCALE,
                        );
                        if metrics.0 < baseline.0 || metrics.1 < baseline.1 {
                            continue;
                        }
                        let default_distance = u64::from(context_weight.abs_diff(DEFAULT_CONTEXT_WEIGHT))
                            * 64
                            * 32_768
                            + u64::from(boundary_penalty.abs_diff(DEFAULT_BOUNDARY_PENALTY))
                                * 50
                                * 32_768
                            + u64::from(length_bonus.abs_diff(DEFAULT_LENGTH_BONUS)) * 50 * 64;
                        let rank = (
                            metrics.1,
                            metrics.2,
                            metrics.3,
                            metrics.0,
                            std::cmp::Reverse(default_distance),
                        );
                        if best.as_ref().is_none_or(|(best_rank, _, _)| rank > *best_rank) {
                            best = Some((
                                rank,
                                (context_weight, boundary_penalty, length_bonus),
                                metrics,
                            ));
                        }
                    }
                }
            }
            let (_, selected, calibrated) = best.expect("a quality-preserving scoring set exists");
            eprintln!(
                "[decoder-benchmark] cases={} baseline_top1={}/{} baseline_top3={}/{} baseline_preferred_paths={}/6 selected_context_weight={} selected_boundary_penalty={} selected_length_bonus_q16={} calibrated_top1={}/{} calibrated_top3={}/{} calibrated_preferred_paths={}/6 top3_unique_texts={}/{} -> {}/{}",
                cases.len(),
                baseline.0,
                cases.len(),
                baseline.1,
                cases.len(),
                baseline.2,
                selected.0,
                selected.1,
                selected.2,
                calibrated.0,
                cases.len(),
                calibrated.1,
                cases.len(),
                calibrated.2,
                baseline.3,
                cases.len() * 3,
                calibrated.3,
                cases.len() * 3,
            );
            assert!(calibrated.0 >= baseline.0);
            assert!(calibrated.1 >= baseline.1);
            assert!(calibrated.2 >= baseline.2);
            assert!(calibrated.3 >= baseline.3);
        }

        #[test]
        fn candidate_order_and_scores_are_independent_of_insertion_order() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("书", "shu", 10),
                DictionaryEntry::new("树", "shu", 20),
            ]);
            let candidates = exact_candidates(&dictionary, "shu", 9);
            assert_eq!(
                candidates
                    .iter()
                    .map(|value| value.text.as_str())
                    .collect::<Vec<_>>(),
                ["树", "书"]
            );
            assert!(candidates[0].score_q16 > candidates[1].score_q16);
            assert!(candidates[0].score_q16 < i32::MAX);
        }

        #[test]
        fn abbreviation_lookup_returns_complete_dictionary_text() {
            let dictionary =
                MemoryDictionary::new([DictionaryEntry::new("你好", "nihao", 332_885)]);
            let candidates = abbreviation_candidates(&dictionary, "nh", 16);
            assert_eq!(candidates[0].text, "你好");
            assert_eq!(candidates[0].annotation.as_deref(), Some("abbrev"));
            assert!(candidates[0].score_q16 < i32::MAX);
        }

        #[test]
        fn abbreviation_candidates_cover_mixed_and_pure_initial_paths_with_penalties() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("今天吃什么", "jintianchishenme", 100_000),
                DictionaryEntry::new("当年也是", "dangnianyeshi", 100_000),
            ]);

            let mixed = abbreviation_candidates(&dictionary, "jtchishenme", 16);
            let mixed_candidate = mixed
                .iter()
                .find(|candidate| candidate.text == "今天吃什么")
                .expect("mixed spelling should recall the sentence");
            assert_eq!(mixed_candidate.code, "jtchishenme");
            assert_eq!(mixed_candidate.annotation.as_deref(), Some("abbrev"));

            let initials = abbreviation_candidates(&dictionary, "dnys", 16);
            assert_eq!(initials[0].text, "当年也是");
            assert_eq!(
                initials[0].score_q16,
                super::entry_score_q16(100_000, "当年也是")
                    - 9 * super::SPELLING_OMISSION_PENALTY_Q16
            );
        }

        #[test]
        fn unfinished_code_uses_bounded_prefix_recall_and_partial_segment() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("书", "shu", 10),
                DictionaryEntry::new("数", "shua", 1_000),
            ]);
            let candidates = prefix_candidates(&dictionary, "sh", 16);
            assert_eq!(candidates[0].text, "数");
            assert!(segment_edges(&dictionary, "sh").iter().any(|edge| {
                edge.kind == SegmentKind::Partial && edge.start == 0 && edge.end == 2
            }));
            let partial_dictionary = MemoryDictionary::new([DictionaryEntry::new(
                "中国",
                "zhongguo",
                9_000,
            )]);
            assert_eq!(
                best_segments(&partial_dictionary, "zhonggu").unwrap()[0].kind,
                SegmentKind::Partial
            );
        }

        #[test]
        fn recall_prefers_common_words_over_longer_untyped_text() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("中国", "zhongguo", 10_000),
                DictionaryEntry::new("资格", "zige", 6_000),
                DictionaryEntry::new("中高风险地区人员", "zhonggaofengxiandiqurenyuan", 2_000),
                DictionaryEntry::new("直挂云帆济沧海", "zgyfjch", 1_000),
            ]);
            assert_eq!(abbreviation_candidates(&dictionary, "zg", 16)[0].text, "中国");
            assert_eq!(prefix_candidates(&dictionary, "zhongg", 16)[0].text, "中国");
        }

        #[test]
        fn edge_limit_preserves_a_complete_path_at_maximum_input_length() {
            let mut entries = (1..=8).map(|length| {
                DictionaryEntry::new("啊".repeat(length), "a".repeat(length), 100)
            }).collect::<Vec<_>>();
            entries.push(DictionaryEntry::new("吧", "ba", 100));
            let dictionary = MemoryDictionary::new(entries);
            let code = format!("{}ba", "a".repeat(62));
            let edges = segment_edges(&dictionary, &code);
            assert!(edges.len() <= super::MAX_SEGMENT_EDGES);
            assert!(edges.iter().any(|edge| edge.code == "ba" && edge.end == 64));
            assert_eq!(beam_candidates(&dictionary, &code, 64, 3)[0].text, format!("{}吧", "啊".repeat(62)));
        }

        #[test]
        fn exact_edges_survive_a_dead_input_tail() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("甲", "abc", 10),
                DictionaryEntry::new("乙", "uvwxyz", 9),
            ]);
            let edges = segment_edges(&dictionary, "abcxyz");
            assert!(edges.iter().any(|edge| {
                edge.kind == SegmentKind::Exact && edge.start == 0 && edge.end == 3
            }));
            assert!(edges.iter().any(|edge| {
                edge.kind == SegmentKind::Raw && edge.start == 3 && edge.end == 4
            }));
        }

        #[test]
        fn leading_word_and_character_candidates_report_consumed_input_scalars() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("我们", "women", 100),
                DictionaryEntry::new("我", "wo", 90),
            ]);
            let words = prefix_unit_candidates(&dictionary, "womenni", CandidateKind::Word, 8);
            assert!(!words.is_empty());
            assert_eq!(words[0].text, "我们");
            assert_eq!(words[0].kind, CandidateKind::Word);
            assert_eq!(words[0].consumed_code_len, 5);

            let characters =
                prefix_unit_candidates(&dictionary, "womenni", CandidateKind::Character, 8);
            assert_eq!(characters.len(), 1);
            assert_eq!(characters[0].text, "我");
            assert_eq!(characters[0].kind, CandidateKind::Character);
            assert_eq!(characters[0].consumed_code_len, 2);
            assert!(prefix_unit_candidates(&dictionary, "women", CandidateKind::Word, 8).is_empty());
        }

        #[test]
        fn full_span_single_character_results_are_character_candidates() {
            let dictionary = MemoryDictionary::new([DictionaryEntry::new("你", "ni", 100)]);
            let candidates = exact_candidates(&dictionary, "ni", 8);
            assert_eq!(candidates.len(), 1);
            assert_eq!(candidates[0].text, "你");
            assert_eq!(candidates[0].kind, CandidateKind::Character);
            assert_eq!(candidates[0].consumed_code_len, 2);
        }

        #[test]
        fn exact_lookup_can_return_more_than_one_edge_expansion() {
            let dictionary = MemoryDictionary::new(
                (0..40)
                    .map(|index| DictionaryEntry::new(format!("匹配项{index}"), "shufu", 100 - index)),
            );
            let candidates = exact_candidates(&dictionary, "shufu", 64);
            assert_eq!(candidates.len(), 40);
            assert!(candidates
                .iter()
                .all(|candidate| candidate.kind == CandidateKind::Word));
        }

        #[test]
        fn one_letter_initial_recall_only_returns_single_character_entries() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("我", "wo", 10),
                DictionaryEntry::new("我们", "women", 100_000),
                DictionaryEntry::new("哇", "wa", 20),
                DictionaryEntry::new("哇的一声", "wadeyisheng", 200_000),
            ]);

            let abbreviations = abbreviation_candidates(&dictionary, "w", 16);
            assert!(abbreviations.iter().any(|candidate| candidate.text == "我"));
            assert!(abbreviations
                .iter()
                .all(|candidate| candidate.text.chars().count() == 1));

            let prefixes = prefix_candidates(&dictionary, "w", 16);
            assert!(!prefixes.is_empty());
            assert!(prefixes.iter().any(|candidate| candidate.text == "我"));
            assert!(prefixes
                .iter()
                .all(|candidate| candidate.text.chars().count() == 1));
        }

        #[test]
        fn beam_composes_complete_multi_entry_paths_with_stable_ties() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("词", "ci", 10),
                DictionaryEntry::new("界", "jie", 20),
                DictionaryEntry::new("借", "jie", 5),
            ]);
            let candidates = beam_candidates(&dictionary, "cijie", 8, 8);
            assert_eq!(candidates[0].text, "词界");
            assert!(candidates[0].score_q16 < i32::MAX);
            assert!(candidates[0].score_q16 > i32::MIN);
            assert_eq!(candidates[0].code, "cijie");
            assert_eq!(beam_candidates(&dictionary, "cij", 8, 8)[0].text, "词界");
        }

        #[test]
        fn full_spelling_dominates_letter_initial_noise_and_mixed_abbreviations_decode() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("我", ["wo"], 10_000),
                DictionaryEntry::from_syllables("误", ["wu"], 9_000),
                DictionaryEntry::from_syllables("哦", ["o"], 9_000),
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 9_500),
                DictionaryEntry::from_syllables("想去", ["xiang", "qu"], 9_500),
                DictionaryEntry::from_syllables("北京", ["bei", "jing"], 9_500),
            ]);
            let full = beam_candidates(&dictionary, "wojintianxiangqubeijing", 64, 8);
            assert_eq!(full.first().map(|candidate| candidate.text.as_str()), Some("我今天想去北京"));

            let abbreviation_dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 9_500),
                DictionaryEntry::from_syllables("世界", ["shi", "jie"], 9_500),
            ]);
            for input in ["nhsj", "nihaoshij"] {
                assert!(beam_candidates(&abbreviation_dictionary, input, 64, 8)
                    .iter()
                    .any(|candidate| candidate.text == "你好世界"), "{input}");
            }
        }

        #[test]
        fn normalized_dictionary_weights_keep_adjacent_source_ranks_distinct() {
            assert!(super::weight_q16(6_969) > super::weight_q16(6_965));
            assert!(super::weight_q16(6_965) > super::weight_q16(6_962));
        }

        #[test]
        fn long_sentence_prefers_semantic_phrase_path_over_single_character_frequency() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("今天", "jintian", 9_000),
                DictionaryEntry::new("今天是", "jintianshi", 9_500),
                DictionaryEntry::new("是", "shi", 7_000),
                DictionaryEntry::new("你", "ni", 8_000),
                DictionaryEntry::new("你的", "nide", 9_000),
                DictionaryEntry::new("的", "de", 7_000),
                DictionaryEntry::new("进", "jin", 10_000),
                DictionaryEntry::new("天", "tian", 1_000),
            ]);
            let candidates = beam_candidates(&dictionary, "jintianshinide", 64, 8);
            assert_eq!(candidates[0].text, "今天是你的");
        }

        #[test]
        fn context_model_falls_back_from_trigram_to_unknown() {
            let model = ContextModel::new(
                [("的".to_owned(), 12_000)],
                [(("是".to_owned(), "你的".to_owned()), 24_000)],
                [(
                    ("今天".to_owned(), "是".to_owned(), "你的".to_owned()),
                    48_000,
                )],
            );
            assert_eq!(model.score_q16("今天", "是", "你的"), 48_000);
            assert_eq!(model.score_q16("别的", "是", "你的"), 24_000);
            assert_eq!(model.score_q16("别的", "别的", "的"), 12_000);
            assert!(model.score_q16("别的", "别的", "未知") < 0);
        }

        #[test]
        fn best_segments_prefers_exact_edges_and_keeps_raw_tail() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("词", "ci", 10),
                DictionaryEntry::new("界", "jie", 10),
            ]);
            let segments = best_segments(&dictionary, "cijiex").unwrap();
            assert_eq!(
                segments
                    .iter()
                    .map(|segment| (segment.code.as_str(), segment.kind))
                    .collect::<Vec<_>>(),
                vec![
                    ("ci", SegmentKind::Exact),
                    ("jie", SegmentKind::Exact),
                    ("x", SegmentKind::Raw)
                ]
            );
        }

        #[test]
        fn shared_refresh_analysis_matches_independent_model_apis() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("书", "shu", 100),
                DictionaryEntry::new("输", "shu", 90),
                DictionaryEntry::new("入", "ru", 80),
                DictionaryEntry::new("法", "fa", 70),
                DictionaryEntry::new("输入", "shuru", 110),
                DictionaryEntry::new("输入法", "shurufa", 130),
            ]);
            let code = "shurufa";
            let analysis = SegmentationAnalysis::new(&dictionary, code, 1);
            let cancellation = AtomicBool::new(false);
            assert_eq!(
                best_segments(&dictionary, code).unwrap(),
                best_segments_with_analysis_cancellable(&analysis, &cancellation)
                    .unwrap()
                    .unwrap()
            );
            let settings = BeamSearchSettings::new(64, 16);
            assert_eq!(
                beam_candidates_with_user_context_settings(
                    &dictionary,
                    code,
                    settings,
                    None,
                    &[],
                    None,
                ),
                beam_candidates_with_user_context_analysis(
                    &dictionary,
                    &analysis,
                    settings,
                    None,
                    &[],
                    None,
                )
            );
            assert_eq!(
                prefix_candidates(&dictionary, code, MAX_PREFIX_ENTRIES),
                prefix_candidates_with_analysis(&dictionary, &analysis, MAX_PREFIX_ENTRIES)
            );
            for kind in [CandidateKind::Word, CandidateKind::Character] {
                assert_eq!(
                    prefix_unit_candidates(&dictionary, code, kind, 8),
                    prefix_unit_candidates_with_analysis(&dictionary, &analysis, kind, 8)
                );
            }
            assert_eq!(
                correction_candidates_with_context(&dictionary, code, 64, 8, 1, None),
                correction_candidates_with_analysis(&dictionary, &analysis, 64, 8, 1, None)
            );
        }

        #[test]
        fn incremental_analysis_and_shared_score_cache_match_cold_paths() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("书", "shu", 100),
                DictionaryEntry::new("输", "shu", 90),
                DictionaryEntry::new("入", "ru", 80),
                DictionaryEntry::new("法", "fa", 70),
                DictionaryEntry::new("时", "shi", 60),
                DictionaryEntry::new("输入", "shuru", 110),
                DictionaryEntry::new("输入法", "shurufa", 130),
            ]);
            let edits = ["shurufa", "shurufashi", "shurufash", "shurufaxh"];
            let mut previous = None;
            for code in edits {
                let incremental =
                    SegmentationAnalysis::new_incremental(&dictionary, code, 1, previous.as_ref());
                let cold = SegmentationAnalysis::new(&dictionary, code, 1);
                assert_eq!(incremental, cold, "{code}");
                previous = Some(incremental);
            }

            let code = "shurufa";
            let analysis = SegmentationAnalysis::new(&dictionary, code, 1);
            let settings = BeamSearchSettings::new(64, 16);
            let context = PairContextScore(32_000);
            let ordinary = beam_candidates_with_user_context_analysis(
                &dictionary,
                &analysis,
                settings,
                None,
                &[],
                Some(&context),
            );
            let mut score_cache = BeamScoreCache::default();
            let ordinary_cached = beam_candidates_with_user_context_analysis_cached(
                &dictionary,
                &analysis,
                settings,
                None,
                &[],
                Some(&context),
                &mut score_cache,
            );
            assert_eq!(ordinary_cached, ordinary);

            let correction = correction_candidates_with_user_context_analysis(
                &dictionary,
                &analysis,
                settings,
                1,
                None,
                &[],
                Some(&context),
                None,
            )
            .unwrap();
            let correction_cached = correction_candidates_with_user_context_analysis_cached(
                &dictionary,
                &analysis,
                settings,
                1,
                None,
                &[],
                Some(&context),
                None,
                &mut score_cache,
            )
            .unwrap();
            assert_eq!(correction_cached, correction);
        }

        #[test]
        fn correction_paths_obey_the_whole_input_edit_budget_and_fixed_penalty() {
            let dictionary = MemoryDictionary::new([DictionaryEntry::new("是", "shi", 100)]);

            assert!(
                correction_candidates_with_context(&dictionary, "dji", 64, 8, 0, None).is_empty()
            );
            assert!(
                correction_candidates_with_context(&dictionary, "dji", 64, 8, 1, None).is_empty()
            );
            let two_edits = correction_candidates_with_context(&dictionary, "dji", 64, 8, 2, None);
            assert_eq!(two_edits.len(), 1);
            assert_eq!(two_edits[0].text, "是");
            assert_eq!(two_edits[0].annotation.as_deref(), Some("纠错"));
            assert_eq!(two_edits[0].code, "dji");
            assert_eq!(
                two_edits[0].score_q16,
                super::entry_score_q16(100, "是") - 2 * CORRECTION_EDIT_PENALTY_Q16
            );

            let two_syllables =
                correction_candidates_with_context(&dictionary, "sjidhi", 64, 8, 2, None);
            assert!(two_syllables
                .iter()
                .any(|candidate| candidate.text == "是是"));
            assert!(
                !correction_candidates_with_context(&dictionary, "sjidhi", 64, 8, 1, None)
                    .iter()
                    .any(|candidate| candidate.text == "是是")
            );
        }

        #[test]
        fn correction_candidate_limit_is_eight_and_exact_beam_order_stays_separate() {
            let dictionary = MemoryDictionary::new(
                (0..12)
                    .map(|index| DictionaryEntry::new(format!("候选{index}"), "shi", 100 - index)),
            );
            let exact = beam_candidates(&dictionary, "shi", 64, 64);
            let corrected = correction_candidates_with_context(&dictionary, "sji", 64, 64, 1, None);
            assert_eq!(exact[0].code, "shi");
            assert_eq!(corrected.len(), MAX_CORRECTION_CANDIDATES);
            assert!(corrected
                .iter()
                .all(|candidate| candidate.annotation.as_deref() == Some("纠错")));
        }

        #[test]
        fn correction_candidate_limit_counts_unique_texts() {
            let root = SharedPathNode::root();
            let make_path = |text: &str, score_q16| PartialPath {
                shared: SharedPathNode::extend(&root, Arc::from(text), None),
                history_cache: Arc::new(OnceLock::new()),
                score_q16,
                octagram_score_q16: 0,
                user_score_q16: 0,
                edge_count: 1,
                correction_edits: 1,
                abbreviation_used: false,
                last_word: Arc::from(text),
                previous_word: Arc::from(""),
            };
            let paths = (0..8)
                .map(|index| make_path("重复", 100 - index))
                .chain([make_path("后续", 92)])
                .collect();

            let candidates =
                correction_candidates_from_paths(paths, "sji", 8, None).unwrap();
            assert_eq!(
                candidates
                    .iter()
                    .map(|candidate| candidate.text.as_str())
                    .collect::<Vec<_>>(),
                ["重复", "后续"]
            );
        }

        #[test]
        fn apostrophe_pinyin_paths_reach_the_canonical_dictionary_code() {
            let dictionary = MemoryDictionary::new([DictionaryEntry::new("西安", "xian", 100)]);
            let candidates = beam_candidates(&dictionary, "xi'an", 64, 8);
            assert_eq!(candidates[0].text, "西安");
        }

        #[test]
        fn full_spelling_beam_keeps_exact_route_and_terminal_partial_completions() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("泥哈", "niha", 9_000),
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 9_000),
            ]);
            let candidates = beam_candidates(&dictionary, "niha", 64, 8);

            assert!(candidates.iter().any(|candidate| candidate.text == "泥哈"));
            assert!(candidates.iter().any(|candidate| candidate.text == "你好"));
        }
    };
    (octagram) => {
        use super::super::{
            beam_candidates_with_user_context, validate_octagram_file, BeamSearchSettings,
            OctagramModel,
        };
        use super::super::octagram::OctagramScoreCache;
        use std::collections::{BTreeMap, HashSet, VecDeque};
        use std::fs;
        use std::path::{Path, PathBuf};
        use std::sync::atomic::{AtomicU64, Ordering};
        use yivacy_dict::{DictionaryEntry, MemoryDictionary};
        use yivacy_types::ContextScoreSnapshot;

        static NEXT_GRAM_FILE: AtomicU64 = AtomicU64::new(0);

        struct TempGram(PathBuf);

        impl TempGram {
            fn new(bytes: &[u8]) -> Self {
                let id = NEXT_GRAM_FILE.fetch_add(1, Ordering::Relaxed);
                let path = std::env::temp_dir()
                    .join(format!("yivacy-octagram-{}-{id}.gram", std::process::id()));
                fs::write(&path, bytes).expect("write temporary grammar fixture");
                Self(path)
            }

            fn path(&self) -> &Path {
                &self.0
            }
        }

        impl Drop for TempGram {
            fn drop(&mut self) {
                let _ = fs::remove_file(&self.0);
            }
        }

        #[derive(Default)]
        struct TrieNode {
            children: BTreeMap<u8, usize>,
            value: Option<u32>,
        }

        fn fixture_model(entries: &[(&str, &str, u32)]) -> (TempGram, OctagramModel) {
            let bytes = grammar_bytes(entries);
            let file = TempGram::new(&bytes);
            let model = OctagramModel::open(file.path()).expect("valid grammar fixture");
            (file, model)
        }

        #[test]
        fn corrected_paths_receive_octagram_scores() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("甲", "ni", 100),
                DictionaryEntry::new("乙", "ni", 100),
                DictionaryEntry::new("丙", "hao", 100),
                DictionaryEntry::new("丁", "hao", 100),
            ]);
            let (_file, model) = fixture_model(&[("乙", "丙", 1_000_000)]);
            let analysis = super::super::SegmentationAnalysis::new(&dictionary, "mihao", 1);
            let corrected = super::super::correction_candidates_with_user_context_analysis(
                &dictionary, &analysis, BeamSearchSettings::new(64, 8), 1,
                Some(&model), &[], None, None,
            ).unwrap();
            assert_eq!(corrected[0].text, "乙丙");
            assert_eq!(corrected[0].annotation.as_deref(), Some("纠错 · gram"));
        }

        #[test]
        fn correction_octagram_cache_matches_direct_effective_scores() {
            let (_file, model) = fixture_model(&[
                ("乙丙丁", "戊己庚", 300_000),
                ("戊己庚", "$", 200_000),
            ]);
            let mut cache = OctagramScoreCache::default();
            for (previous, last, word, is_rear) in [
                ("甲乙", "丙丁", "戊己庚", true),
                ("前乙", "丙丁", "戊己庚辛", true),
                ("", "", "戊己庚辛", false),
            ] {
                let context = format!("{previous}{last}");
                let prepared = model.prepare_context_parts(previous, last);
                let prepared_word = model.prepare_word(word);
                assert_eq!(
                    cache.score(&model, &prepared, &prepared_word, is_rear),
                    model.score(&context, word, is_rear),
                );
            }
        }

        #[test]
        fn prepared_context_scores_match_legacy_score_for_unicode_and_boundaries() {
            let (_file, model) = fixture_model(&[
                ("甲乙丙", "丁戊", 300_000),
                ("乙", "丁", 250_000),
                ("丁戊", "$", 200_000),
                ("abc", "xyz", 150_000),
                ("\u{4000}", "\u{4001}", 120_000),
            ]);
            for (previous, last, word, is_rear) in [
                ("甲", "乙丙", "丁戊", false),
                ("甲", "乙", "丁戊", false),
                ("甲", "乙丙", "丁戊", true),
                ("", "", "", false),
                ("", "", "", true),
                ("", "", "丁戊丁戊丁戊", true),
                ("", "abc", "xyz", false),
                ("", "\u{4000}", "\u{4001}", false),
                ("", "未匹配", "不存在", true),
            ] {
                let context = format!("{previous}{last}");
                let prepared = model.prepare_context(&context);
                let prepared_parts = model.prepare_context_parts(previous, last);
                let prepared_word = model.prepare_word(word);
                let expected = model.score(&context, word, is_rear);
                assert_eq!(model.score_prepared(&prepared, word, is_rear), expected);
                assert_eq!(
                    model.score_prepared_word(&prepared, &prepared_word, is_rear),
                    expected
                );
                assert_eq!(
                    model.score_prepared_word(&prepared_parts, &prepared_word, is_rear),
                    expected
                );
                assert_eq!(
                    model.score_prepared(&prepared_parts, word, is_rear),
                    expected
                );
            }
        }

        fn grammar_bytes(entries: &[(&str, &str, u32)]) -> Vec<u8> {
            let encoded_entries = entries
                .iter()
                .map(|(context, word, value)| {
                    let mut key = super::encode_unicode(context);
                    key.extend(super::encode_unicode(word));
                    (key, *value)
                })
                .collect::<Vec<_>>();
            grammar_bytes_from_encoded(&encoded_entries)
        }

        fn grammar_bytes_from_encoded(entries: &[(Vec<u8>, u32)]) -> Vec<u8> {
            let array = build_darts(entries);
            let mut bytes = vec![0u8; 44];
            const FORMAT: &[u8] = b"Rime::Grammar/1.0";
            bytes[..FORMAT.len()].copy_from_slice(FORMAT);
            bytes[36..40].copy_from_slice(&(array.len() as u32).to_le_bytes());
            bytes[40..44].copy_from_slice(&4i32.to_le_bytes());
            for unit in array {
                bytes.extend_from_slice(&unit.to_le_bytes());
            }
            bytes
        }

        fn build_darts(entries: &[(Vec<u8>, u32)]) -> Vec<u32> {
            let mut trie = vec![TrieNode::default()];
            for (key, value) in entries {
                let mut node = 0usize;
                for &byte in key {
                    let child = if let Some(child) = trie[node].children.get(&byte).copied() {
                        child
                    } else {
                        let child = trie.len();
                        trie.push(TrieNode::default());
                        trie[node].children.insert(byte, child);
                        child
                    };
                    node = child;
                }
                trie[node].value = Some(*value);
            }

            const MAX_TEST_UNITS: u32 = 1 << 20;
            let mut array = vec![0u32; 1];
            let mut occupied = HashSet::from([0u32]);
            let mut queue = VecDeque::from([(0usize, 0u32, 0u8)]);
            while let Some((trie_id, unit_id, label)) = queue.pop_front() {
                let children = trie[trie_id]
                    .children
                    .iter()
                    .map(|(byte, child)| (*byte, *child))
                    .collect::<Vec<_>>();
                let has_leaf = trie[trie_id].value.is_some();
                let offset = (1..MAX_TEST_UNITS)
                    .find(|offset| {
                        let base = unit_id ^ offset;
                        let mut targets =
                            Vec::with_capacity(children.len() + usize::from(has_leaf));
                        if has_leaf {
                            targets.push(base);
                        }
                        targets.extend(children.iter().map(|(byte, _)| base ^ u32::from(*byte)));
                        targets.iter().all(|target| {
                            *target > 0 && *target < MAX_TEST_UNITS && !occupied.contains(target)
                        })
                    })
                    .expect("choose non-colliding test double-array offset");
                let base = unit_id ^ offset;
                for (byte, child_id) in children {
                    let child_unit_id = base ^ u32::from(byte);
                    occupied.insert(child_unit_id);
                    queue.push_back((child_id, child_unit_id, byte));
                }
                if has_leaf {
                    occupied.insert(base);
                }
                let required = if has_leaf {
                    base
                } else {
                    children_max_target(unit_id, offset, &trie[trie_id].children)
                };
                let required = usize::try_from(required).expect("test unit index fits usize");
                if array.len() <= required {
                    array.resize(required + 1, 0);
                }
                let unit = (offset << 10) | (u32::from(has_leaf) << 8) | u32::from(label);
                array[unit_id as usize] = unit;
                if let Some(value) = trie[trie_id].value {
                    array[base as usize] = value & 0x7fff_ffff;
                }
                for (byte, child_id) in &trie[trie_id].children {
                    let child_unit_id = base ^ u32::from(*byte);
                    let required =
                        usize::try_from(child_unit_id).expect("test unit index fits usize");
                    if array.len() <= required {
                        array.resize(required + 1, 0);
                    }
                    let _ = child_id;
                }
            }
            array
        }

        fn children_max_target(unit_id: u32, offset: u32, children: &BTreeMap<u8, usize>) -> u32 {
            children
                .keys()
                .map(|byte| unit_id ^ offset ^ u32::from(*byte))
                .max()
                .unwrap_or(unit_id)
        }

        #[test]
        fn octagram_encoding_covers_ascii_nul_cjk_escape_and_general_unicode() {
            assert_eq!(super::encode_unicode("abc"), b"abc");
            assert_eq!(super::encode_unicode("\0"), [0xe0]);
            assert_eq!(super::encode_unicode("中"), [0x8e, 0x2d]);
            assert_eq!(super::encode_unicode("一"), [0xe1, 0x8e]);
            assert_eq!(super::encode_unicode("Ā"), [0xe2, 0x90, 0x80]);
            assert_eq!(super::encode_unicode("😀"), [0xe3, 0xbe, 0xe0, 0x80]);
        }

        #[test]
        fn darts_query_scores_strong_weak_missing_and_whole_query_collocations() {
            let (_file, strong) = fixture_model(&[("甲", "乙丙", 300_000)]);
            assert_eq!(strong.score("甲", "乙丙", false), 18.0);

            let (_file, weak) = fixture_model(&[("乙", "丙", 300_000)]);
            assert_eq!(weak.score("甲乙", "丙", false), 6.0);

            let (_file, whole) = fixture_model(&[("甲", "乙", 200_000)]);
            assert_eq!(whole.score("甲", "乙", false), 8.0);

            let (_file, missing) = fixture_model(&[("甲", "乙", 1_000)]);
            assert_eq!(missing.score("别", "乙", false), -12.0);
        }

        #[test]
        fn query_uses_context_suffix_candidate_prefix_and_highest_score() {
            let (_file, model) = fixture_model(&[("乙丙", "丁", 300_000), ("丙", "丁", 300_000)]);
            // The full two-character context suffix has a normal -12 penalty;
            // the shorter suffix is weak and cannot replace the higher score.
            assert_eq!(model.score("甲乙丙", "丁戊己", false), 18.0);

            let (_file, prefix) = fixture_model(&[("甲", "乙丙", 70_000)]);
            assert_eq!(prefix.score("甲", "乙丙丁", false), -5.0);
        }

        #[test]
        fn rear_marker_adds_its_penalty_and_empty_context_keeps_default_score() {
            let (_file, model) = fixture_model(&[("乙", "$", 300_000)]);
            assert_eq!(model.score("甲", "乙", true), 12.0);
            assert_eq!(model.score("", "乙", true), -12.0);
            assert_eq!(model.score("甲", "乙丙丁戊", true), -12.0);
        }

        #[test]
        fn multi_entry_paths_use_two_prior_words_and_add_fixed_q16_scores() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("甲", "a", 100),
                DictionaryEntry::new("乙", "b", 100),
                DictionaryEntry::new("丙", "c", 100),
                DictionaryEntry::new("丁", "d", 100),
            ]);
            let (_file, model) = fixture_model(&[("乙丙", "丁", 520_000)]);
            let baseline = super::super::beam_candidates(&dictionary, "abcd", 8, 8);
            let scored = super::super::beam_candidates_with_octagram(
                &dictionary,
                "abcd",
                8,
                8,
                Some(&model),
            );
            let expected_octagram_delta = [
                model.score("甲", "乙", false),
                model.score("甲乙", "丙", false),
                model.score("乙丙", "丁", false),
            ]
            .into_iter()
            .map(|score| {
                super::super::octagram_score_q16_with_scale(
                    score,
                    super::super::OCTAGRAM_Q16_PER_SCORE_POINT,
                )
            })
            .fold(0i32, i32::saturating_add);
            assert_eq!(scored[0].text, "甲乙丙丁");
            assert_eq!(
                scored[0].score_q16,
                baseline[0].score_q16.saturating_add(expected_octagram_delta),
                "the beam adds the model's three applicable edge scores"
            );
            assert_eq!(scored[0].annotation.as_deref(), Some("gram"));
        }

        #[test]
        fn octagram_and_user_context_scores_compose_in_the_same_beam() {
            struct PreferredContext;
            impl ContextScoreSnapshot for PreferredContext {
                fn score_q16(&self, previous_word: &str, next_word: &str) -> i32 {
                    if previous_word == "甲" && next_word == "乙" {
                        5_000
                    } else {
                        0
                    }
                }
            }

            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("甲", "a", 100),
                DictionaryEntry::new("丙", "a", 100),
                DictionaryEntry::new("乙", "b", 100),
                DictionaryEntry::new("丁", "b", 100),
            ]);
            let (_file, octagram) = fixture_model(&[("甲", "乙", 300_000)]);
            let octagram_only = beam_candidates_with_user_context(
                &dictionary,
                "ab",
                8,
                8,
                Some(&octagram),
                &[],
                None,
            );
            let combined = beam_candidates_with_user_context(
                &dictionary,
                "ab",
                8,
                8,
                Some(&octagram),
                &[],
                Some(&PreferredContext),
            );
            let gram_score = octagram_only
                .iter()
                .find(|candidate| candidate.candidate.text == "甲乙")
                .expect("Octagram should retain its matching path")
                .candidate
                .score_q16;
            let combined_candidate = combined
                .iter()
                .find(|candidate| candidate.candidate.text == "甲乙")
                .expect("combined scorer should retain its matching path");
            assert_eq!(combined_candidate.candidate.text, "甲乙");
            assert_eq!(combined_candidate.candidate.score_q16, gram_score + 1_000);
            assert_eq!(
                combined_candidate
                    .token_path
                    .iter()
                    .map(|token| token.text.as_str())
                    .collect::<Vec<_>>(),
                vec!["甲", "乙"]
            );
        }

        #[test]
        fn octagram_scale_sweep_keeps_the_default_among_quality_ties() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("甲", "a", 100),
                DictionaryEntry::new("乙", "a", 100),
                DictionaryEntry::new("丙", "b", 100),
                DictionaryEntry::new("丁", "b", 100),
            ]);
            let (_file, model) = fixture_model(&[("乙", "丙", 300_000)]);

            fn evaluate(
                dictionary: &MemoryDictionary,
                model: &OctagramModel,
                scale: f64,
            ) -> (usize, usize, usize) {
                let candidates = super::super::beam_candidates_with_model_settings(
                    dictionary,
                    "ab",
                    super::super::BeamScoringContext {
                        context_model: None,
                        octagram: Some(model),
                        initial_context: &[],
                        user_context: None,
                    },
                    super::super::BeamModelSettings {
                        search: BeamSearchSettings::new(64, 64),
                        length_bonus_per_character_q16: 16_384,
                        octagram_q16_per_score_point: scale,
                    },
                    None,
                    None,
                )
                .expect("offline Octagram evaluation should complete");
                let preferred = candidates
                    .first()
                    .is_some_and(|candidate| candidate.candidate.text == "乙丙");
                let top3 = candidates
                    .iter()
                    .take(3)
                    .any(|candidate| candidate.candidate.text == "乙丙");
                let diversity = candidates
                    .iter()
                    .take(3)
                    .map(|candidate| candidate.candidate.text.as_str())
                    .collect::<HashSet<_>>()
                    .len();
                (usize::from(preferred), usize::from(top3), diversity)
            }

            const DEFAULT_SCALE: f64 = 1_024.0;
            let baseline = evaluate(&dictionary, &model, 0.0);
            let mut best: Option<(
                (usize, usize, usize, std::cmp::Reverse<u64>),
                f64,
                (usize, usize, usize),
            )> = None;
            for scale in [0.0, 256.0, 512.0, 768.0, 1_024.0, 1_280.0, 1_536.0] {
                let metrics = evaluate(&dictionary, &model, scale);
                if metrics.0 < baseline.0 || metrics.1 < baseline.1 {
                    continue;
                }
                let rank = (
                    metrics.0,
                    metrics.1,
                    metrics.2,
                    std::cmp::Reverse((scale - DEFAULT_SCALE).abs() as u64),
                );
                if best.as_ref().is_none_or(|(best_rank, _, _)| rank > *best_rank) {
                    best = Some((rank, scale, metrics));
                }
            }
            let (_, selected_scale, calibrated) =
                best.expect("a quality-preserving Octagram scale exists");
            eprintln!(
                "[octagram-scale-benchmark] baseline_top1={}/1 baseline_top3={}/1 selected_scale={} calibrated_top1={}/1 calibrated_top3={}/1 top3_unique_texts={}/3",
                baseline.0,
                baseline.1,
                selected_scale,
                calibrated.0,
                calibrated.1,
                calibrated.2,
            );
            assert_eq!(selected_scale, DEFAULT_SCALE);
            assert!(calibrated.0 >= baseline.0);
            assert!(calibrated.1 >= baseline.1);
        }

        #[test]
        fn negative_net_octagram_contribution_does_not_annotate_candidate() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::new("甲", "a", 100),
                DictionaryEntry::new("乙", "b", 100),
            ]);
            let (_file, model) = fixture_model(&[("丙", "丁", 300_000)]);
            let candidates =
                super::super::beam_candidates_with_octagram(&dictionary, "ab", 8, 8, Some(&model));
            assert_eq!(candidates[0].text, "甲乙");
            assert_eq!(candidates[0].annotation, None);
        }

        #[test]
        fn octagram_q16_conversion_rounds_and_saturates() {
            let convert = |score| {
                super::super::octagram_score_q16_with_scale(score, 1_024.0)
            };
            assert_eq!(convert(1.5), 1_536);
            assert_eq!(convert(-1.5), -1_536);
            assert_eq!(convert(0.5), 512);
            assert_eq!(convert(f64::NAN), 0);
            assert_eq!(convert(f64::INFINITY), i32::MAX);
            assert_eq!(convert(f64::NEG_INFINITY), i32::MIN);
        }

        #[test]
        fn invalid_metadata_truncation_offsets_and_darts_reads_are_rejected_or_bounded() {
            let truncated = TempGram::new(b"Rime::Grammar/1.0");
            assert_eq!(
                OctagramModel::open(truncated.path()).unwrap_err().code(),
                yivacy_types::ErrorCode::CorruptPack
            );

            let mut invalid_format = grammar_bytes(&[("甲", "乙", 100_000)]);
            const FORMAT_V2: &[u8] = b"Rime::Grammar/2.0";
            invalid_format[..FORMAT_V2.len()].copy_from_slice(FORMAT_V2);
            let invalid_format = TempGram::new(&invalid_format);
            assert_eq!(
                validate_octagram_file(invalid_format.path())
                    .unwrap_err()
                    .code(),
                yivacy_types::ErrorCode::UnsupportedPack
            );

            let mut bad_offset = grammar_bytes(&[("甲", "乙", 100_000)]);
            bad_offset[40..44].copy_from_slice(&i32::MAX.to_le_bytes());
            let bad_offset = TempGram::new(&bad_offset);
            assert_eq!(
                OctagramModel::open(bad_offset.path()).unwrap_err().code(),
                yivacy_types::ErrorCode::CorruptPack
            );

            let mut bad_size = grammar_bytes(&[("甲", "乙", 100_000)]);
            bad_size[36..40].copy_from_slice(&u32::MAX.to_le_bytes());
            let bad_size = TempGram::new(&bad_size);
            assert_eq!(
                OctagramModel::open(bad_size.path()).unwrap_err().code(),
                yivacy_types::ErrorCode::CorruptPack
            );

            let mut damaged_array = grammar_bytes_from_encoded(&[]);
            let mut units = vec![0u32; 181];
            units[0] = 1 << 10;
            units[180] = (0x1f_ffff << 10) | 0xb5;
            damaged_array[36..40].copy_from_slice(&(units.len() as u32).to_le_bytes());
            damaged_array.truncate(44);
            for unit in units {
                damaged_array.extend_from_slice(&unit.to_le_bytes());
            }
            let damaged_array = TempGram::new(&damaged_array);
            let model =
                OctagramModel::open(damaged_array.path()).expect("root transition is valid");
            assert_eq!(model.score("甲", "乙", false), -12.0);
        }
    };
}
