macro_rules! yivacy_tests {
    (scoring) => {
        use super::*;

        #[test]
        fn history_rank_keys_compare_history_after_hash_matches() {
            let key = |window, prefix: &str, last: &str| HistoryRankKey {
                tokens: Arc::from([prefix.to_owned(), last.to_owned()]),
                window,
                hash: 42,
                scorer_identity: 0,
            };
            let mut scores = HashMap::new();
            scores.insert(key(Some(1), "前", "尾"), 10);
            scores.insert(key(Some(1), "前", "末"), 20);
            scores.insert(key(None, "前", "尾"), 30);
            scores.insert(key(None, "另一段", "尾"), 40);
            assert_eq!(scores.get(&key(Some(1), "另一段", "尾")), Some(&10));
            assert_eq!(scores.get(&key(Some(1), "另一段", "末")), Some(&20));
            assert_eq!(scores.get(&key(None, "前", "尾")), Some(&30));
            assert_eq!(scores.get(&key(None, "另一段", "尾")), Some(&40));
        }
    };
    (refresh) => {
        use super::*;
        use yivacy_dict::DictionaryEntry;
        use yivacy_types::{Candidate, CandidateAttribute, CandidateSource};

        fn candidate_learning_path(
            candidate: &Candidate,
            dictionary: &MemoryDictionary,
        ) -> Vec<LearningToken> {
            if candidate.source == CandidateSource::Dictionary
                && !candidate
                    .attributes
                    .contains(&CandidateAttribute::Correction)
            {
                let mut readings = dictionary
                    .lookup(&candidate.code, usize::MAX)
                    .filter(|entry| entry.text() == candidate.text && entry.reading_is_authoritative())
                    .map(|entry| entry.syllables().map(str::to_owned).collect::<Vec<_>>())
                    .collect::<std::collections::BTreeSet<_>>();
                let reading = if readings.len() == 1 {
                    readings.pop_first().unwrap_or_default()
                } else {
                    Vec::new()
                };
                vec![LearningToken {
                    code: candidate.code.clone(),
                    text: candidate.text.clone(),
                    reading,
                }]
            } else {
                Vec::new()
            }
        }

        #[test]
        fn refresh_reading_cache_matches_single_candidate_resolution_across_readings() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("先", ["xian"], 100),
                DictionaryEntry::from_syllables("先", ["xi", "an"], 90),
                DictionaryEntry::from_syllables("西安", ["xi", "an"], 80),
                DictionaryEntry::from_syllables("线", ["xian"], 70),
                DictionaryEntry::from_literal_code("先", "xian", 60),
                DictionaryEntry::from_literal_code("快捷", "xian", 50),
                DictionaryEntry::from_syllables("好", ["hao"], 100),
            ]);
            let mut cache = crate::analysis::ReadingCache::new(&dictionary);
            for _ in 0..3 {
                for (code, text) in [
                    ("xian", "先"),
                    ("xian", "西安"),
                    ("xian", "线"),
                    ("xian", "快捷"),
                    ("hao", "好"),
                    ("missing", "缺"),
                ] {
                    for consumed_code_len in [1, 4] {
                        let candidate = Candidate {
                            id: 1,
                            text: text.into(),
                            code: code.into(),
                            consumed_code_len,
                            source: CandidateSource::Dictionary,
                            score_q16: 0,
                            attributes: Vec::new(),
                            annotation: None,
                        };
                        assert_eq!(
                            cache
                                .path_with_code(&candidate, &candidate.code, &candidate.text, None)
                                .unwrap(),
                            candidate_learning_path(&candidate, &dictionary)
                        );
                        let corrected = Candidate {
                            attributes: vec![CandidateAttribute::Correction],
                            annotation: None,
                            ..candidate.clone()
                        };
                        assert!(cache
                            .path_with_code(&corrected, &corrected.code, &corrected.text, None)
                            .unwrap()
                            .is_empty());
                        let fallback = Candidate {
                            source: CandidateSource::Fallback,
                            ..candidate
                        };
                        assert!(cache
                            .path_with_code(&fallback, &fallback.code, &fallback.text, None)
                            .unwrap()
                            .is_empty());
                    }
                }
            }
            #[cfg(feature = "benchmark-timings")]
            {
                assert_eq!(cache.bucket_scans, 3);
                assert_eq!(cache.rows_scanned, dictionary.candidate_count() as u64);
            }
        }

        #[test]
        fn cancelled_reading_bucket_can_be_resolved_by_the_next_live_query() {
            let dictionary =
                MemoryDictionary::new([DictionaryEntry::from_syllables("你", ["ni"], 100)]);
            let candidate = Candidate {
                id: 1,
                text: "你".into(),
                code: "ni".into(),
                consumed_code_len: 2,
                source: CandidateSource::Dictionary,
                score_q16: 0,
                attributes: Vec::new(),
                annotation: None,
            };
            let mut cache = crate::analysis::ReadingCache::new(&dictionary);
            assert!(cache
                .path_with_code(
                    &candidate,
                    &candidate.code,
                    &candidate.text,
                    Some(&AtomicBool::new(true)),
                )
                .is_none());
            assert_eq!(
                cache
                    .path_with_code(&candidate, &candidate.code, &candidate.text, None)
                    .unwrap(),
                candidate_learning_path(&candidate, &dictionary)
            );
        }

        #[test]
        fn exact_and_beam_refresh_share_prepared_static_user_scores() {
            use std::sync::atomic::{AtomicUsize, Ordering};

            struct IdentityProjection;
            impl CandidateTextProjection for IdentityProjection {
                fn project(&self, text: &str) -> String {
                    text.to_owned()
                }
            }

            struct StaticCallCounter {
                context_calls: AtomicUsize,
                word_calls: AtomicUsize,
                phrase_calls: AtomicUsize,
            }

            impl yivacy_types::ContextScoreSnapshot for StaticCallCounter {
                fn score_q16(&self, _previous_word: &str, _next_word: &str) -> i32 {
                    0
                }

                fn score_context_q16(&self, _history: &[String], _next_word: &str) -> i32 {
                    self.context_calls.fetch_add(1, Ordering::Relaxed);
                    1_000
                }

                fn word_preference_q16(&self, _word: &str) -> i32 {
                    self.word_calls.fetch_add(1, Ordering::Relaxed);
                    200
                }

                fn phrase_bonus_q16(&self, _code: &str, _text: &str) -> i32 {
                    self.phrase_calls.fetch_add(1, Ordering::Relaxed);
                    300
                }
            }

            struct StaticCounterSink(std::sync::Arc<StaticCallCounter>);

            impl yivacy_types::LearningSink for StaticCounterSink {
                fn record(&self, _event: yivacy_types::LearningEvent) -> bool {
                    true
                }

                fn context_score_snapshot(
                    &self,
                ) -> Option<std::sync::Arc<dyn yivacy_types::ContextScoreSnapshot>> {
                    Some(std::sync::Arc::clone(&self.0) as _)
                }
            }

            let dictionary =
                MemoryDictionary::new([DictionaryEntry::from_syllables("你好", ["ni", "hao"], 100)]);
            let scorer = std::sync::Arc::new(StaticCallCounter {
                context_calls: AtomicUsize::new(0),
                word_calls: AtomicUsize::new(0),
                phrase_calls: AtomicUsize::new(0),
            });
            let sink = StaticCounterSink(std::sync::Arc::clone(&scorer));
            let parameters = std::sync::Arc::new(yivacy_rules::EngineParameters::default());
            let context = [LearningToken {
                code: "qian".to_owned(),
                text: "前".to_owned(),
                reading: vec!["qian".to_owned()],
            }];
            let input = CandidateInput {
                code: "nihao",
                context: &context,
                prior_utf16_len: 1,
                prior_char_len: 1,
                parameters: &parameters,
                previous_analysis: None,
                cancellation: None,
            };

            let output = refresh(&dictionary, None, Some(&sink), &input, &IdentityProjection)
                .expect("refresh succeeds")
                .expect("uncancelled refresh produces candidates");

            assert!(output
                .candidates
                .iter()
                .any(|candidate| candidate.candidate.text == "你好"));
            assert!(
                scorer.context_calls.load(Ordering::Relaxed) >= 2,
                "both exact/context ranking and beam scoring should evaluate context"
            );
            assert_eq!(scorer.word_calls.load(Ordering::Relaxed), 1);
            assert_eq!(scorer.phrase_calls.load(Ordering::Relaxed), 1);
        }
    };
    (recall) => {
        use super::*;
        use yivacy_dict::DictionaryEntry;

        fn prefix_bounds() -> PrefixScoreBounds {
            PrefixScoreBounds {
                context_adjustment_upper_q16: 0,
                multi_syllable_query: true,
                flattened_code_len: 2,
                complete_code_exists: true,
            }
        }

        fn exhaustive_prefix_candidates(
            dictionary: &MemoryDictionary,
            code: &str,
            parameters: &EngineParameters,
            limit: usize,
            mut rank: impl FnMut(&mut Candidate),
        ) -> Vec<Candidate> {
            let input_len = code.chars().count();
            let single_initial = input_len == 1;
            let scoring = PrefixBaseScore::new(dictionary, parameters, input_len);
            let mut candidates = Vec::new();
            let mut push_entry = |entry: yivacy_dict::DictionaryEntryView<'_>| {
                let text_len = entry.text().chars().count();
                if !single_initial || text_len == 1 {
                    let score =
                        scoring.row_score(entry.weight(), text_len, entry.code().chars().count());
                    let mut candidate = scoring.candidate(entry, score);
                    rank(&mut candidate);
                    candidates.push(candidate);
                }
            };
            if single_initial {
                for full_code in dictionary
                    .single_syllable_codes_for_initial(code.chars().next().unwrap())
                    .take(parameters.decoder.max_prefix_codes)
                {
                    for entry in dictionary.lookup(&full_code, usize::MAX) {
                        push_entry(entry);
                    }
                }
            } else {
                for key_id in dictionary.prefix_code_range(code) {
                    for entry in dictionary.lookup_key(key_id as u32, usize::MAX) {
                        push_entry(entry);
                    }
                }
            }
            sort_dedup_and_limit_candidates(&mut candidates, limit);
            candidates
        }

        #[test]
        fn bounded_prefix_prunes_word_nodes_and_scores_every_single() {
            let mut entries = Vec::new();
            for index in 0..1_024 {
                entries.push(DictionaryEntry::from_literal_code(
                    format!("低频词{index}"),
                    "zhang",
                    1,
                ));
            }
            for index in 0..24 {
                entries.push(DictionaryEntry::from_literal_code(
                    format!("高频词{index}"),
                    "zheng",
                    100_000 - index,
                ));
            }
            for index in 0..80 {
                let text = char::from_u32(0x4e00 + index).unwrap().to_string();
                entries.push(DictionaryEntry::from_literal_code(text, "zhang", 200_000));
            }
            let dictionary = MemoryDictionary::new(entries);
            let parameters = EngineParameters::default();
            let bounds = prefix_bounds();
            let rank = |candidate: &mut Candidate| {
                candidate.score_q16 = bounds.apply(
                    candidate.score_q16,
                    candidate.text.chars().count(),
                    candidate.code.chars().count(),
                    &parameters,
                );
            };
            let exhaustive = exhaustive_prefix_candidates(&dictionary, "zh", &parameters, 16, rank);
            let mut scored = 0;
            let bounded = prefix_candidates(
                &dictionary,
                "zh",
                &parameters,
                16,
                |candidate| {
                    scored += 1;
                    rank(candidate);
                },
                Some(prefix_bounds()),
                None,
            )
            .unwrap();
            assert_eq!(bounded, exhaustive);
            assert_eq!(
                bounded
                    .iter()
                    .filter(|item| item.text.chars().count() == 1)
                    .count(),
                80
            );
            assert!(scored < 160, "scored {scored} rows");

            let mut recall = PrefixRecall::new(&dictionary, &parameters, 2, 16, rank, None);
            recall
                .search_words(
                    dictionary.prefix_index_root().unwrap(),
                    &dictionary.prefix_code_range("zh"),
                    &bounds,
                )
                .unwrap();
            let visited_rows = recall.visited_word_rows;
            assert!(
                visited_rows < 200,
                "visited {visited_rows} word search rows"
            );
        }

        #[test]
        fn bounded_prefix_matches_exhaustive_with_ties_zero_weights_and_duplicate_readings() {
            let mut parameters = EngineParameters::default();
            parameters.ranking.zero_weight_mass_ratio = 2_000.0;
            parameters.ranking.prefix_completion_penalty_per_letter_q16 = 0;
            parameters.ranking.complete_code_extension_penalty_q16 = 0;
            let dictionary = MemoryDictionary::new(
                [
                    DictionaryEntry::from_syllables("同一", ["xi", "an"], 4),
                    DictionaryEntry::from_syllables("同一", ["xian"], 4),
                    DictionaryEntry::from_literal_code("同一", "xianda", 4),
                    DictionaryEntry::from_literal_code("零分胜出", "xian", 0),
                    DictionaryEntry::from_literal_code("靠前", "xian", 4),
                    DictionaryEntry::from_literal_code("靠后", "xianda", 4),
                ]
                .into_iter()
                .chain((0..200).map(|index| {
                    DictionaryEntry::from_literal_code(format!("并列{index}"), "xian", 4)
                })),
            );
            let bounds = PrefixScoreBounds {
                multi_syllable_query: false,
                ..prefix_bounds()
            };
            let rank = |candidate: &mut Candidate| {
                candidate.score_q16 = bounds
                    .apply(
                        candidate.score_q16,
                        candidate.text.chars().count(),
                        candidate.code.chars().count(),
                        &parameters,
                    )
                    .min(0);
            };
            for code in ["xi", "xian", "x", "missing"] {
                let exhaustive = exhaustive_prefix_candidates(&dictionary, code, &parameters, 4, rank);
                let indexed = prefix_candidates(
                    &dictionary,
                    code,
                    &parameters,
                    4,
                    rank,
                    Some(PrefixScoreBounds { ..bounds }),
                    None,
                )
                .unwrap();
                assert_eq!(indexed, exhaustive, "{code}");
                let unbounded =
                    prefix_candidates(&dictionary, code, &parameters, 4, rank, None, None).unwrap();
                assert_eq!(unbounded, exhaustive, "{code}");
            }
        }
    };
    (ranking) => {
        use super::*;
        use yivacy_types::{Candidate, CandidateAttribute, CandidateSource};
        #[test]
        fn candidate_merge_deduplicates_text_and_consumption_length_and_keeps_the_best_path() {
            let exact = Candidate {
                id: 1,
                text: "书".to_owned(),
                consumed_code_len: 3,
                code: "shu".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: 10,
                attributes: Vec::new(),
                annotation: None,
            };
            let prefix = Candidate {
                id: 2,
                code: "shuru".to_owned(),
                score_q16: 30,
                ..exact.clone()
            };
            let abbreviation = Candidate {
                id: 3,
                code: "sh".to_owned(),
                attributes: vec![CandidateAttribute::Abbreviation],
                annotation: None,
                ..exact.clone()
            };
            let other_prefix = Candidate {
                id: 4,
                text: "输入".to_owned(),
                score_q16: 40,
                ..prefix.clone()
            };
            for complete in [exact, abbreviation] {
                for duplicate in [
                    vec![complete.clone(), prefix.clone()],
                    vec![prefix.clone(), complete.clone()],
                ] {
                    let mut candidates = duplicate;
                    candidates.push(other_prefix.clone());
                    let merged = merge_candidates(candidates, "shu", 2);
                    assert_eq!(merged.len(), 2);
                    assert_eq!(merged[0], other_prefix);
                    assert_eq!(
                        merged[1],
                        Candidate {
                            code: "shu".to_owned(),
                            ..prefix.clone()
                        }
                    );
                    assert_eq!(
                        merge_candidates(merged, "shu", 1),
                        vec![
                            other_prefix.clone(),
                            Candidate {
                                code: "shu".to_owned(),
                                ..prefix.clone()
                            },
                        ]
                    );
                }
            }
        }

        #[test]
        fn gram_attribute_tracks_positive_score_contribution_and_preserves_other_attributes() {
            let base = Candidate {
                id: 1,
                text: "甲乙".to_owned(),
                consumed_code_len: 2,
                code: "ab".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: 10,
                attributes: Vec::new(),
                annotation: None,
            };
            let lower_gram = Candidate {
                score_q16: 9,
                attributes: vec![CandidateAttribute::Gram],
                annotation: None,
                ..base.clone()
            };
            let merged = merge_candidates(vec![base.clone(), lower_gram], "ab", 8);
            assert!(merged[0].attributes.is_empty());

            let tied_gram = Candidate {
                score_q16: 10,
                attributes: vec![CandidateAttribute::Gram],
                annotation: None,
                ..base.clone()
            };
            let merged = merge_candidates(vec![base, tied_gram], "ab", 8);
            assert_eq!(merged[0].attributes, vec![CandidateAttribute::Gram]);

            let mut combined = vec![CandidateAttribute::User];
            append_attribute(&mut combined, CandidateAttribute::Gram);
            append_attribute(&mut combined, CandidateAttribute::Gram);
            assert_eq!(
                combined,
                vec![CandidateAttribute::Gram, CandidateAttribute::User]
            );
            let mut abbreviation = vec![CandidateAttribute::Abbreviation];
            append_attribute(&mut abbreviation, CandidateAttribute::Gram);
            assert_eq!(
                abbreviation,
                vec![CandidateAttribute::Abbreviation, CandidateAttribute::Gram]
            );
        }

        #[test]
        fn correction_word_limit_does_not_discard_single_character_candidates() {
            let regular = vec![
                Candidate {
                    id: 1,
                    text: "普通甲词".to_owned(),
                    consumed_code_len: 5,
                    code: "input".to_owned(),
                    source: CandidateSource::Dictionary,
                    score_q16: 100,
                    attributes: Vec::new(),
                    annotation: None,
                },
                Candidate {
                    id: 2,
                    text: "普通乙词".to_owned(),
                    consumed_code_len: 5,
                    code: "input".to_owned(),
                    source: CandidateSource::Dictionary,
                    score_q16: 0,
                    attributes: Vec::new(),
                    annotation: None,
                },
            ];
            let corrections = (0..12)
                .map(|index| Candidate {
                    id: 10 + index,
                    text: char::from_u32(0x4e00 + index).unwrap().to_string(),
                    consumed_code_len: 5,
                    code: "input".to_owned(),
                    source: CandidateSource::Dictionary,
                    score_q16: 12 - index as i32,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                })
                .collect();

            let candidates = append_correction_candidates(regular, corrections, 1, &Default::default());

            assert_eq!(
                candidates
                    .iter()
                    .filter(|candidate| candidate.text.chars().count() == 1)
                    .count(),
                12
            );
            assert_eq!(
                candidates
                    .iter()
                    .filter(|candidate| candidate.text.chars().count() > 1)
                    .count(),
                1
            );
        }

        #[test]
        fn abbreviation_scores_participate_in_correction_cutoff() {
            let ordinary = vec![
                Candidate {
                    id: 1,
                    text: "缩写候选".to_owned(),
                    consumed_code_len: 3,
                    code: "shurufa".to_owned(),
                    source: CandidateSource::Dictionary,
                    score_q16: 100_000,
                    attributes: vec![CandidateAttribute::Abbreviation],
                    annotation: None,
                },
                Candidate {
                    id: 2,
                    text: "普通候选".to_owned(),
                    consumed_code_len: 3,
                    code: "srf".to_owned(),
                    source: CandidateSource::Dictionary,
                    score_q16: 50_000,
                    attributes: Vec::new(),
                    annotation: None,
                },
            ];
            let correction = Candidate {
                id: 3,
                text: "纠错候选".to_owned(),
                consumed_code_len: 3,
                code: "srf".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: 60_000,
                attributes: vec![CandidateAttribute::Correction],
                annotation: None,
            };

            let candidates =
                append_correction_candidates(ordinary, vec![correction], 64, &Default::default());
            assert!(!candidates
                .iter()
                .any(|candidate| candidate.text == "纠错候选"));
        }

        #[test]
        fn correction_cutoff_uses_the_configured_edit_penalty() {
            let ordinary: Vec<_> = [100, 0]
                .into_iter()
                .enumerate()
                .map(|(index, score)| Candidate {
                    id: index as u32 + 1,
                    text: format!("普通{index}"),
                    consumed_code_len: 5,
                    code: "input".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: score,
                    attributes: Vec::new(),
                    annotation: None,
                })
                .collect();
            let correction = Candidate {
                id: 3,
                text: "纠错候选".into(),
                score_q16: 60,
                attributes: vec![CandidateAttribute::Correction],
                annotation: None,
                ..ordinary[0].clone()
            };
            for (penalty, expected) in [(40, false), (41, true)] {
                let mut parameters = yivacy_rules::EngineParameters::default();
                parameters.ranking.correction_edit_penalty_q16 = penalty;
                let candidates = append_correction_candidates(
                    ordinary.clone(),
                    vec![correction.clone()],
                    64,
                    &parameters,
                );
                assert_eq!(
                    candidates.iter().any(|candidate| candidate.id == 3),
                    expected
                );
            }
        }

        #[test]
        fn candidate_budget_keeps_low_ranked_characters_and_distinct_consumed_lengths() {
            let mut candidates = (0..40)
                .map(|index| Candidate {
                    id: index + 1,
                    text: format!("词语{index}"),
                    consumed_code_len: 5,
                    code: "abcde".to_owned(),
                    source: CandidateSource::Dictionary,
                    score_q16: 10_000 - index as i32,
                    attributes: Vec::new(),
                    annotation: None,
                })
                .collect::<Vec<_>>();
            candidates.extend((0..70).map(|index| Candidate {
                id: 100 + index,
                text: char::from_u32(0x4e00 + index).unwrap().to_string(),
                consumed_code_len: 5,
                code: "abcde".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: 100 - index as i32,
                attributes: Vec::new(),
                annotation: None,
            }));
            candidates.extend([1, 2].into_iter().map(|consumed_code_len| Candidate {
                id: 200 + u32::from(consumed_code_len),
                text: "同".to_owned(),
                consumed_code_len,
                code: "abcde".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: -(consumed_code_len as i32),
                attributes: Vec::new(),
                annotation: None,
            }));

            let merged = merge_candidates(
                candidates,
                "abcde",
                yivacy_rules::DecoderParameters::DEFAULT.max_word_candidates,
            );

            assert_eq!(
                merged
                    .iter()
                    .filter(|candidate| candidate.text.chars().count() == 1)
                    .count(),
                72
            );
            assert_eq!(
                merged
                    .iter()
                    .filter(|candidate| candidate.text.chars().count() > 1)
                    .count(),
                yivacy_rules::DecoderParameters::DEFAULT.max_word_candidates
            );
            assert!(merged
                .iter()
                .any(|candidate| { candidate.text == "同" && candidate.consumed_code_len == 1 }));
            assert!(merged
                .iter()
                .any(|candidate| { candidate.text == "同" && candidate.consumed_code_len == 2 }));
        }

        #[test]
        fn correction_candidates_share_score_order_and_are_limited_after_filtering() {
            let regular: Vec<_> = (0..64)
                .map(|index| Candidate {
                    id: index + 1,
                    text: format!("普通{index}"),
                    consumed_code_len: 5,
                    code: "input".to_owned(),
                    source: CandidateSource::Dictionary,
                    score_q16: 64 - index as i32,
                    attributes: Vec::new(),
                    annotation: None,
                })
                .collect();
            let corrections: Vec<_> = (0..10)
                .map(|index| Candidate {
                    id: 100 + index,
                    text: format!("纠正{index}"),
                    consumed_code_len: 5,
                    code: "input".to_owned(),
                    source: CandidateSource::Dictionary,
                    score_q16: 65 - index as i32,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                })
                .collect();

            let combined = append_correction_candidates(
                regular.clone(),
                corrections.clone(),
                64,
                &Default::default(),
            );
            assert_eq!(combined.len(), 64);
            assert_eq!(combined[0].text, "纠正0");
            assert_eq!(combined[1].text, "普通0");
            assert_eq!(
                combined
                    .iter()
                    .filter(|candidate| candidate
                        .attributes
                        .contains(&CandidateAttribute::Correction))
                    .count(),
                8
            );
            assert_eq!(
                append_correction_candidates(regular.clone(), Vec::new(), 64, &Default::default()),
                regular
            );
            let mut outside_score_window = corrections.clone();
            outside_score_window[0].score_q16 = -100_000;
            let filtered = append_correction_candidates(
                regular.clone(),
                outside_score_window,
                64,
                &Default::default(),
            );
            assert!(!filtered.iter().any(|candidate| candidate.text == "纠正0"));
            let mut duplicates = corrections;
            duplicates.push(regular[0].clone());
            let small_limit = append_correction_candidates(regular, duplicates, 3, &Default::default());
            assert_eq!(small_limit.len(), 3);
            assert_eq!(small_limit[0].text, "纠正0");
            assert_eq!(small_limit[1].text, "普通0");
            assert_eq!(small_limit[2].text, "纠正1");
        }

        #[test]
        fn decoded_path_lookup_matches_exact_length_and_text() {
            let candidate = |consumed_code_len, text: &str| Candidate {
                id: 0,
                text: text.to_owned(),
                consumed_code_len,
                code: String::new(),
                source: CandidateSource::Dictionary,
                score_q16: 0,
                attributes: Vec::new(),
                annotation: None,
            };
            let mut paths = DecodedPaths::default();
            paths.insert(
                &candidate(2, "ab"),
                vec![LearningToken {
                    code: "a".to_owned(),
                    text: "甲".to_owned(),
                    reading: Vec::new(),
                }],
            );
            paths.insert(&candidate(2, "abc"), Vec::new());
            paths.insert(&candidate(3, "ab"), Vec::new());
            assert_eq!(paths.get(2, "ab").map(|path| path.len()), Some(1));
            assert_eq!(paths.get(2, "abc"), Some([].as_slice()));
            assert_eq!(paths.get(3, "ab"), Some([].as_slice()));
            assert!(paths.get(2, "a").is_none());
            assert!(paths.get(1, "ab").is_none());
        }
    };
    (model) => {
        use yivacy_types::CandidateAttribute;
        use crate::analysis::{best_segments_with_analysis_settings, prune_mixed_segment_edges, CandidateMatchKind, SegmentationAnalysis};
        use crate::recall::{abbreviation_candidates, prefix_candidates, prefix_unit_candidates_with_ranking, retain_candidate_budget};
        use crate::beam::{
            beam_candidates_with_analysis, beam_rank_cache_key, cached_bucket_prefix_bounds,
            rank_relative_scored_entries_with_limit, rank_scored_entries_with_limit,
            relative_rank_is_exact, test_prune_paths as prune_paths,
            test_rank_edge_entries as rank_edge_entries, BeamSearchSettings, PreparedTextGroups,
            RelativeScoredBeamEntry, ScoredBeamEntry, SharedLearningToken, SharedPathNode,
            TestBeamRankCache as BeamRankCache, TestEdgeRankRequest as EdgeRankRequest,
            TestPartialPath as PartialPath, TestPruneScratch as PruneScratch,
            TestRankEdgeScratch as RankEdgeScratch,
        };
        use crate::learned::{BeamEdge, BeamEdgeView, LearnedEdgeDraft};
        use crate::scoring::{
            segment_boundary_penalty_q16, BeamEntry, BeamModelSettings, BeamScoreCache,
            BeamScoringContext, EntryScoreParts, HistorySnapshot, PreparedBeamEntry,
            PreparedEntryCache, PreparedEntryMetadata,
        };
        use yivacy_pinyin::SpellingRules;
        use yivacy_rules::{DecoderParameters, EngineParameters, RankingParameters};
        use std::collections::{HashMap, HashSet};
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        use yivacy_dict::{DictionaryEntry, MemoryDictionary};
        use yivacy_types::{ContextScoreSnapshot, SegmentKind};

        fn learned_word(text: &str, code: &str, reading: &[&str]) -> yivacy_types::LearnedWord {
            yivacy_types::LearnedWord {
                code: code.to_owned(),
                text: text.to_owned(),
                reading: reading.iter().map(|syllable| (*syllable).to_owned()).collect(),
                preference_q16: 0,
                permanent: false,
            }
        }

        #[test]
        fn attribute_tie_breakers_preserve_label_sequence_ordering() {
            use yivacy_types::{Candidate, CandidateSource};
            let labels = [
                (CandidateAttribute::Abbreviation, "abbrev"),
                (CandidateAttribute::Gram, "gram"),
                (CandidateAttribute::User, "user"),
                (CandidateAttribute::Correction, "纠错"),
            ];
            let mut cases = Vec::new();
            for mask in 0..16 {
                for order in [[0, 1, 2, 3], [3, 1, 2, 0]] {
                    let selected: Vec<_> = order.into_iter().filter(|index| mask & (1 << index) != 0)
                        .map(|index| labels[index]).collect();
                    let annotation = (!selected.is_empty()).then(|| selected.iter()
                        .map(|(_, label)| *label).collect::<Vec<_>>().join(" · "));
                    cases.push((Candidate {
                        id: 1, text: "你好".into(), code: "nihao".into(), consumed_code_len: 5,
                        source: CandidateSource::Dictionary, score_q16: 10,
                        attributes: selected.iter().map(|(attribute, _)| *attribute).collect(),
                        annotation: None,
                    }, annotation));
                }
            }
            for (left, left_label) in &cases {
                for (right, right_label) in &cases {
                    assert_eq!(crate::candidate_order(left, right), left_label.cmp(right_label));
                }
                for annotation in [None, Some("扩展说明".into()), Some("纠错 · abbrev".into())] {
                    let mut displayed = left.clone();
                    displayed.annotation = annotation;
                    assert_eq!(crate::candidate_order(left, &displayed), std::cmp::Ordering::Equal);
                }
            }
        }

        #[test]
        fn streaming_recall_matches_full_sort_for_duplicates_ties_and_word_budgets() {
            use crate::recall::RecallSelection;
            use yivacy_types::{Candidate, CandidateSource};
            let rows: Vec<_> = (0..600).map(|index| Candidate {
                id: index as u32,
                text: if index % 3 == 0 {
                    char::from_u32(0x4e00 + index % 100).unwrap().to_string()
                } else { format!("词{}", index % 70) },
                code: ["shi", "shishi", "shishang"][index as usize % 3].into(),
                consumed_code_len: (index % 4 + 1) as u16,
                source: CandidateSource::Dictionary,
                score_q16: [i32::MIN, -10, 0, 10, i32::MAX][index as usize % 5],
                attributes: if index % 2 == 0 { vec![CandidateAttribute::Abbreviation] } else { Vec::new() },
                annotation: None,
            }).collect();
            for offset in [0, 1, 71, 301] {
                let mut input = rows.clone();
                input.rotate_left(offset);
                for reverse in [false, true] {
                    if reverse { input.reverse(); }
                    for limit in [1, 16, 32] {
                        let mut expected = input.clone();
                        expected.sort_by(|left, right| crate::candidate_order(left, right)
                            .then_with(|| right.consumed_code_len.cmp(&left.consumed_code_len)));
                        let mut seen = HashSet::new();
                        expected.retain(|candidate| seen.insert((candidate.text.clone(), candidate.consumed_code_len)));
                        retain_candidate_budget(&mut expected, limit);
                        let mut selection = RecallSelection::new(limit);
                        for candidate in input.iter().cloned() { selection.insert(candidate); }
                        assert_eq!(selection.finish(), expected);
                    }
                }
            }
        }

        #[test]
        fn prepared_dictionary_bucket_shares_readings_and_matches_key_lookup() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("甲", ["jia"], 100),
                DictionaryEntry::from_syllables("家", ["jia"], 90),
                DictionaryEntry::from_literal_code("快捷", "jia", 80),
            ]);
            let analysis = SegmentationAnalysis::new(&dictionary, "jia", 0);
            let edge = analysis.edges.iter().find(|edge| edge.start == 0 && edge.end == 3
                && edge.reading.as_deref() == Some(&["jia".to_owned()][..]) && edge.key_id.is_some()).unwrap();
            let settings = BeamModelSettings::default_test();
            let mut cache = PreparedEntryCache::default();
            let bucket = cache.get_or_prepare_bucket(&dictionary, edge, &settings, None);
            assert_eq!(bucket.len(), 2);
            assert!(Arc::ptr_eq(&bucket[0].metadata.reading, &bucket[1].metadata.reading));
            assert_eq!(bucket.iter().map(|row| row.entry.identity()).collect::<Vec<_>>(),
                dictionary.lookup_key(edge.key_id.unwrap(), usize::MAX).map(|entry| entry.identity()).collect::<Vec<_>>());
        }

        fn decode_candidates(
            dictionary: &MemoryDictionary,
            code: &str,
            settings: BeamSearchSettings,
        ) -> Vec<yivacy_types::Candidate> {
            let analysis = SegmentationAnalysis::new(dictionary, code, 0);
            beam_candidates_with_analysis(
                dictionary, &analysis, settings, None, &[], None, None,
            )
            .unwrap()
            .into_iter()
            .map(|decoded| decoded.candidate)
            .collect()
        }

        #[test]
        fn corpus_priors_are_invariant_under_frequency_rescaling_including_zero_rows() {
            let entries = [
                ("清楚", vec!["qing", "chu"], 137),
                ("请", vec!["qing"], 1_263),
                ("出", vec!["chu"], 2_902),
                ("罄", vec!["qing"], 0),
            ];
            let make = |scale| {
                MemoryDictionary::new(entries.iter().map(|(text, reading, weight)| {
                    DictionaryEntry::from_syllables(*text, reading.iter().copied(), weight * scale)
                }))
            };
            let baseline = make(1);
            for scale in [10, 1_000, 100_000] {
                let dictionary = make(scale);
                for (text, _, weight) in &entries {
                    assert_eq!(
                        crate::weights::entry_score_q16(
                            &baseline,
                            &RankingParameters::DEFAULT,
                            *weight,
                            text,
                        ),
                        crate::weights::entry_score_q16(
                            &dictionary,
                            &RankingParameters::DEFAULT,
                            weight * scale,
                            text,
                        ),
                    );
                }
                assert_eq!(
                    decode_candidates(&baseline, "qingchu", BeamSearchSettings::new(64, 8)),
                    decode_candidates(
                        &dictionary,
                        "qingchu",
                        BeamSearchSettings::new(64, 8)
                    )
                );
            }
        }

        #[test]
        fn zero_frequency_corpora_have_finite_uniform_priors() {
            for weight in [0, i32::MAX] {
                let dictionary = MemoryDictionary::new([
                    DictionaryEntry::from_syllables("清", ["qing"], weight),
                    DictionaryEntry::from_syllables("请", ["qing"], weight),
                ]);
                let candidates = crate::exact_candidates_with_analysis(
                    &dictionary,
                    &crate::SegmentationAnalysis::new(&dictionary, "qing", 0),
                    8,
                    |_| {},
                    None,
                )
                .unwrap();
                assert_eq!(candidates.len(), 2);
                assert_eq!(candidates[0].score_q16, -RankingParameters::DEFAULT.q16_score_unit);
                assert_eq!(candidates[0].score_q16, candidates[1].score_q16);
            }
        }

        #[test]
        fn segmentation_uses_corpus_priors_and_the_configured_boundary_cost() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("春", ["chun"], 1_000_000),
                DictionaryEntry::from_syllables("风", ["feng"], 1_000_000),
                DictionaryEntry::from_syllables("春风", ["chun", "feng"], 1_000),
            ]);
            let analysis = SegmentationAnalysis::new(&dictionary, "chunfeng", 0);
            let loose = crate::analysis::best_segments_with_analysis_settings(&analysis, 0, None)
                .unwrap()
                .unwrap();
            let tight = crate::analysis::best_segments_with_analysis_settings(&analysis, 64, None)
                .unwrap()
                .unwrap();
            assert_eq!(
                loose
                    .iter()
                    .map(|segment| segment.code.as_str())
                    .collect::<Vec<_>>(),
                ["chun", "feng"]
            );
            assert_eq!(
                tight
                    .iter()
                    .map(|segment| segment.code.as_str())
                    .collect::<Vec<_>>(),
                ["chunfeng"]
            );
            assert_eq!(
                beam_candidates_with_analysis(
                    &dictionary,
                    &crate::SegmentationAnalysis::new(&dictionary, "chunfeng", 0),
                    BeamSearchSettings::new(64, 8).with_context_settings(0, 0, 4),
                    None,
                    &[],
                    None,
                    None
                )
                .unwrap()[0]
                    .token_path
                    .len(),
                loose.len()
            );
        }

        struct LearnedWordSnapshot(yivacy_types::LearnedWordIndex);

        impl ContextScoreSnapshot for LearnedWordSnapshot {
            fn score_q16(&self, _previous_word: &str, _next_word: &str) -> i32 {
                0
            }

            fn phrase_bonus_q16(&self, code: &str, text: &str) -> i32 {
                self.0
                    .groups()
                    .iter()
                    .flat_map(|group| &group.words)
                    .find(|word| word.code == code && word.text == text)
                    .map_or(0, |word| word.preference_q16)
            }

            fn learned_word_index(&self) -> &yivacy_types::LearnedWordIndex {
                &self.0
            }
        }

        #[test]
        fn abbreviation_scores_every_matched_key_and_deduplicates_before_limiting() {
            let syllables = ["na", "ne", "ni", "nu", "nv", "nao", "nei", "nan", "nang"];
            let mut entries = (0..80).map(|index| DictionaryEntry::from_syllables(
                "重复词", ["ni", syllables[index / 9], syllables[index % 9]], 1_000,
            )).collect::<Vec<_>>();
            entries.push(DictionaryEntry::from_syllables("偏好词", ["ni", "nian", "ning"], 1));
            entries.push(DictionaryEntry::from_syllables("普通词", ["ni", "ning", "nian"], 50));
            let dictionary = MemoryDictionary::new(entries);
            let parameters = EngineParameters::default();
            let rules = SpellingRules::default();
            let candidates = abbreviation_candidates(&dictionary, "nnn", &parameters, &rules, 16, |candidate| {
                if candidate.text == "偏好词" {
                    candidate.score_q16 += 81_920;
                }
            }, None).unwrap();
            assert_eq!(candidates[0].text, "偏好词");
            assert_eq!(candidates.len(), 3);
        }

        #[test]
        fn recall_cancellation_during_ranking_discards_partial_results() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 100),
            ]);
            let parameters = EngineParameters::default();
            let rules = SpellingRules::default();
            let cancellation = AtomicBool::new(false);
            assert!(prefix_candidates(&dictionary, "ni", &parameters, 16, |_| {
                cancellation.store(true, std::sync::atomic::Ordering::Release);
            }, None, Some(&cancellation)).is_none());
            cancellation.store(false, std::sync::atomic::Ordering::Release);
            assert!(abbreviation_candidates(&dictionary, "nh", &parameters, &rules, 16, |_| {
                cancellation.store(true, std::sync::atomic::Ordering::Release);
            }, Some(&cancellation)).is_none());
        }

        #[test]
        fn learned_words_decode_corrected_readings_with_the_shared_edit_budget() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("中", ["zhong"], 100),
            ]);
            let snapshot = LearnedWordSnapshot(yivacy_types::LearnedWordIndex::new(vec![
                yivacy_types::LearnedWord {
                    code: "shuru".to_owned(),
                    text: "书入".to_owned(),
                    reading: vec!["shu".to_owned(), "ru".to_owned()],
                    preference_q16: 40_960,
                    permanent: true,
                },
                yivacy_types::LearnedWord {
                    code: "shi".to_owned(),
                    text: "事".to_owned(),
                    reading: vec!["shi".to_owned()],
                    preference_q16: 40_960,
                    permanent: true,
                },
            ]));
            let settings = BeamSearchSettings::new(48, 32);
            let decode = |code, edits| {
                beam_candidates_with_analysis(
                    &dictionary, &SegmentationAnalysis::new(&dictionary, code, edits),
                    settings, None, &[], Some(&snapshot), None,
                ).unwrap()
            };
            let normal = decode("shuru", 0).into_iter().find(|row| row.candidate.text == "书入").unwrap();
            for code in ["sjuru", "shueu"] {
                assert!(!decode(code, 0).iter().any(|row| row.candidate.text == "书入"));
                let corrected = decode(code, 1).into_iter().find(|row| row.candidate.text == "书入")
                    .expect("a learned word must match the correction graph");
                assert!(corrected.candidate.attributes.contains(&CandidateAttribute::Correction));
                assert_eq!(corrected.token_path, normal.token_path);
                assert_eq!(
                    corrected.candidate.score_q16,
                    normal.candidate.score_q16 - RankingParameters::DEFAULT.correction_edit_penalty_q16
                );
            }
            assert!(!decode("sjueu", 1).iter().any(|row| row.candidate.text == "书入"));
            assert!(decode("sjueu", 2).iter().any(|row| row.candidate.text == "书入"));
            assert!(decode("zhongsjuru", 1).iter().any(|row| row.candidate.text == "中书入"));
            assert!(decode("shii", 1).iter().any(|row| row.candidate.text == "事"));
        }

        #[test]
        fn learned_phrase_reading_can_differ_from_raw_input_code() {
            let dictionary = MemoryDictionary::new(std::iter::empty::<DictionaryEntry>());
            let snapshot = LearnedWordSnapshot(yivacy_types::LearnedWordIndex::new(vec![
                yivacy_types::LearnedWord {
                    code: "nh".to_owned(),
                    text: "你好".to_owned(),
                    reading: vec!["ni".to_owned(), "hao".to_owned()],
                    preference_q16: 4_096,
                    permanent: true,
                },
            ]));

            let candidates = beam_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "nihao", 0),
                BeamSearchSettings::new(8, 8).with_context_settings(0, 0, 4),
                None,
                &[],
                Some(&snapshot),
                None,
            )
            .unwrap();

            let learned = candidates
                .iter()
                .find(|candidate| candidate.candidate.text == "你好")
                .expect("permanent learned phrase should be decoded");
            assert_eq!(learned.candidate.attributes, vec![CandidateAttribute::User]);
        }

        #[test]
        fn full_phrase_permanent_label_survives_higher_scoring_split_path_deduplication() {
            struct SplitPathSnapshot(LearnedWordSnapshot);

            impl ContextScoreSnapshot for SplitPathSnapshot {
                fn score_q16(&self, previous_word: &str, next_word: &str) -> i32 {
                    if previous_word == "你" && next_word == "好" {
                        100_000
                    } else {
                        0
                    }
                }

                fn phrase_bonus_q16(&self, code: &str, text: &str) -> i32 {
                    self.0.phrase_bonus_q16(code, text)
                }

                fn learned_word_index(&self) -> &yivacy_types::LearnedWordIndex {
                    self.0.learned_word_index()
                }
            }

            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你", ["ni"], 100_000),
                DictionaryEntry::from_syllables("好", ["hao"], 100_000),
            ]);

            for input_code in ["nihao", "ni'hao"] {
                for (permanent, expected_attributes) in [(true, vec![CandidateAttribute::User]), (false, Vec::new())] {
                    let snapshot = SplitPathSnapshot(LearnedWordSnapshot(
                        yivacy_types::LearnedWordIndex::new(vec![yivacy_types::LearnedWord {
                            code: "nihao".to_owned(),
                            text: "你好".to_owned(),
                            reading: vec!["ni".to_owned(), "hao".to_owned()],
                            preference_q16: 0,
                            permanent,
                        }]),
                    ));
                    let candidates = beam_candidates_with_analysis(
                        &dictionary,
                        &crate::SegmentationAnalysis::new(&dictionary, input_code, 0),
                        BeamSearchSettings::new(16, 8).with_context_settings(100, 0, 4),
                        None,
                        &[],
                        Some(&snapshot),
                        None,
                    )
                    .unwrap();
                    let phrase = candidates
                        .iter()
                        .find(|candidate| candidate.candidate.text == "你好")
                        .expect("full phrase candidate should be retained");

                    assert_eq!(phrase.token_path.len(), 2);
                    assert_eq!(phrase.candidate.code, input_code);
                    assert_eq!(phrase.candidate.attributes, expected_attributes);
                }
            }
        }

        #[test]
        fn frequency_only_learned_phrase_ranks_without_the_user_label() {
            let dictionary = MemoryDictionary::new(std::iter::empty::<DictionaryEntry>());
            let snapshot = LearnedWordSnapshot(yivacy_types::LearnedWordIndex::new(vec![
                yivacy_types::LearnedWord {
                    code: "nh".to_owned(),
                    text: "你好".to_owned(),
                    reading: vec!["ni".to_owned(), "hao".to_owned()],
                    preference_q16: 4_096,
                    permanent: false,
                },
            ]));

            let candidates = beam_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "nihao", 0),
                BeamSearchSettings::new(8, 8).with_context_settings(0, 0, 4),
                None,
                &[],
                Some(&snapshot),
                None,
            )
            .unwrap();
            let learned = candidates
                .iter()
                .find(|candidate| candidate.candidate.text == "你好")
                .expect("frequency learned phrase should remain available");
            assert!(learned.candidate.attributes.is_empty());

            let neutral_snapshot = LearnedWordSnapshot(yivacy_types::LearnedWordIndex::new(vec![
                yivacy_types::LearnedWord {
                    code: "nh".to_owned(),
                    text: "你好".to_owned(),
                    reading: vec!["ni".to_owned(), "hao".to_owned()],
                    preference_q16: 0,
                    permanent: false,
                },
            ]));
            let neutral = beam_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "nihao", 0),
                BeamSearchSettings::new(8, 8).with_context_settings(0, 0, 4),
                None,
                &[],
                Some(&neutral_snapshot),
                None,
            )
            .unwrap();
            let neutral = neutral
                .iter()
                .find(|candidate| candidate.candidate.text == "你好")
                .expect("frequency learned phrase should remain available at zero weight");
            assert!(learned.candidate.score_q16 > neutral.candidate.score_q16);
        }

        #[test]
        fn unrelated_popular_learned_words_do_not_hide_a_matching_phrase() {
            let dictionary = MemoryDictionary::new(std::iter::empty::<DictionaryEntry>());
            let mut learned_words = (0..DecoderParameters::DEFAULT.max_learned_words_per_search)
                .map(|index| yivacy_types::LearnedWord {
                    code: "wo".to_owned(),
                    text: format!("无关{index}"),
                    reading: vec!["wo".to_owned()],
                    preference_q16: 100_000,
                    permanent: false,
                })
                .collect::<Vec<_>>();
            learned_words.push(yivacy_types::LearnedWord {
                code: "nihao".to_owned(),
                text: "目标词".to_owned(),
                reading: vec!["ni".to_owned(), "hao".to_owned()],
                preference_q16: 1,
                permanent: false,
            });
            let snapshot = LearnedWordSnapshot(yivacy_types::LearnedWordIndex::new(learned_words));

            let candidates = beam_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "nihao", 0),
                BeamSearchSettings::new(8, 8),
                None,
                &[],
                Some(&snapshot),
                None,
            )
            .unwrap();

            assert!(candidates
                .iter()
                .any(|candidate| candidate.candidate.text == "目标词"));
        }

        #[test]
        fn learned_index_limits_by_preference_and_skips_unusable_words() {
            use yivacy_pinyin::PinyinGraph;
            use yivacy_types::{LearnedWord, LearnedWordIndex};

            let parameters = EngineParameters::default();
            let mut words = (0..DecoderParameters::DEFAULT.max_learned_words_per_search)
                .map(|index| LearnedWord {
                    code: "nihao".to_owned(),
                    text: format!("高频词{index:03}"),
                    reading: vec!["ni".to_owned(), "hao".to_owned()],
                    preference_q16: 10_000 - index as i32,
                    permanent: false,
                })
                .collect::<Vec<_>>();
            words.push(LearnedWord {
                code: "nihao".to_owned(),
                text: "目标词".to_owned(),
                reading: vec!["ni".to_owned(), "hao".to_owned()],
                preference_q16: 1,
                permanent: false,
            });
            words.push(LearnedWord {
                code: String::new(),
                text: String::new(),
                reading: vec!["ni".to_owned(), "hao".to_owned()],
                preference_q16: 20_000,
                permanent: false,
            });
            let index = LearnedWordIndex::new(words);
            let mut edges: Vec<Vec<LearnedEdgeDraft>> =
                (0.."nihao".chars().count()).map(|_| Vec::new()).collect();
            crate::learned::add_learned_edges(
                &PinyinGraph::new("nihao", 0),
                None,
                &index,
                &parameters,
                &mut edges,
                None,
            )
            .expect("uncancelled learned lookup should complete");
            let texts = edges
                .iter()
                .flatten()
                .flat_map(|edge| edge.learned_words.iter())
                .map(|entry| entry.text.as_str())
                .collect::<Vec<_>>();
            assert!(texts.iter().any(|text| *text == "高频词000"));
            assert!(
                !texts.iter().any(|text| *text == "目标词"),
                "the preference limit should drop the weakest matching word"
            );

            let index = LearnedWordIndex::new(vec![
                LearnedWord {
                    code: "nihao".to_owned(),
                    text: "无读音".to_owned(),
                    reading: Vec::new(),
                    preference_q16: 900,
                    permanent: true,
                },
                LearnedWord {
                    code: "xian".to_owned(),
                    text: "不匹配".to_owned(),
                    reading: vec!["xian".to_owned()],
                    preference_q16: 800,
                    permanent: false,
                },
            ]);
            let mut edges: Vec<Vec<LearnedEdgeDraft>> =
                (0.."nihao".chars().count()).map(|_| Vec::new()).collect();
            crate::learned::add_learned_edges(
                &PinyinGraph::new("nihao", 0),
                None,
                &index,
                &parameters,
                &mut edges,
                None,
            )
            .expect("a learned lookup without usable readings should complete");
            assert!(edges
                .iter()
                .flatten()
                .all(|edge| edge.learned_words.is_empty()));
        }

        #[test]
        fn learned_matches_cover_every_repeated_start_position() {
            struct LearnedOnly(yivacy_types::LearnedWordIndex);
            impl ContextScoreSnapshot for LearnedOnly {
                fn score_q16(&self, _previous: &str, _next: &str) -> i32 {
                    0
                }
                fn learned_word_index(&self) -> &yivacy_types::LearnedWordIndex {
                    &self.0
                }
            }

            let scorer = LearnedOnly(yivacy_types::LearnedWordIndex::new(vec![
                yivacy_types::LearnedWord {
                    code: "nihao".to_owned(),
                    text: "你好".to_owned(),
                    reading: vec!["ni".to_owned(), "hao".to_owned()],
                    preference_q16: 900,
                    permanent: false,
                },
            ]));
            let expected = "你好".repeat(5);
            let dictionaries = [
                MemoryDictionary::new(Vec::<DictionaryEntry>::new()),
                MemoryDictionary::new([
                    DictionaryEntry::from_syllables("你", ["ni"], 100),
                    DictionaryEntry::from_syllables("好", ["hao"], 100),
                ]),
            ];
            for dictionary in dictionaries {
                let code = "nihao".repeat(5);
                let analysis = SegmentationAnalysis::new(&dictionary, &code, 0);
                let candidates = beam_candidates_with_analysis(
                    &dictionary,
                    &analysis,
                    BeamSearchSettings::new(64, 8),
                    None,
                    &[],
                    Some(&scorer),
                    None,
                )
                .unwrap();
                assert!(
                    candidates
                        .iter()
                        .any(|decoded| decoded.candidate.text == expected),
                    "every learned start must remain reachable"
                );
            }
        }

        #[test]
        fn cancelled_model_search_stops_before_returning_partial_results() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("中", ["zhong"], 100),
                DictionaryEntry::from_syllables("国", ["guo"], 90),
            ]);
            let cancellation = AtomicBool::new(true);

            let learned_index = yivacy_types::LearnedWordIndex::new(vec![yivacy_types::LearnedWord {
                code: "zhongguo".to_owned(),
                text: "中国".to_owned(),
                reading: vec!["zhong".to_owned(), "guo".to_owned()],
                preference_q16: 1,
                permanent: false,
            }]);
            let mut learned_edges: Vec<Vec<LearnedEdgeDraft>> = (0.."zhongguo".chars().count())
                .map(|_| Vec::new())
                .collect();
            assert!(crate::learned::add_learned_edges(
                &yivacy_pinyin::PinyinGraph::new("zhongguo", 0),
                None,
                &learned_index,
                &EngineParameters::default(),
                &mut learned_edges,
                Some(&cancellation),
            )
            .is_none());

            assert!(crate::SegmentationAnalysis::new_incremental_cancellable(
                &dictionary,
                "zhongguo",
                0,
                None,
                Arc::default(),
                &cancellation
            )
            .map(|analysis| analysis.edges)
            .is_none());
            assert!(best_segments_with_analysis_settings(
                &crate::SegmentationAnalysis::new(&dictionary, "zhongguo", 0),
                RankingParameters::DEFAULT.boundary_penalty_units,
                Some(&cancellation)
            )
            .unwrap()
            .is_none());
            assert!(beam_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "zhongguo", 0),
                BeamSearchSettings::new(64, 64),
                None,
                &[],
                None,
                Some(&cancellation)
            )
            .map(|decoded| decoded
                .into_iter()
                .map(|decoded| decoded.candidate)
                .collect::<Vec<_>>())
            .is_none());
            assert!(beam_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "zhongguo", 1),
                BeamSearchSettings::new(64, 8),
                None,
                &[],
                None,
                Some(&cancellation)
            )
            .map(|decoded| decoded
                .into_iter()
                .map(|decoded| decoded.candidate)
                .collect::<Vec<_>>())
            .is_none());
        }

        struct PairContextScore(i32);

        #[test]
        fn ranked_recall_discards_choices_when_cancelled_during_scoring() {
            let dictionary =
                MemoryDictionary::new([DictionaryEntry::from_syllables("书", ["shu"], 100)]);
            let analysis = SegmentationAnalysis::new(&dictionary, "shufu", 0);
            let cancellation = AtomicBool::new(false);
            assert!(crate::exact_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "shu", 0),
                35,
                |_| cancellation.store(true, std::sync::atomic::Ordering::Release),
                Some(&cancellation)
            )
            .is_none());
            cancellation.store(false, std::sync::atomic::Ordering::Release);
            assert!(prefix_unit_candidates_with_ranking(
                &dictionary,
                &analysis,
                35,
                |_| cancellation.store(true, std::sync::atomic::Ordering::Release),
                Some(&cancellation),
            )
            .is_none());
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
                DictionaryEntry::from_syllables("你", ["ni"], 100),
                DictionaryEntry::from_syllables("好", ["hao"], 100),
            ]);
            let context = PairContextScore(50_000);
            let score_at_zero = beam_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "nihao", 0),
                BeamSearchSettings::new(64, 8).with_context_settings(0, 32, 3),
                None,
                &[],
                Some(&context),
                None,
            )
            .unwrap()[0]
                .candidate
                .score_q16;
            let score_at_twenty = beam_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "nihao", 0),
                BeamSearchSettings::new(64, 8).with_context_settings(20, 32, 3),
                None,
                &[],
                Some(&context),
                None,
            )
            .unwrap()[0]
                .candidate
                .score_q16;
            assert_eq!(score_at_twenty - score_at_zero, 10_000);
        }

        #[test]
        fn boundary_penalty_controls_the_preferred_segmentation() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("甲乙", ["ni", "hao"], 100),
                DictionaryEntry::from_syllables("甲", ["ni"], 10_000),
                DictionaryEntry::from_syllables("乙", ["hao"], 10_000),
            ]);
            let without_penalty = beam_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "nihao", 0),
                BeamSearchSettings::new(64, 8).with_context_settings(20, 0, 3),
                None,
                &[],
                None,
                None,
            )
            .unwrap();
            let with_high_penalty = beam_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "nihao", 0),
                BeamSearchSettings::new(64, 8).with_context_settings(20, 64, 3),
                None,
                &[],
                None,
                None,
            )
            .unwrap();
            assert_eq!(without_penalty[0].candidate.text, "甲乙");
            assert_eq!(without_penalty[0].token_path.len(), 2);
            assert_eq!(with_high_penalty[0].candidate.text, "甲乙");
            assert_eq!(with_high_penalty[0].token_path.len(), 1);
        }

        #[test]
        fn beam_keeps_multiple_text_paths_for_each_two_word_context() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你", ["ni"], 100),
                DictionaryEntry::from_syllables("泥", ["ni"], 100),
                DictionaryEntry::from_syllables("好", ["hao"], 100),
                DictionaryEntry::from_syllables("中", ["zhong"], 100),
                DictionaryEntry::from_syllables("国", ["guo"], 100),
            ]);
            let candidates = beam_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "nihaozhongguo", 0),
                BeamSearchSettings::new(64, 64).with_context_settings(20, 32, 2),
                None,
                &[],
                None,
                None,
            )
            .unwrap();
            let texts = candidates
                .iter()
                .map(|candidate| candidate.candidate.text.as_str())
                .collect::<Vec<_>>();
            assert!(texts.contains(&"你好中国"));
            assert!(texts.contains(&"泥好中国"));
            assert!(candidates.len() >= 2);
        }

        #[test]
        fn candidate_order_and_scores_are_independent_of_insertion_order() {
            let forward = MemoryDictionary::new([
                DictionaryEntry::from_syllables("书", ["shu"], 10),
                DictionaryEntry::from_syllables("树", ["shu"], 20),
            ]);
            let reversed = MemoryDictionary::new([
                DictionaryEntry::from_syllables("树", ["shu"], 20),
                DictionaryEntry::from_syllables("书", ["shu"], 10),
            ]);
            let candidates_for = |dictionary: &MemoryDictionary| {
                crate::exact_candidates_with_analysis(
                    dictionary,
                    &crate::SegmentationAnalysis::new(dictionary, "shu", 0),
                    9,
                    |_| {},
                    None,
                )
                .unwrap()
            };
            let forward_candidates = candidates_for(&forward);
            let reversed_candidates = candidates_for(&reversed);
            assert_eq!(
                forward_candidates
                    .iter()
                    .map(|value| value.text.as_str())
                    .collect::<Vec<_>>(),
                ["树", "书"]
            );
            assert_eq!(forward_candidates.len(), reversed_candidates.len());
            for (forward_value, reversed_value) in forward_candidates.iter().zip(&reversed_candidates)
            {
                assert_eq!(forward_value.text, reversed_value.text);
                assert!(forward_value.score_q16 == reversed_value.score_q16);
            }
            assert!(forward_candidates[0].score_q16 > forward_candidates[1].score_q16);
            assert!(forward_candidates[0].score_q16 < i32::MAX);
        }

        #[test]
        fn abbreviation_lookup_returns_complete_dictionary_text() {
            let dictionary = MemoryDictionary::new([DictionaryEntry::from_syllables(
                "你好",
                ["ni", "hao"],
                332_885,
            )]);
            let candidates = abbreviation_candidates(
                &dictionary,
                "nh",
                &EngineParameters::default(),
                &SpellingRules::default(),
                16,
                |_| {},
                None,
            )
            .unwrap();
            assert_eq!(candidates[0].text, "你好");
            assert_eq!(candidates[0].attributes, vec![CandidateAttribute::Abbreviation]);
            assert!(candidates[0].score_q16 < i32::MAX);
        }

        #[test]
        fn abbreviation_candidates_cover_mixed_and_pure_initial_paths_with_penalties() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables(
                    "今天吃什么",
                    ["jin", "tian", "chi", "shen", "me"],
                    100_000,
                ),
                DictionaryEntry::from_syllables("当年也是", ["dang", "nian", "ye", "shi"], 100_000),
            ]);
            let parameters = EngineParameters::default();
            let rules = SpellingRules::default();

            let mixed = abbreviation_candidates(
                &dictionary,
                "jtchishenme",
                &parameters,
                &rules,
                16,
                |_| {},
                None,
            )
            .unwrap();
            let mixed_candidate = mixed
                .iter()
                .find(|candidate| candidate.text == "今天吃什么")
                .expect("mixed spelling should recall the sentence");
            assert_eq!(mixed_candidate.code, "jintianchishenme");
            assert_eq!(mixed_candidate.attributes, vec![CandidateAttribute::Abbreviation]);
            assert_eq!(
                mixed_candidate.score_q16,
                crate::weights::entry_score_q16(
                    &dictionary,
                    &RankingParameters::DEFAULT,
                    100_000,
                    "今天吃什么",
                ) - 2 * RankingParameters::DEFAULT.spelling_abbreviation_penalty_q16
            );
            let mixed_edge = crate::SegmentationAnalysis::new(&dictionary, "jtchishenme", 0)
                .edges
                .into_iter()
                .find(|edge| {
                    edge.start == 0
                        && edge.end == "jtchishenme".len()
                        && edge.code == mixed_candidate.code
                })
                .expect("the graph should retain the same mixed spelling");
            assert_eq!(
                mixed_candidate.score_q16,
                crate::weights::entry_score_q16(
                    &dictionary,
                    &RankingParameters::DEFAULT,
                    100_000,
                    "今天吃什么",
                ) - mixed_edge.penalty_q16
            );

            let initials = abbreviation_candidates(
                &dictionary,
                "dnys",
                &parameters,
                &rules,
                16,
                |_| {},
                None,
            )
            .unwrap();
            assert_eq!(initials[0].text, "当年也是");
            assert_eq!(initials[0].code, "dangnianyeshi");
            assert_eq!(
                initials[0].score_q16,
                crate::weights::entry_score_q16(
                    &dictionary,
                    &RankingParameters::DEFAULT,
                    100_000,
                    "当年也是",
                ) - 4 * RankingParameters::DEFAULT.spelling_abbreviation_penalty_q16
            );
        }

        #[test]
        fn homophone_match_kinds_preserve_reading_boundaries_and_text_union() {
            use CandidateMatchKind::{Abbreviation, FullSpelling, PrefixCompletion};
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("先", ["xian"], 100),
                DictionaryEntry::from_syllables("西安", ["xi", "an"], 100),
                DictionaryEntry::from_syllables("同文", ["xian"], 1_000),
                DictionaryEntry::from_syllables("同文", ["xi", "an"], 1),
                DictionaryEntry::from_literal_code("快捷", "xian", 100),
            ]);
            for (input, expected) in [
                ("x", [Abbreviation, PrefixCompletion, Abbreviation, PrefixCompletion]),
                ("xan", [PrefixCompletion, Abbreviation, Abbreviation, PrefixCompletion]),
                ("x'an", [PrefixCompletion, Abbreviation, Abbreviation, PrefixCompletion]),
                ("xian", [FullSpelling, FullSpelling, FullSpelling, FullSpelling]),
                ("xi'an", [FullSpelling, FullSpelling, FullSpelling, FullSpelling]),
                ("xia", [PrefixCompletion, Abbreviation, Abbreviation, PrefixCompletion]),
            ] {
                let analysis = SegmentationAnalysis::new(&dictionary, input, 0);
                let kinds = analysis.dictionary_match_kinds("xian", dictionary.lookup("xian", usize::MAX));
                for (text, kind) in ["先", "西安", "同文", "快捷"].into_iter().zip(expected) {
                    assert_eq!(kinds[text], kind, "{input}/{text}");
                }
            }
        }

        #[test]
        fn candidate_match_kind_separates_full_abbreviation_completion_and_selection() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("西安", ["xi", "an"], 100),
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 90),
                DictionaryEntry::from_syllables("你", ["ni"], 80),
            ]);

            let full_analysis = SegmentationAnalysis::new(&dictionary, "xi'an", 0);
            let full_candidates = beam_candidates_with_analysis(
                &dictionary,
                &full_analysis,
                BeamSearchSettings::new(32, 8),
                None,
                &[],
                None,
                None,
            )
            .unwrap();
            let full = full_candidates
                .iter()
                .find(|candidate| candidate.candidate.text == "西安")
                .expect("apostrophe-separated full spelling should be found");
            assert_eq!(
                full_analysis.candidate_match_kind(
                    &dictionary,
                    &full.candidate,
                    Some(&full.token_path),
                ),
                CandidateMatchKind::FullSpelling
            );

            let abbreviation_analysis = SegmentationAnalysis::new(&dictionary, "nh", 0);
            let direct = abbreviation_candidates(
                &dictionary,
                "nh",
                &EngineParameters::default(),
                &SpellingRules::default(),
                8,
                |_| {},
                None,
            )
            .unwrap()
                .into_iter()
                .find(|candidate| candidate.text == "你好")
                .expect("legal initials should recall the complete entry");
            assert_eq!(direct.code, "nihao");
            assert_eq!(
                abbreviation_analysis.candidate_match_kind(&dictionary, &direct, None),
                CandidateMatchKind::Abbreviation
            );

            let separated_abbreviation_analysis = SegmentationAnalysis::new(&dictionary, "ni'h", 0);
            let separated_candidates = beam_candidates_with_analysis(
                &dictionary,
                &separated_abbreviation_analysis,
                BeamSearchSettings::new(32, 8),
                None,
                &[],
                None,
                None,
            )
            .unwrap();
            let separated = separated_candidates
                .iter()
                .find(|candidate| candidate.candidate.text == "你好")
                .expect("an apostrophe may separate a full syllable from an initial");
            assert_eq!(
                separated_abbreviation_analysis.candidate_match_kind(
                    &dictionary,
                    &separated.candidate,
                    Some(&separated.token_path),
                ),
                CandidateMatchKind::Abbreviation
            );

            let completion_analysis = SegmentationAnalysis::new(&dictionary, "niha", 0);
            let completion_candidates = beam_candidates_with_analysis(
                &dictionary,
                &completion_analysis,
                BeamSearchSettings::new(32, 8),
                None,
                &[],
                None,
                None,
            )
            .unwrap();
            let completion = completion_candidates
                .iter()
                .find(|candidate| candidate.candidate.text == "你好")
                .expect("a strict prefix of the final syllable should complete the word");
            assert_eq!(
                completion_analysis.candidate_match_kind(
                    &dictionary,
                    &completion.candidate,
                    Some(&completion.token_path),
                ),
                CandidateMatchKind::PrefixCompletion
            );

            let selection_analysis = SegmentationAnalysis::new(&dictionary, "nihaox", 0);
            let selection = prefix_unit_candidates_with_ranking(
                &dictionary,
                &selection_analysis,
                8,
                |_| {},
                None,
            )
            .unwrap()
            .into_iter()
            .find(|candidate| candidate.text == "你好")
            .expect("the leading complete word should remain selectable");
            assert!(usize::from(selection.consumed_code_len) < "nihaox".len());
            assert_eq!(
                selection_analysis.candidate_match_kind(&dictionary, &selection, None),
                CandidateMatchKind::PartialSelection
            );
        }

        #[test]
        fn unfinished_code_uses_bounded_prefix_recall_and_partial_segment() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("书", ["shu"], 10),
                DictionaryEntry::from_syllables("数", ["shua"], 1_000),
            ]);
            let candidates = prefix_candidates(
                &dictionary,
                "sh",
                &EngineParameters::default(),
                16,
                |_| {},
                None,
                None,
            )
            .unwrap();
            assert_eq!(candidates[0].text, "数");
            assert!(crate::SegmentationAnalysis::new(&dictionary, "sh", 0)
                .edges
                .iter()
                .any(|edge| { edge.kind == SegmentKind::Partial && edge.start == 0 && edge.end == 2 }));
            let partial_dictionary = MemoryDictionary::new([DictionaryEntry::from_syllables(
                "中国",
                ["zhong", "guo"],
                9_000,
            )]);
            assert_eq!(
                best_segments_with_analysis_settings(
                    &crate::SegmentationAnalysis::new(&partial_dictionary, "zhonggu", 0),
                    RankingParameters::DEFAULT.boundary_penalty_units,
                    None
                )
                .map(Option::unwrap)
                .unwrap()[0]
                    .kind,
                SegmentKind::Partial
            );
        }

        #[test]
        fn recall_prefers_common_words_over_longer_untyped_text() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("中国", ["zhong", "guo"], 10_000),
                DictionaryEntry::from_syllables("资格", ["zi", "ge"], 6_000),
                DictionaryEntry::from_syllables(
                    "中高风险地区人员",
                    ["zhong", "gao", "feng", "xian", "di", "qu", "ren", "yuan"],
                    2_000,
                ),
                DictionaryEntry::from_literal_code("直挂云帆济沧海", "zgyfjch", 1_000),
            ]);
            let parameters = EngineParameters::default();
            let rules = SpellingRules::default();
            assert_eq!(
                abbreviation_candidates(&dictionary, "zg", &parameters, &rules, 16, |_| {}, None)
                    .unwrap()[0]
                    .text,
                "中国"
            );
            assert_eq!(
                prefix_candidates(&dictionary, "zhongg", &parameters, 16, |_| {}, None, None)
                    .unwrap()[0]
                    .text,
                "中国"
            );
        }

        #[test]
        fn edge_limit_preserves_a_complete_path_at_maximum_input_length() {
            let mut entries = (1..=8)
                .map(|length| {
                    DictionaryEntry::from_literal_code("啊".repeat(length), "a".repeat(length), 100)
                })
                .collect::<Vec<_>>();
            entries.push(DictionaryEntry::from_literal_code("吧", "ba", 100));
            let dictionary = MemoryDictionary::new(entries);
            let code = format!("{}ba", "a".repeat(62));
            let edges = crate::SegmentationAnalysis::new(&dictionary, &code, 0).edges;
            assert!(edges.len() <= DecoderParameters::DEFAULT.max_segment_edges);
            assert!(edges.iter().any(|edge| edge.code == "ba" && edge.end == 64));
            assert_eq!(
                decode_candidates(&dictionary, &code, BeamSearchSettings::new(64, 3))[0].text,
                format!("{}吧", "啊".repeat(62))
            );
        }

        #[test]
        fn mixed_tail_word_survives_budget_pressure_from_high_scoring_dead_edges() {
            let input = "xianhjt";
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("西", ["xi"], 100),
                DictionaryEntry::from_syllables("安", ["an"], 100),
                DictionaryEntry::from_syllables("好今天", ["hao", "jin", "tian"], 10),
                DictionaryEntry::from_syllables("虾", ["xia"], 1_000_000),
            ]);
            let mut edges = vec![
                crate::analysis::SegmentEdge {
                key_id: None,
                    start: 0,
                    end: 2,
                    code: "xi".to_owned(),
                    reading: Some(vec!["xi".to_owned()]),
                    kind: SegmentKind::Exact,
                    penalty_q16: 0,
                    correction_edits: 0,
                    correction_syllables: 0,
                },
                crate::analysis::SegmentEdge {
                key_id: None,
                    start: 2,
                    end: 4,
                    code: "an".to_owned(),
                    reading: Some(vec!["an".to_owned()]),
                    kind: SegmentKind::Exact,
                    penalty_q16: 0,
                    correction_edits: 0,
                    correction_syllables: 0,
                },
                crate::analysis::SegmentEdge {
                key_id: None,
                    start: 4,
                    end: 7,
                    code: "haojintian".to_owned(),
                    reading: Some(vec!["hao".to_owned(), "jin".to_owned(), "tian".to_owned()]),
                    kind: SegmentKind::Exact,
                    penalty_q16: 3 * RankingParameters::DEFAULT.spelling_abbreviation_penalty_q16,
                    correction_edits: 0,
                    correction_syllables: 0,
                },
            ];
            for index in 0..20 {
                let (end, code, reading, penalty) = if index % 2 == 0 {
                    (
                        1,
                        "xi",
                        vec!["xi".to_owned()],
                        RankingParameters::DEFAULT.spelling_abbreviation_penalty_q16,
                    )
                } else {
                    (3, "xia", vec!["xia".to_owned()], 0)
                };
                edges.push(crate::analysis::SegmentEdge {
                key_id: None,
                    start: 0,
                    end,
                    code: code.to_owned(),
                    reading: Some(reading),
                    kind: SegmentKind::Exact,
                    penalty_q16: penalty,
                    correction_edits: 0,
                    correction_syllables: 0,
                });
            }

            let parameters = EngineParameters::default();
            assert_eq!(input.len(), 7);
            let retained =
                prune_mixed_segment_edges(&dictionary, edges, input.len(), 3, &parameters, None)
                    .expect("a live mixed path should be pruned deterministically");
            assert_eq!(retained.len(), 3);
            assert!(retained.iter().any(|edge| {
                edge.start == 4
                    && edge.end == 7
                    && edge.code == "haojintian"
                    && edge.penalty_q16
                        == 3 * RankingParameters::DEFAULT.spelling_abbreviation_penalty_q16
            }));
            assert!(retained
                .iter()
                .any(|edge| edge.code == "xi" && edge.start == 0));
            assert!(retained
                .iter()
                .any(|edge| edge.code == "an" && edge.start == 2));
            assert!(
                decode_candidates(&dictionary, input, BeamSearchSettings::new(64, 8))
                    .iter()
                    .any(|candidate| candidate.text == "西安好今天")
            );

            let cancelled = AtomicBool::new(true);
            assert!(prune_mixed_segment_edges(
                &dictionary,
                retained,
                input.len(),
                3,
                &parameters,
                Some(&cancelled),
            )
            .is_none());
        }

        #[test]
        fn full_spelling_path_is_protected_with_many_competing_edges() {
            let dictionary = MemoryDictionary::new((1..=64).map(|length| {
                DictionaryEntry::from_syllables(
                    "啊".repeat(length),
                    vec!["a"; length],
                    100 + length as i32,
                )
            }));
            let code = "a".repeat(64);
            let edges = crate::SegmentationAnalysis::new(&dictionary, &code, 0).edges;

            assert_eq!(edges.len(), DecoderParameters::DEFAULT.max_segment_edges);
            let mut reachable = vec![false; code.len() + 1];
            reachable[0] = true;
            for start in 0..code.len() {
                if reachable[start] {
                    for edge in edges.iter().filter(|edge| {
                        edge.kind == SegmentKind::Exact && edge.penalty_q16 == 0 && edge.start == start
                    }) {
                        reachable[edge.end] = true;
                    }
                }
            }
            assert!(
                reachable[code.len()],
                "a complete zero-cost spelling path was pruned"
            );
            assert!(
                decode_candidates(&dictionary, &code, BeamSearchSettings::new(64, 8))
                    .iter()
                    .any(|candidate| candidate.text == "啊".repeat(64))
            );
        }

        #[test]
        fn edge_budget_preserves_zero_penalty_path_over_longer_abbreviation_route() {
            let mut parameters = EngineParameters::default();
            parameters.decoder.max_segment_edges = 6;
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("希", ["xi"], 100),
                DictionaryEntry::from_syllables("安", ["an"], 100),
                DictionaryEntry::from_syllables("你", ["ni"], 100),
                DictionaryEntry::from_literal_code("侠", "xia", 100),
            ]);
            let analysis = SegmentationAnalysis::new_incremental(
                &dictionary,
                "xian",
                0,
                None,
                Arc::new(parameters),
            );

            let segments = best_segments_with_analysis_settings(&analysis, 0, None)
                .unwrap()
                .unwrap();
            assert_eq!(
                segments
                    .iter()
                    .map(|segment| segment.code.as_str())
                    .collect::<Vec<_>>(),
                vec!["xi", "an"]
            );
            assert!(
                beam_candidates_with_analysis(
                    &dictionary,
                    &analysis,
                    BeamSearchSettings::new(32, 32),
                    None,
                    &[],
                    None,
                    None,
                )
                .unwrap()
                .iter()
                .any(|decoded| decoded.candidate.text == "希安")
            );
        }

        #[test]
        fn small_edge_budget_keeps_full_spelling_and_raw_coverage() {
            let mut parameters = EngineParameters::default();
            parameters.decoder.max_segment_edges = 8;
            let dictionary = MemoryDictionary::new([DictionaryEntry::from_syllables("啊", ["a"], 100)]);
            let code = "a".repeat(12);
            let analysis = SegmentationAnalysis::new_incremental(
                &dictionary,
                &code,
                0,
                None,
                Arc::new(parameters),
            );

            let segments = best_segments_with_analysis_settings(&analysis, 0, None)
                .unwrap()
                .unwrap();
            assert_eq!(segments.len(), 12);
            assert!(
                beam_candidates_with_analysis(
                    &dictionary,
                    &analysis,
                    BeamSearchSettings::new(32, 32),
                    None,
                    &[],
                    None,
                    None,
                )
                .unwrap()
                .iter()
                .any(|decoded| decoded.candidate.text == "啊".repeat(12))
            );
        }

        #[test]
        fn small_edge_budget_keeps_mixed_completion_and_raw_coverage() {
            let mut parameters = EngineParameters::default();
            parameters.decoder.max_segment_edges = 2;
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你", ["ni"], 100),
                DictionaryEntry::from_syllables("好", ["hao"], 100),
            ]);
            let analysis = SegmentationAnalysis::new_incremental(
                &dictionary,
                "nh",
                0,
                None,
                Arc::new(parameters),
            );

            assert!(analysis
                .edges
                .iter()
                .any(|edge| edge.kind == SegmentKind::Raw && edge.start == 1));
            assert!(
                beam_candidates_with_analysis(
                    &dictionary,
                    &analysis,
                    BeamSearchSettings::new(32, 32),
                    None,
                    &[],
                    None,
                    None,
                )
                .unwrap()
                .iter()
                .any(|decoded| decoded.candidate.text == "你好")
            );
        }

        #[test]
        fn tiny_edge_budget_keeps_raw_input_coverage() {
            let mut parameters = EngineParameters::default();
            parameters.decoder.max_segment_edges = 1;
            let dictionary = MemoryDictionary::new(std::iter::empty::<DictionaryEntry>());
            let analysis = SegmentationAnalysis::new_incremental(
                &dictionary,
                "xyz",
                0,
                None,
                Arc::new(parameters),
            );

            let segments = best_segments_with_analysis_settings(&analysis, 0, None)
                .unwrap()
                .unwrap();
            assert_eq!(
                segments
                    .iter()
                    .map(|segment| segment.code.as_str())
                    .collect::<Vec<_>>(),
                vec!["x", "y", "z"]
            );
        }

        #[test]
        fn exact_edges_survive_a_dead_input_tail() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_literal_code("甲", "abc", 10),
                DictionaryEntry::from_literal_code("乙", "uvwxyz", 9),
            ]);
            let edges = crate::SegmentationAnalysis::new(&dictionary, "abcxyz", 0).edges;
            assert!(edges
                .iter()
                .any(|edge| { edge.kind == SegmentKind::Exact && edge.start == 0 && edge.end == 3 }));
            assert!(edges
                .iter()
                .any(|edge| { edge.kind == SegmentKind::Raw && edge.start == 3 && edge.end == 4 }));
        }

        #[test]
        fn leading_prefix_candidates_pool_mixed_text_and_report_consumed_input_scalars() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("我们", ["wo", "men"], 100_000),
                DictionaryEntry::from_syllables("我", ["wo"], 1_000),
                DictionaryEntry::from_literal_code("我", "wo", 900),
                DictionaryEntry::from_syllables("目标", ["wo", "men"], 1),
            ]);
            let candidates = prefix_unit_candidates_with_ranking(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "womenni", 0),
                8,
                |_| {},
                None,
            )
            .unwrap();
            let choices = candidates
                .iter()
                .map(|candidate| (candidate.text.as_str(), candidate.consumed_code_len))
                .collect::<HashSet<_>>();
            assert_eq!(choices.len(), candidates.len());
            assert!(candidates
                .iter()
                .any(|candidate| candidate.text.chars().count() == 1));
            assert!(candidates
                .iter()
                .any(|candidate| candidate.text.chars().count() > 1));
            assert!(candidates
                .iter()
                .any(|candidate| { candidate.text == "我们" && candidate.consumed_code_len == 5 }));
            assert!(candidates
                .iter()
                .any(|candidate| candidate.text == "我们" && candidate.consumed_code_len < 5));
            assert!(candidates
                .windows(2)
                .all(|pair| pair[0].score_q16 >= pair[1].score_q16));

            let full_input = prefix_unit_candidates_with_ranking(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "women", 0),
                8,
                |_| {},
                None,
            )
            .unwrap();
            assert!(full_input
                .iter()
                .all(|candidate| candidate.consumed_code_len < 5));
            assert!(full_input
                .iter()
                .any(|candidate| candidate.text == "我" && candidate.consumed_code_len == 2));
        }

        #[test]
        fn exact_lookup_returns_full_span_single_character_text() {
            let dictionary =
                MemoryDictionary::new([DictionaryEntry::from_syllables("你", ["ni"], 100)]);
            let candidates = crate::exact_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "ni", 0),
                8,
                |_| {},
                None,
            )
            .unwrap();
            assert_eq!(candidates.len(), 1);
            assert_eq!(candidates[0].text, "你");
            assert_eq!(candidates[0].consumed_code_len, 2);
        }

        #[test]
        fn exact_lookup_pools_mixed_text_deduplicates_and_caps_in_rank_order() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("我", ["wo"], 1_000),
                DictionaryEntry::from_literal_code("我", "wo", 400),
                DictionaryEntry::from_syllables("我们", ["wo"], 500),
                DictionaryEntry::from_syllables("大家", ["wo"], 10),
            ]);

            let candidates = crate::exact_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "wo", 0),
                2,
                |_| {},
                None,
            )
            .unwrap();
            assert_eq!(
                candidates
                    .iter()
                    .map(|candidate| candidate.text.as_str())
                    .collect::<Vec<_>>(),
                ["我", "我们", "大家"]
            );
            assert!(candidates
                .windows(2)
                .all(|pair| pair[0].score_q16 >= pair[1].score_q16));
            assert_eq!(
                candidates
                    .iter()
                    .map(|candidate| candidate.id)
                    .collect::<Vec<_>>(),
                [1, 2, 3]
            );
        }

        #[test]
        fn exact_lookup_keeps_candidate_32_and_drops_candidate_33() {
            let mut entries = (0..32)
                .map(|index| {
                    DictionaryEntry::from_syllables(
                        format!("高分词{index}"),
                        ["wo"],
                        1_000 - index * 10,
                    )
                })
                .collect::<Vec<_>>();
            entries.push(DictionaryEntry::from_syllables("第33项", ["wo"], 1));
            let dictionary = MemoryDictionary::new(entries);

            let candidates = crate::exact_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "wo", 0),
                usize::MAX,
                |_| {},
                None,
            )
            .unwrap();

            assert_eq!(candidates.len(), DecoderParameters::DEFAULT.max_word_candidates);
            assert!(candidates.iter().any(|candidate| candidate.text == "高分词31"));
            assert!(!candidates.iter().any(|candidate| candidate.text == "第33项"));
        }

        #[test]
        fn exact_lookup_keeps_all_single_characters_outside_the_word_budget() {
            let mut entries = (0..80)
                .map(|index| {
                    DictionaryEntry::from_syllables(
                        char::from_u32(0x4e00 + index).unwrap().to_string(),
                        ["wo"],
                        1_000 - index as i32,
                    )
                })
                .collect::<Vec<_>>();
            entries.extend((0..40).map(|index| {
                DictionaryEntry::from_syllables(format!("词语{index}"), ["wo"], 900 - index)
            }));
            let dictionary = MemoryDictionary::new(entries);

            let candidates = crate::exact_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "wo", 0),
                64,
                |_| {},
                None,
            )
            .unwrap();

            assert_eq!(
                candidates
                    .iter()
                    .filter(|candidate| candidate.text.chars().count() == 1)
                    .count(),
                80
            );
            assert_eq!(
                candidates
                    .iter()
                    .filter(|candidate| candidate.text.chars().count() > 1)
                    .count(),
                DecoderParameters::DEFAULT.max_word_candidates
            );
        }

        #[test]
        fn initial_prefix_recall_keeps_more_than_64_matching_single_characters() {
            let codes = ["wa", "wai", "wan", "wang", "wei"];
            let entries = codes.into_iter().enumerate().flat_map(|(code_index, code)| {
                (0u32..16).map(move |index| {
                    DictionaryEntry::from_syllables(
                        char::from_u32(0x4e00 + index + 16 * code_index as u32)
                            .unwrap()
                            .to_string(),
                        [code],
                        1_000 - index as i32,
                    )
                })
            });
            let dictionary = MemoryDictionary::new(entries);
            let parameters = EngineParameters::default();
            let rules = SpellingRules::default();
            let candidates =
                prefix_candidates(&dictionary, "w", &parameters, 16, |_| {}, None, None).unwrap();
            let abbreviated =
                abbreviation_candidates(&dictionary, "w", &parameters, &rules, 16, |_| {}, None)
                    .unwrap();

            assert!(candidates.len() > 64);
            assert!(abbreviated.len() > 64);
            assert!(candidates
                .iter()
                .all(|candidate| candidate.text.chars().count() == 1));
        }

        #[test]
        fn beam_composes_complete_multi_entry_paths_with_stable_ties() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("词", ["ci"], 10),
                DictionaryEntry::from_syllables("界", ["jie"], 20),
                DictionaryEntry::from_syllables("借", ["jie"], 5),
            ]);
            let candidates =
                decode_candidates(&dictionary, "cijie", BeamSearchSettings::new(8, 8));
            assert_eq!(candidates[0].text, "词界");
            assert!(candidates[0].score_q16 < i32::MAX);
            assert!(candidates[0].score_q16 > i32::MIN);
            assert_eq!(candidates[0].code, "cijie");
            assert_eq!(
                decode_candidates(&dictionary, "cij", BeamSearchSettings::new(8, 8))[0].text,
                "词界"
            );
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
            let full = decode_candidates(
                &dictionary,
                "wojintianxiangqubeijing",
                BeamSearchSettings::new(64, 8),
            );
            assert_eq!(
                full.first().map(|candidate| candidate.text.as_str()),
                Some("我今天想去北京")
            );

            let abbreviation_dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 9_500),
                DictionaryEntry::from_syllables("世界", ["shi", "jie"], 9_500),
            ]);
            for input in ["nhsj", "nihaoshij"] {
                assert!(
                    decode_candidates(
                        &abbreviation_dictionary,
                        input,
                        BeamSearchSettings::new(64, 8)
                    )
                    .iter()
                    .any(|candidate| candidate.text == "你好世界"),
                    "{input}"
                );
            }
        }

        #[test]
        fn dictionary_weights_keep_adjacent_source_ranks_distinct() {
            assert!(crate::weights::DictionaryWeightScale::default().score_q16(6_969) > crate::weights::DictionaryWeightScale::default().score_q16(6_965));
            assert!(crate::weights::DictionaryWeightScale::default().score_q16(6_965) > crate::weights::DictionaryWeightScale::default().score_q16(6_962));
        }

        #[test]
        fn long_sentence_prefers_semantic_phrase_path_over_single_character_frequency() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 9_000),
                DictionaryEntry::from_syllables("今天是", ["jin", "tian", "shi"], 9_500),
                DictionaryEntry::from_syllables("是", ["shi"], 7_000),
                DictionaryEntry::from_syllables("你", ["ni"], 8_000),
                DictionaryEntry::from_syllables("你的", ["ni", "de"], 9_000),
                DictionaryEntry::from_syllables("的", ["de"], 7_000),
                DictionaryEntry::from_syllables("进", ["jin"], 10_000),
                DictionaryEntry::from_syllables("天", ["tian"], 1_000),
            ]);
            let candidates = decode_candidates(
                &dictionary,
                "jintianshinide",
                BeamSearchSettings::new(64, 8),
            );
            assert_eq!(candidates[0].text, "今天是你的");
        }

        #[test]
        fn best_segments_prefers_exact_edges_and_keeps_raw_tail() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("词", ["ci"], 10),
                DictionaryEntry::from_syllables("界", ["jie"], 10),
            ]);
            let segments = best_segments_with_analysis_settings(
                &crate::SegmentationAnalysis::new(&dictionary, "cijiex", 0),
                RankingParameters::DEFAULT.boundary_penalty_units,
                None,
            )
            .map(Option::unwrap)
            .unwrap();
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
        fn incremental_analysis_and_decoding_match_cold_paths() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("书", ["shu"], 100),
                DictionaryEntry::from_syllables("输", ["shu"], 90),
                DictionaryEntry::from_syllables("入", ["ru"], 80),
                DictionaryEntry::from_syllables("法", ["fa"], 70),
                DictionaryEntry::from_syllables("时", ["shi"], 60),
                DictionaryEntry::from_syllables("输入", ["shu", "ru"], 110),
                DictionaryEntry::from_syllables("输入法", ["shu", "ru", "fa"], 130),
            ]);
            let context = PairContextScore(32_000);
            let mut previous = None;
            for code in ["shurufa", "shurufashi", "shurufash", "shurufaxh"] {
                let incremental = SegmentationAnalysis::new_incremental(
                    &dictionary,
                    code,
                    1,
                    previous.as_ref(),
                    Arc::default(),
                );
                let cold = SegmentationAnalysis::new(&dictionary, code, 1);
                assert_eq!(incremental, cold, "{code}");
                let decode = |analysis: &SegmentationAnalysis| {
                    beam_candidates_with_analysis(
                        &dictionary,
                        analysis,
                        BeamSearchSettings::new(64, 16),
                        None,
                        &[],
                        Some(&context),
                        None,
                    )
                    .unwrap()
                };
                assert_eq!(decode(&incremental), decode(&cold), "{code}");
                previous = Some(incremental);
            }
        }

        #[test]
        fn prune_paths_keeps_the_best_text_per_context_within_width_and_quota() {
            let paths = (0..6)
                .map(|index| {
                    let text = if index < 3 {
                        "同文".to_owned()
                    } else {
                        format!("异文{index}")
                    };
                    let mut path = PartialPath::root(&[], &mut |_| 0);
                    path.shared = SharedPathNode::extend(
                        &path.shared,
                        Arc::from(text.as_str()),
                        None,
                    );
                    Arc::get_mut(&mut path.shared).unwrap().text_hash = 0;
                    path.previous_word = Arc::from("前");
                    path.last_word = Arc::from("尾");
                    path.score_q16 = index * 10;
                    path
                })
                .collect::<Vec<_>>();
            let prune = |quota: usize, width: usize| {
                let mut selected = paths.clone();
                prune_paths(
                    &mut selected,
                    width,
                    quota,
                    &mut PruneScratch::default(),
                );
                selected
                    .iter()
                    .map(|path| (path.shared.full_text().to_owned(), path.score_q16))
                    .collect::<Vec<_>>()
            };

            assert_eq!(
                prune(0, 16),
                vec![("异文5".to_owned(), 50)],
                "a zero quota still keeps one path per context"
            );
            assert_eq!(
                prune(2, 16),
                vec![("异文5".to_owned(), 50), ("异文4".to_owned(), 40)]
            );
            assert_eq!(prune(8, 2).len(), 2, "the width caps the surviving paths");
            assert_eq!(
                prune(8, 16),
                vec![
                    ("异文5".to_owned(), 50),
                    ("异文4".to_owned(), 40),
                    ("异文3".to_owned(), 30),
                    ("同文".to_owned(), 20),
                ],
                "equal text in one context keeps only its highest score"
            );
        }

        #[test]
        fn deferred_pruning_matches_eager_batches_below_width_and_across_thresholds() {
            fn prune_in_batches(
                paths: &[PartialPath],
                batch_sizes: &[usize],
                beam_width: usize,
                paths_per_context: usize,
                threshold: usize,
                flush_each_batch: bool,
                use_score_floor: bool,
            ) -> Vec<PartialPath> {
                let mut selected = Vec::new();
                let mut scratch = PruneScratch::default();
                let mut offset = 0;
                let mut pending_prune = false;
                let mut score_floor = None;

                for &batch_size in batch_sizes {
                    if offset == paths.len() {
                        break;
                    }
                    let end = offset.saturating_add(batch_size).min(paths.len());
                    for path in &paths[offset..end] {
                        if score_floor.is_some_and(|floor| path.score_q16 < floor) {
                            continue;
                        }
                        selected.push(path.clone());
                        pending_prune = selected.len() < threshold;
                        if !pending_prune {
                            prune_paths(
                                &mut selected,
                                beam_width,
                                paths_per_context,
                                &mut scratch,
                            );
                            if use_score_floor && selected.len() == beam_width {
                                score_floor = selected.last().map(|path| path.score_q16);
                            }
                        }
                    }
                    if flush_each_batch && pending_prune && offset < end {
                        prune_paths(
                            &mut selected,
                            beam_width,
                            paths_per_context,
                            &mut scratch,
                        );
                        pending_prune = false;
                    }
                    offset = end;
                }

                if offset < paths.len() {
                    selected.extend(paths[offset..].iter().cloned());
                    pending_prune = true;
                }
                if pending_prune {
                    prune_paths(
                        &mut selected,
                        beam_width,
                        paths_per_context,
                        &mut scratch,
                    );
                }
                selected
            }

            let make_path =
                |text: String, score: i32, context: (usize, usize, u8), edge_count: u16, tag: String| {
                    let mut path = PartialPath::root(&[], &mut |_| 0);
                    path.shared = SharedPathNode::extend(
                        &path.shared,
                        Arc::from(text.as_str()),
                        Some(SharedLearningToken {
                            code: Arc::from(tag.as_str()),
                            reading: Arc::from([tag]),
                        }),
                    );
                    path.score_q16 = score;
                    path.edge_count = edge_count;
                    path.previous_word_id = context.0;
                    path.last_word_id = context.1;
                    path.correction_edits = context.2;
                    path.previous_word = Arc::from(format!("前{}", context.0));
                    path.last_word = Arc::from(format!("尾{}", context.1));
                    path
                };

            let beam_width = 2_usize;
            let paths_per_context = 5_usize;
            let threshold = beam_width.saturating_mul(2).max(32);
            for additional_paths in [24, 72] {
                let mut paths = vec![
                    make_path("并列".to_owned(), 100_000, (1, 2, 0), 1, "first".to_owned()),
                    make_path("并列".to_owned(), 100_000, (1, 2, 0), 1, "second".to_owned()),
                    make_path("首选".to_owned(), 90_000, (1, 2, 0), 1, "third".to_owned()),
                ];
                paths.extend((0..additional_paths).map(|index| {
                    let text = if index % 4 == 0 {
                        format!("重复{}", index % 3)
                    } else {
                        format!("词{}", index % 17)
                    };
                    let score = [80_000, 75_000, 60_000, 40_000, 20_000][index % 5];
                    let context = (index % 3, (index / 2) % 4, (index % 3) as u8);
                    make_path(
                        text,
                        score,
                        context,
                        (index % 4 + 1) as u16,
                        format!("token{index}"),
                    )
                }));
                paths.push(make_path(
                    "同分后来".to_owned(),
                    90_000,
                    (2, 3, 0),
                    3,
                    "late-tie".to_owned(),
                ));

                let batches = [3, 40, usize::MAX];
                let eager = prune_in_batches(
                    &paths,
                    &batches,
                    beam_width,
                    paths_per_context,
                    threshold,
                    true,
                    false,
                );
                for use_score_floor in [false, true] {
                    let deferred = prune_in_batches(
                        &paths,
                        &batches,
                        beam_width,
                        paths_per_context,
                        threshold,
                        false,
                        use_score_floor,
                    );
                    assert_eq!(eager.len(), deferred.len());
                    for (index, (expected, actual)) in eager.iter().zip(&deferred).enumerate() {
                        assert!(
                            Arc::ptr_eq(&expected.shared, &actual.shared),
                            "retained path differs at index {index} with {additional_paths} extra rows"
                        );
                    }
                }
                assert!(Arc::ptr_eq(&eager[0].shared, &paths[0].shared));
            }
        }

        #[test]
        fn prune_preserves_low_scoring_path_with_correction_budget_left() {
            let decode = |with_mi: bool, edits: u8| {
                let mut rows = vec![
                    DictionaryEntry::from_syllables("甲", ["ni"], 1),
                    DictionaryEntry::from_syllables("乙", ["shi"], 1_000_000),
                ];
                if with_mi {
                    rows.push(DictionaryEntry::from_syllables("甲", ["mi"], 1_000));
                }
                let dictionary = MemoryDictionary::new(rows);
                let analysis = SegmentationAnalysis::new(&dictionary, "nisji", edits);
                beam_candidates_with_analysis(
                    &dictionary,
                    &analysis,
                    BeamSearchSettings::new(64, 8),
                    None,
                    &[],
                    None,
                    None,
                )
                .unwrap()
                .into_iter()
                .any(|decoded| decoded.candidate.text == "甲乙")
            };
            assert!(decode(false, 1));
            assert!(decode(true, 1));
            assert!(decode(true, 2));
        }

        #[test]
        fn user_bucket_scores_reuse_declared_history_and_obey_the_position_bound() {
            use std::sync::atomic::{AtomicUsize, Ordering};
            struct Scorer(AtomicUsize);
            impl ContextScoreSnapshot for Scorer {
                fn score_q16(&self, previous: &str, _next: &str) -> i32 {
                    self.0.fetch_add(1, Ordering::Relaxed);
                    previous.chars().count() as i32 * 1_000
                }
                fn context_history_window(&self, _history: &[String]) -> Option<usize> {
                    Some(1)
                }
            }
            let scorer = Scorer(AtomicUsize::new(0));
            let scoring = BeamScoringContext {
                octagram: None,
                initial_context: &[],
                user_context: Some(&scorer),
            };
            let settings = BeamModelSettings::default_test();
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("甲", ["ni"], 100),
                DictionaryEntry::from_syllables("乙", ["ni"], 50),
            ]);
            let rows = dictionary.entries().collect::<Vec<_>>();
            let metadata = rows
                .iter()
                .map(|&row| {
                    Arc::new(PreparedEntryMetadata::new(
                        BeamEntry::Image(row),
                        &settings,
                        None,
                    ))
                })
                .collect::<Vec<_>>();
            let edge = BeamEdge {
                edge: crate::analysis::SegmentEdge {
                    key_id: None,
                    start: 0,
                    end: 2,
                    code: "ni".into(),
                    reading: None,
                    kind: SegmentKind::Exact,
                    penalty_q16: 0,
                    correction_edits: 0,
                    correction_syllables: 0,
                },
                learned_bucket: None,
                shared_code: Arc::from("ni"),
            };
            let dictionary_entries: Arc<[PreparedBeamEntry<'_>]> = rows
                .iter()
                .zip(&metadata)
                .map(|(&entry, metadata)| PreparedBeamEntry {
                    entry,
                    metadata: Arc::clone(metadata),
                })
                .collect::<Vec<_>>()
                .into();
            let edge_view = BeamEdgeView {
                beam_edge: &edge,
                dictionary_entries: &dictionary_entries,
                learned_metadata: &[],
            };
            let path = |prefix: &str, last: &str| {
                let path = PartialPath::root(&[], &mut |_| 0);
                path.shared
                    .history_cache
                    .set(HistorySnapshot::new(vec![prefix.into(), last.into()]))
                    .expect("new history");
                path
            };
            let first_path = path("第一段", "尾");
            let same_path = path("另一段", "尾");
            let different_path = path("另一段", "尾词");
            let mut cache = BeamScoreCache::default();
            let mut buckets = BeamRankCache::default();
            let first = buckets
                .user_bucket_scores(&scoring, &first_path, edge_view, &settings, &mut cache, None)
                .unwrap()
                .unwrap();
            let same = buckets
                .user_bucket_scores(&scoring, &same_path, edge_view, &settings, &mut cache, None)
                .unwrap()
                .unwrap();
            assert!(Arc::ptr_eq(&first, &same));
            assert_eq!(scorer.0.load(Ordering::Relaxed), rows.len());
            buckets.user_bucket_rows = settings.parameters.cache.max_user_bucket_rows;
            assert!(buckets
                .user_bucket_scores(
                    &scoring,
                    &different_path,
                    edge_view,
                    &settings,
                    &mut cache,
                    None
                )
                .unwrap()
                .is_none());
            assert!(Arc::ptr_eq(
                &first,
                &buckets
                    .user_bucket_scores(&scoring, &same_path, edge_view, &settings, &mut cache, None)
                    .unwrap()
                    .unwrap()
            ));
            buckets.begin_position();
            assert_eq!(buckets.user_bucket_rows, 0);
            let different = buckets
                .user_bucket_scores(
                    &scoring,
                    &different_path,
                    edge_view,
                    &settings,
                    &mut cache,
                    None,
                )
                .unwrap()
                .unwrap();
            assert!(different
                .iter()
                .zip(first.iter())
                .all(|(different, first)| different > first));
            assert_eq!(scorer.0.load(Ordering::Relaxed), rows.len() * 2);
        }

        #[test]
        fn prepared_text_groups_match_row_order_deduplication_at_saturation_limits() {
            let rows = (0..96)
                .map(|index| learned_word(&format!("词{}", index % 39), "shi", &["shi"]))
                .collect::<Vec<_>>();
            let settings = BeamModelSettings::default_test();
            let metadata = rows
                .iter()
                .map(|entry| {
                    PreparedEntryMetadata::new(BeamEntry::Learned(entry), &settings, None)
                })
                .collect::<Vec<_>>();
            let parts = rows
                .iter()
                .zip(&metadata)
                .enumerate()
                .map(
                    |(index, (entry, metadata))| RelativeScoredBeamEntry {
                        entry: BeamEntry::Learned(entry),
                        metadata,
                        parts: EntryScoreParts {
                            base: (index as i32 % 23) * 100 - 1_100,
                            user: index as i32 % 7 * 90,
                            octagram: -(index as i32 % 5 * 60),
                            boundary_penalty: 40,
                            edge_penalty: 60,
                        },
                    },
                )
                .collect::<Vec<_>>();
            let mut indices = HashMap::new();
            let groups = PreparedTextGroups::new(&parts, &mut indices);
            assert_eq!(groups.unique_rows.len(), 39);
            assert_eq!(groups.duplicates.len(), 57);
            for path_score in [0, i32::MIN + 2, i32::MAX - 1] {
                let mut path = PartialPath::root(&[], &mut |_| 0);
                path.score_q16 = path_score;
                let mut expected: Vec<ScoredBeamEntry<'_>> = Vec::new();
                indices.clear();
                for row in &parts {
                    let scores = row.parts.scores(&path);
                    if let Some(&existing) = indices.get(row.entry.text()) {
                        if scores.0 > expected[existing].scores.0 {
                            expected[existing] = ScoredBeamEntry {
                                entry: row.entry,
                                metadata: row.metadata,
                                scores,
                            };
                        }
                    } else {
                        indices.insert(row.entry.text(), expected.len());
                        expected.push(ScoredBeamEntry {
                            entry: row.entry,
                            metadata: row.metadata,
                            scores,
                        });
                    }
                }
                rank_scored_entries_with_limit(&mut expected, parts.len());
                let mut actual = Vec::new();
                groups.select_scored(&parts, &path, &mut actual);
                rank_scored_entries_with_limit(&mut actual, parts.len());
                let as_rows = |rows: &[ScoredBeamEntry<'_>]| {
                    rows.iter()
                        .map(|row| (row.entry.text().to_owned(), row.scores))
                        .collect::<Vec<_>>()
                };
                assert_eq!(as_rows(&actual), as_rows(&expected));
            }
            let mut expected: Vec<RelativeScoredBeamEntry<'_>> = Vec::new();
            indices.clear();
            for row in &parts {
                if let Some(&existing) = indices.get(row.entry.text()) {
                    if row.parts.relative_delta() > expected[existing].parts.relative_delta() {
                        expected[existing] = *row;
                    }
                } else {
                    indices.insert(row.entry.text(), expected.len());
                    expected.push(*row);
                }
            }
            rank_relative_scored_entries_with_limit(&mut expected, parts.len());
            let mut actual = Vec::new();
            groups.select_relative(&parts, &mut actual);
            rank_relative_scored_entries_with_limit(&mut actual, parts.len());
            let as_rows = |rows: &[RelativeScoredBeamEntry<'_>]| {
                rows.iter()
                    .map(|row| (row.entry.text().to_owned(), row.parts.relative_delta()))
                    .collect::<Vec<_>>()
            };
            assert_eq!(as_rows(&actual), as_rows(&expected));
        }

        #[test]
        fn relative_bucket_ranking_matches_exact_scores_and_guards_intermediate_saturation() {
            let rows = [
                learned_word("相同", "shi", &["shi"]),
                learned_word("相同", "sh", &["sh"]),
                learned_word("更高分", "shi", &["shi"]),
                learned_word("较低分", "shi", &["shi"]),
            ];
            let settings = BeamModelSettings::default_test();
            let metadata = rows
                .iter()
                .map(|entry| {
                    PreparedEntryMetadata::new(BeamEntry::Learned(entry), &settings, None)
                })
                .collect::<Vec<_>>();
            let parts = [
                EntryScoreParts {
                    base: 1_000,
                    user: 20,
                    octagram: 0,
                    boundary_penalty: 10,
                    edge_penalty: 2,
                },
                EntryScoreParts {
                    base: 900,
                    user: 20,
                    octagram: 0,
                    boundary_penalty: 10,
                    edge_penalty: 2,
                },
                EntryScoreParts {
                    base: 1_100,
                    user: 20,
                    octagram: 0,
                    boundary_penalty: 10,
                    edge_penalty: 2,
                },
                EntryScoreParts {
                    base: 700,
                    user: 20,
                    octagram: 0,
                    boundary_penalty: 10,
                    edge_penalty: 2,
                },
            ];
            let mut path = PartialPath::root(&[], &mut |_| 0);
            path.score_q16 = 10_000;
            let mut minimum_prefix = 0_i64;
            let mut maximum_prefix = 0_i64;
            let mut minimum_total = 0_i64;
            let mut maximum_total = 0_i64;
            for part in parts {
                let (minimum, maximum, total) = part.relative_prefix_bounds();
                minimum_prefix = minimum_prefix.min(minimum);
                maximum_prefix = maximum_prefix.max(maximum);
                minimum_total = minimum_total.min(total);
                maximum_total = maximum_total.max(total);
            }
            let (minimum_prefix, maximum_prefix) = cached_bucket_prefix_bounds(
                minimum_prefix,
                maximum_prefix,
                minimum_total,
                maximum_total,
                parts[0].boundary_penalty,
                parts[0].edge_penalty,
            );
            assert!(relative_rank_is_exact(
                path.score_q16,
                minimum_prefix,
                maximum_prefix
            ));

            let all_parts = rows
                .iter()
                .zip(&metadata)
                .zip(parts)
                .map(|((entry, metadata), parts)| RelativeScoredBeamEntry {
                    entry: BeamEntry::Learned(entry),
                    metadata,
                    parts,
                })
                .collect::<Vec<_>>();
            let mut text_indices = HashMap::new();
            let groups = PreparedTextGroups::new(&all_parts, &mut text_indices);
            let mut exact = Vec::new();
            groups.select_scored(&all_parts, &path, &mut exact);
            rank_scored_entries_with_limit(&mut exact, DecoderParameters::DEFAULT.max_edge_entries);
            let mut relative = Vec::new();
            groups.select_relative(&all_parts, &mut relative);
            rank_relative_scored_entries_with_limit(
                &mut relative,
                DecoderParameters::DEFAULT.max_edge_entries,
            );
            assert_eq!(
                relative
                    .iter()
                    .map(|entry| (
                        entry.entry.text(),
                        entry.entry.code(),
                        entry.parts.scores(&path)
                    ))
                    .collect::<Vec<_>>(),
                exact
                    .iter()
                    .map(|entry| (
                        entry.entry.text(),
                        entry.entry.code(),
                        entry.scores
                    ))
                    .collect::<Vec<_>>(),
            );
            assert_eq!(relative[0].entry.text(), "更高分");
            assert_eq!(relative[1].entry.code(), "shi");

            let saturating_parts = EntryScoreParts {
                base: 100,
                user: -100,
                octagram: 0,
                boundary_penalty: 0,
                edge_penalty: 0,
            };
            let edge_path_score = i32::MAX - 10;
            let (minimum, maximum, total) = saturating_parts.relative_prefix_bounds();
            let (minimum, maximum) = cached_bucket_prefix_bounds(
                minimum,
                maximum,
                total,
                total,
                saturating_parts.boundary_penalty,
                saturating_parts.edge_penalty,
            );
            assert!(!relative_rank_is_exact(edge_path_score, minimum, maximum));
            let mut edge_path = PartialPath::root(&[], &mut |_| 0);
            edge_path.score_q16 = edge_path_score;
            assert_eq!(saturating_parts.scores(&edge_path).0, i32::MAX - 100);
            assert_ne!(
                saturating_parts.scores(&edge_path).0,
                edge_path_score.saturating_add(saturating_parts.relative_delta() as i32)
            );
        }

        #[test]
        fn saturated_user_score_cache_retains_hits_and_reuses_static_scores_on_misses() {
            use std::sync::atomic::{AtomicUsize, Ordering};

            struct Scorer {
                context_calls: AtomicUsize,
                word_calls: AtomicUsize,
                phrase_calls: AtomicUsize,
            }

            impl ContextScoreSnapshot for Scorer {
                fn score_q16(&self, _previous_word: &str, _next_word: &str) -> i32 {
                    0
                }

                fn context_history_window(&self, _history: &[String]) -> Option<usize> {
                    Some(1)
                }

                fn score_context_q16(&self, history: &[String], _next_word: &str) -> i32 {
                    self.context_calls.fetch_add(1, Ordering::Relaxed);
                    if history.last().is_some_and(|word| word == "尾") {
                        1_000
                    } else {
                        500
                    }
                }

                fn word_preference_q16(&self, _word: &str) -> i32 {
                    self.word_calls.fetch_add(1, Ordering::Relaxed);
                    200
                }

                fn phrase_bonus_q16(&self, _code: &str, _text: &str) -> i32 {
                    self.phrase_calls.fetch_add(1, Ordering::Relaxed);
                    300
                }
            }

            let scorer = Scorer {
                context_calls: AtomicUsize::new(0),
                word_calls: AtomicUsize::new(0),
                phrase_calls: AtomicUsize::new(0),
            };
            let dictionary =
                MemoryDictionary::new([DictionaryEntry::from_syllables("目标", ["mu"], 1)]);
            let entry = dictionary.entries().next().unwrap();
            let settings = BeamModelSettings::default_test();
            let prepared = PreparedEntryMetadata::new(BeamEntry::Image(entry), &settings, None);
            let history = HistorySnapshot::new(vec!["前缀".to_owned(), "尾".to_owned()]);
            let mut cache = BeamScoreCache::default();

            let first = cache.user_score_q16_prepared(
                &scorer,
                &history,
                BeamEntry::Image(entry),
                50,
                &prepared,
            );
            cache.cached_user_score_count = yivacy_rules::CacheParameters::DEFAULT.max_beam_user_scores;
            let saturated = cache.user_score_q16_prepared(
                &scorer,
                &history,
                BeamEntry::Image(entry),
                50,
                &prepared,
            );

            assert_eq!(first, 800);
            assert_eq!(saturated, first);
            assert_eq!(scorer.context_calls.load(Ordering::Relaxed), 1);
            let other_history = HistorySnapshot::new(vec!["另一段".to_owned()]);
            let missed = cache.user_score_q16_prepared(
                &scorer,
                &other_history,
                BeamEntry::Image(entry),
                50,
                &prepared,
            );
            assert_eq!(missed, 550);
            assert_eq!(
                cache.user_scores.values().map(Vec::len).sum::<usize>(),
                1,
                "a saturated cache must preserve its existing entries"
            );
            assert_eq!(scorer.context_calls.load(Ordering::Relaxed), 2);
            assert_eq!(scorer.word_calls.load(Ordering::Relaxed), 1);
            assert_eq!(scorer.phrase_calls.load(Ordering::Relaxed), 1);
        }

        #[test]
        fn user_score_cache_respects_declared_history_windows_and_caches_static_parts() {
            use std::sync::atomic::{AtomicUsize, Ordering};
            use std::sync::Mutex;

            struct WindowScorer {
                context_calls: AtomicUsize,
                word_calls: AtomicUsize,
                phrase_calls: AtomicUsize,
                seen_histories: Mutex<Vec<Vec<String>>>,
            }

            impl ContextScoreSnapshot for WindowScorer {
                fn score_q16(&self, _previous_word: &str, _next_word: &str) -> i32 {
                    0
                }

                fn context_history_window(&self, _history: &[String]) -> Option<usize> {
                    Some(1)
                }

                fn score_context_q16(&self, history: &[String], _next_word: &str) -> i32 {
                    self.context_calls.fetch_add(1, Ordering::Relaxed);
                    self.seen_histories
                        .lock()
                        .expect("history lock")
                        .push(history.to_vec());
                    if history.last().is_some_and(|word| word == "尾") {
                        1_000
                    } else {
                        500
                    }
                }

                fn word_preference_q16(&self, _word: &str) -> i32 {
                    self.word_calls.fetch_add(1, Ordering::Relaxed);
                    200
                }

                fn phrase_bonus_q16(&self, _code: &str, _text: &str) -> i32 {
                    self.phrase_calls.fetch_add(1, Ordering::Relaxed);
                    300
                }
            }

            let scorer = WindowScorer {
                context_calls: AtomicUsize::new(0),
                word_calls: AtomicUsize::new(0),
                phrase_calls: AtomicUsize::new(0),
                seen_histories: Mutex::new(Vec::new()),
            };
            let dictionary =
                MemoryDictionary::new([DictionaryEntry::from_syllables("目标", ["mu"], 1)]);
            let entry = dictionary.entries().next().unwrap();
            let settings = BeamModelSettings::default_test();
            let prepared = PreparedEntryMetadata::new(BeamEntry::Image(entry), &settings, None);
            let first_history = HistorySnapshot::new(vec!["前一段".to_owned(), "尾".to_owned()]);
            let same_window_history =
                HistorySnapshot::new(vec!["不同前缀".to_owned(), "尾".to_owned()]);
            let different_window_history =
                HistorySnapshot::new(vec!["不同前缀".to_owned(), "末".to_owned()]);
            let mut cache = BeamScoreCache::default();
            let first = cache.user_score_q16_prepared(
                &scorer,
                &first_history,
                BeamEntry::Image(entry),
                50,
                &prepared,
            );
            let repeated = cache.user_score_q16_prepared(
                &scorer,
                &same_window_history,
                BeamEntry::Image(entry),
                50,
                &prepared,
            );
            let different = cache.user_score_q16_prepared(
                &scorer,
                &different_window_history,
                BeamEntry::Image(entry),
                50,
                &prepared,
            );

            assert_eq!(first, 800);
            assert_eq!(repeated, first);
            assert_eq!(different, 550);
            assert_eq!(scorer.context_calls.load(Ordering::Relaxed), 2);
            assert_eq!(scorer.word_calls.load(Ordering::Relaxed), 1);
            assert_eq!(scorer.phrase_calls.load(Ordering::Relaxed), 1);
            assert_eq!(
                *scorer.seen_histories.lock().expect("history lock"),
                vec![
                    vec!["前一段".to_owned(), "尾".to_owned()],
                    vec!["不同前缀".to_owned(), "末".to_owned()],
                ],
                "cache misses must pass full history to the scorer"
            );

            struct FullHistoryScorer(AtomicUsize);
            impl ContextScoreSnapshot for FullHistoryScorer {
                fn score_q16(&self, _previous_word: &str, _next_word: &str) -> i32 {
                    0
                }

                fn score_context_q16(&self, history: &[String], _next_word: &str) -> i32 {
                    self.0.fetch_add(1, Ordering::Relaxed);
                    i32::try_from(history.len()).unwrap_or(i32::MAX)
                }
            }

            let full_history_scorer = FullHistoryScorer(AtomicUsize::new(0));
            let mut full_history_cache = BeamScoreCache::default();
            let full_history_prepared =
                PreparedEntryMetadata::new(BeamEntry::Image(entry), &settings, None);
            let short_history = HistorySnapshot::new(vec!["尾".to_owned()]);
            let long_history =
                HistorySnapshot::new(vec!["前一段".to_owned(), "尾".to_owned()]);
            let short_score = full_history_cache.user_score_q16_prepared(
                &full_history_scorer,
                &short_history,
                BeamEntry::Image(entry),
                100,
                &full_history_prepared,
            );
            let long_score = full_history_cache.user_score_q16_prepared(
                &full_history_scorer,
                &long_history,
                BeamEntry::Image(entry),
                100,
                &full_history_prepared,
            );
            assert_ne!(short_score, long_score);
            assert_eq!(full_history_scorer.0.load(Ordering::Relaxed), 2);
        }

        #[test]
        fn prepared_entry_cache_interns_text_ids_across_readings_and_initial_context() {
            let settings = BeamModelSettings::default_test();
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("同文", ["tong"], 100),
                DictionaryEntry::from_syllables("同文", ["wen"], 200),
                DictionaryEntry::from_syllables("异文", ["yi"], 150),
            ]);
            let mut cache: PreparedEntryCache<'_> = PreparedEntryCache::default();

            let first = cache.get_or_prepare(
                dictionary.lookup("tong", 1).next().unwrap(),
                &settings,
                None,
            );
            let second = cache.get_or_prepare(
                dictionary.lookup("wen", 1).next().unwrap(),
                &settings,
                None,
            );
            let other = cache.get_or_prepare(
                dictionary.lookup("yi", 1).next().unwrap(),
                &settings,
                None,
            );
            assert_eq!(first.text_id, second.text_id);
            assert_ne!(first.text_id, other.text_id);
            assert_eq!(first.text_id, cache.intern_text_id("同文"));
            assert_eq!(cache.intern_text_id(""), 0);

            let context = [yivacy_types::LearningToken {
                code: "tong".to_owned(),
                text: "同文".to_owned(),
                reading: vec!["tong".to_owned()],
            }];
            let root = PartialPath::root(&context, &mut |text| cache.intern_text_id(text));
            assert_eq!(root.last_word_id, first.text_id);
            assert_eq!(root.previous_word_id, 0);
        }

        #[test]
        fn prepared_entry_cache_separates_images_and_overlay_rows() {
            let first = MemoryDictionary::new([
                DictionaryEntry::from_syllables("甲", ["jia"], 10),
            ]);
            let second = MemoryDictionary::new([
                DictionaryEntry::from_syllables("乙", ["yi"], 20),
            ]);
            let cloned = first.clone();
            let overlay = learned_word("学习甲", "jia", &["jia"]);
            let other_overlay = learned_word("学习乙", "yi", &["yi"]);
            let settings = BeamModelSettings::default_test();
            let mut cache = PreparedEntryCache::default();
            let first_metadata = cache.get_or_prepare(first.entries().next().unwrap(), &settings, None);
            let clone_metadata = cache.get_or_prepare(cloned.entries().next().unwrap(), &settings, None);
            let second_metadata = cache.get_or_prepare(second.entries().next().unwrap(), &settings, None);
            let overlay_metadata = cache.prepare_learned_word(&overlay, &settings, None);
            let other_metadata = cache.prepare_learned_word(&other_overlay, &settings, None);
            assert!(Arc::ptr_eq(&first_metadata, &clone_metadata));
            assert!(!Arc::ptr_eq(&first_metadata, &second_metadata));
            assert!(!Arc::ptr_eq(&overlay_metadata, &other_metadata));
            assert!(!Arc::ptr_eq(&first_metadata, &overlay_metadata));
            assert_eq!(overlay_metadata.text_id, cache.intern_text_id("学习甲"));
            assert_eq!(&*first_metadata.word, "甲");
            assert_eq!(&*second_metadata.word, "乙");
            assert_eq!(&*overlay_metadata.word, "学习甲");
            assert_eq!(&*other_metadata.word, "学习乙");
        }

        #[test]
        fn learned_buckets_share_only_identical_rows_for_the_full_pronunciation() {
            let full_reading = vec!["a".to_owned(), "b".to_owned()];
            let same_word = learned_word("同词", "ab", &["a", "b"]);
            let repeated_word = learned_word("同词", "ab", &["a", "b"]);
            let different_word = learned_word("异词", "ab", &["a", "b"]);
            let short_reading_word = learned_word("同词", "ab", &["ab"]);
            fn make_edge<'a>(
                start: usize,
                reading: Vec<String>,
                word: Option<&'a yivacy_types::LearnedWord>,
            ) -> LearnedEdgeDraft<'a> {
                LearnedEdgeDraft {
                    edge: crate::analysis::SegmentEdge {
                        key_id: None,
                        start,
                        end: start + 1,
                        code: "ab".to_owned(),
                        reading: Some(reading),
                        kind: SegmentKind::Exact,
                        penalty_q16: 0,
                        correction_edits: 0,
                        correction_syllables: 0,
                    },
                    learned_words: word.into_iter().collect(),
                    shared_code: Arc::from("ab"),
                }
            }
            let drafts_by_start = vec![
                vec![make_edge(0, full_reading.clone(), Some(&same_word))],
                vec![
                    make_edge(1, full_reading.clone(), Some(&repeated_word)),
                    make_edge(2, full_reading, Some(&different_word)),
                    make_edge(3, vec!["ab".to_owned()], Some(&short_reading_word)),
                    make_edge(4, vec!["ab".to_owned()], None),
                ],
            ];

            let edges_by_start = crate::learned::share_learned_buckets(drafts_by_start);

            let first = edges_by_start[0][0]
                .learned_bucket
                .as_ref()
                .expect("learned row should create a bucket");
            let repeated = edges_by_start[1][0]
                .learned_bucket
                .as_ref()
                .expect("identical learned row should share the bucket");
            let different_rows = edges_by_start[1][1]
                .learned_bucket
                .as_ref()
                .expect("distinct learned row should create a bucket");
            let different_reading = edges_by_start[1][2]
                .learned_bucket
                .as_ref()
                .expect("distinct reading should create a bucket");
            assert!(Arc::ptr_eq(first, repeated));
            assert!(!Arc::ptr_eq(first, different_rows));
            assert!(!Arc::ptr_eq(first, different_reading));
            assert!(edges_by_start[1][3].learned_bucket.is_none());
        }

        #[test]
        fn beam_bucket_rank_cache_reuses_relative_top_rows_for_a_new_path_score() {
            let dictionary = MemoryDictionary::new((0..96).map(|index| {
                DictionaryEntry::from_literal_code(format!("词{index}"), "a", 10_000 - index)
            }));
            let settings = BeamModelSettings::default_test();
            let edge = crate::analysis::SegmentEdge {
                key_id: None,
                start: 0,
                end: 1,
                code: "a".to_owned(),
                reading: None,
                kind: SegmentKind::Exact,
                penalty_q16: 0,
                correction_edits: 0,
                correction_syllables: 0,
            };
            let mut prepared = PreparedEntryCache::default();
            let dictionary_entries =
                prepared.get_or_prepare_bucket(&dictionary, &edge, &settings, None);
            let shared_dictionary_entries = Arc::clone(&dictionary_entries);
            let beam_edge = BeamEdge {
                edge,
                learned_bucket: None,
                shared_code: Arc::from("a"),
            };
            let beam_edge_view = BeamEdgeView {
                beam_edge: &beam_edge,
                dictionary_entries: &dictionary_entries,
                learned_metadata: &[],
            };
            let scoring = BeamScoringContext {
                octagram: None,
                initial_context: &[],
                user_context: None,
            };
            let mut score_cache = BeamScoreCache::default();
            let mut rank_cache = BeamRankCache::default();
            let mut scratch = RankEdgeScratch::new();
            let mut first_path = PartialPath::root(&[], &mut |_| 0);
            first_path.score_q16 = 2_000;
            let first_status = rank_edge_entries(
                &EdgeRankRequest {
                    scoring: &scoring,
                    path: &first_path,
                    edge: beam_edge_view,
                    ends_input: true,
                    settings: &settings,
                    prepared_context: None,
                },
                &mut score_cache,
                &mut rank_cache,
                &mut scratch,
                None,
            )
            .expect("first bucket ranking succeeds");
            assert!(first_status.cache_eligible);
            assert!(!first_status.cache_hit);
            assert_eq!(first_status.scanned_rows, 96);
            let first_order = scratch
                .ranked_entries()
                .iter()
                .map(|entry| (entry.entry.text().to_owned(), entry.scores))
                .collect::<Vec<_>>();

            let mut second_path = PartialPath::root(&[], &mut |_| 0);
            second_path.score_q16 = 3_000;
            let second_status = rank_edge_entries(
                &EdgeRankRequest {
                    scoring: &scoring,
                    path: &second_path,
                    edge: beam_edge_view,
                    ends_input: true,
                    settings: &settings,
                    prepared_context: None,
                },
                &mut score_cache,
                &mut rank_cache,
                &mut scratch,
                None,
            )
            .expect("cached bucket ranking succeeds");
            assert!(second_status.cache_hit);
            assert_eq!(second_status.scanned_rows, 0);
            assert_eq!(scratch.ranked_entries().len(), first_order.len());
            for (scored, (text, first_scores)) in scratch.ranked_entries().iter().zip(&first_order) {
                assert_eq!(&scored.entry.text(), text);
                assert_eq!(scored.scores.0, first_scores.0 + 1_000);
                assert_eq!(scored.scores.1, first_scores.1);
                assert_eq!(scored.scores.2, first_scores.2);
            }

            let alternate_edge = BeamEdge {
                edge: crate::analysis::SegmentEdge {
                    key_id: None,
                    start: 1,
                    end: 2,
                    code: "a".to_owned(),
                    reading: None,
                    kind: SegmentKind::Exact,
                    penalty_q16: 123,
                    correction_edits: 0,
                    correction_syllables: 0,
                },
                learned_bucket: None,
                shared_code: Arc::from("a"),
            };
            let alternate_edge_view = BeamEdgeView {
                beam_edge: &alternate_edge,
                dictionary_entries: &shared_dictionary_entries,
                learned_metadata: &[],
            };
            let mut cross_edge_path = PartialPath::root(&[], &mut |_| 0);
            cross_edge_path.score_q16 = 4_000;
            cross_edge_path.edge_count = 1;
            let cross_edge_status = rank_edge_entries(
                &EdgeRankRequest {
                    scoring: &scoring,
                    path: &cross_edge_path,
                    edge: alternate_edge_view,
                    ends_input: true,
                    settings: &settings,
                    prepared_context: None,
                },
                &mut score_cache,
                &mut rank_cache,
                &mut scratch,
                None,
            )
            .expect("shared dictionary bucket ranking succeeds");
            assert!(cross_edge_status.cache_hit);
            assert_eq!(cross_edge_status.scanned_rows, 0);
            let common_penalty = segment_boundary_penalty_q16(1, &settings) + 123;
            let prior_top_scores = first_order
                .iter()
                .find(|(text, _)| text == &scratch.ranked_entries()[0].entry.text())
                .expect("cached top row exists in the first ranking")
                .1;
            assert_eq!(
                scratch.ranked_entries()[0].scores.0,
                prior_top_scores.0 + 2_000 - common_penalty
            );

            let mut saturated_path = PartialPath::root(&[], &mut |_| 0);
            saturated_path.score_q16 = i32::MAX - 1;
            saturated_path.edge_count = 1;
            let saturated_status = rank_edge_entries(
                &EdgeRankRequest {
                    scoring: &scoring,
                    path: &saturated_path,
                    edge: alternate_edge_view,
                    ends_input: true,
                    settings: &settings,
                    prepared_context: None,
                },
                &mut score_cache,
                &mut rank_cache,
                &mut scratch,
                None,
            )
            .expect("saturated bucket ranking succeeds");
            assert!(saturated_status.cache_hit);
            assert!(saturated_status.saturation_fallback);
            assert_eq!(saturated_status.scanned_rows, 96);

            let learned_entry = learned_word("学习词", "a", &["a"]);
            let learned_bucket = crate::learned::LearnedBucket::new(vec![&learned_entry]);
            let learned_metadata = vec![Arc::new(PreparedEntryMetadata::new(
                BeamEntry::Learned(&learned_entry),
                &settings,
                None,
            ))];
            let learned_edge = BeamEdge {
                edge: alternate_edge.edge.clone(),
                learned_bucket: Some(Arc::clone(&learned_bucket)),
                shared_code: Arc::from("a"),
            };
            let learned_edge_view = BeamEdgeView {
                beam_edge: &learned_edge,
                dictionary_entries: &shared_dictionary_entries,
                learned_metadata: &learned_metadata,
            };
            let learned_status = rank_edge_entries(
                &EdgeRankRequest {
                    scoring: &scoring,
                    path: &cross_edge_path,
                    edge: learned_edge_view,
                    ends_input: true,
                    settings: &settings,
                    prepared_context: None,
                },
                &mut score_cache,
                &mut rank_cache,
                &mut scratch,
                None,
            )
            .expect("learned bucket ranking succeeds");
            assert!(!learned_status.cache_hit);
            assert_eq!(learned_status.scanned_rows, 97);
            let learned_order = scratch
                .ranked_entries()
                .iter()
                .map(|entry| (entry.entry.text().to_owned(), entry.scores))
                .collect::<Vec<_>>();

            let shared_learned_edge = BeamEdge {
                edge: crate::analysis::SegmentEdge {
                    key_id: None,
                    start: 2,
                    end: 3,
                    code: "a".to_owned(),
                    reading: None,
                    kind: SegmentKind::Exact,
                    penalty_q16: 456,
                    correction_edits: 0,
                    correction_syllables: 0,
                },
                learned_bucket: Some(Arc::clone(&learned_bucket)),
                shared_code: Arc::from("a"),
            };
            let shared_learned_edge_view = BeamEdgeView {
                beam_edge: &shared_learned_edge,
                dictionary_entries: &shared_dictionary_entries,
                learned_metadata: &learned_metadata,
            };
            let shared_learned_status = rank_edge_entries(
                &EdgeRankRequest {
                    scoring: &scoring,
                    path: &cross_edge_path,
                    edge: shared_learned_edge_view,
                    ends_input: true,
                    settings: &settings,
                    prepared_context: None,
                },
                &mut score_cache,
                &mut rank_cache,
                &mut scratch,
                None,
            )
            .expect("identical learned bucket ranking succeeds");
            assert!(shared_learned_status.cache_hit);
            assert_eq!(shared_learned_status.scanned_rows, 0);
            for scored in scratch.ranked_entries() {
                let previous = learned_order
                    .iter()
                    .find(|(text, _)| text == &scored.entry.text())
                    .expect("shared row was ranked before");
                assert_eq!(scored.scores.0, previous.1 .0 - (456 - 123));
            }

            let distinct_entry = learned_word("另一个学习词", "a", &["a"]);
            let distinct_bucket = crate::learned::LearnedBucket::new(vec![&distinct_entry]);
            let distinct_metadata = vec![Arc::new(PreparedEntryMetadata::new(
                BeamEntry::Learned(&distinct_entry),
                &settings,
                None,
            ))];
            let distinct_learned_edge = BeamEdge {
                edge: shared_learned_edge.edge.clone(),
                learned_bucket: Some(distinct_bucket),
                shared_code: Arc::from("a"),
            };
            let distinct_learned_edge_view = BeamEdgeView {
                beam_edge: &distinct_learned_edge,
                dictionary_entries: &shared_dictionary_entries,
                learned_metadata: &distinct_metadata,
            };
            let distinct_status = rank_edge_entries(
                &EdgeRankRequest {
                    scoring: &scoring,
                    path: &cross_edge_path,
                    edge: distinct_learned_edge_view,
                    ends_input: true,
                    settings: &settings,
                    prepared_context: None,
                },
                &mut score_cache,
                &mut rank_cache,
                &mut scratch,
                None,
            )
            .expect("different learned bucket ranking succeeds");
            assert!(!distinct_status.cache_hit);
            assert_eq!(distinct_status.scanned_rows, 97);
        }

        #[test]
        fn rank_cache_distinguishes_history_dependent_window_lengths() {
            struct DynamicWindowScorer;

            impl ContextScoreSnapshot for DynamicWindowScorer {
                fn score_q16(&self, _previous_word: &str, _next_word: &str) -> i32 {
                    0
                }

                fn context_history_window(&self, history: &[String]) -> Option<usize> {
                    Some(if history.len() == 1 { 2 } else { 1 })
                }

                fn score_context_q16(&self, history: &[String], _next_word: &str) -> i32 {
                    i32::try_from(history.len()).unwrap_or(i32::MAX) * 1_000
                }
            }

            let scorer = DynamicWindowScorer;
            let scoring = BeamScoringContext {
                octagram: None,
                initial_context: &[],
                user_context: Some(&scorer),
            };
            let empty_edge = BeamEdge {
                edge: crate::analysis::SegmentEdge {
                    key_id: None,
                    start: 0,
                    end: 1,
                    code: "a".to_owned(),
                    reading: None,
                    kind: SegmentKind::Exact,
                    penalty_q16: 0,
                    correction_edits: 0,
                    correction_syllables: 0,
                },
                learned_bucket: None,
                shared_code: Arc::from("a"),
            };
            let empty_dictionary: Arc<[PreparedBeamEntry<'_>]> = Arc::from([]);
            let empty_edge_view = BeamEdgeView {
                beam_edge: &empty_edge,
                dictionary_entries: &empty_dictionary,
                learned_metadata: &[],
            };
            let mut short_path = PartialPath::root(&[], &mut |_| 0);
            short_path.shared = SharedPathNode::extend(
                &SharedPathNode::root(),
                Arc::from("尾"),
                Some(SharedLearningToken {
                    code: Arc::from("a"),
                    reading: Arc::from([]),
                }),
            );
            let root = SharedPathNode::root();
            let first = SharedPathNode::extend(
                &root,
                Arc::from("前"),
                Some(SharedLearningToken {
                    code: Arc::from("a"),
                    reading: Arc::from([]),
                }),
            );
            let mut long_path = PartialPath::root(&[], &mut |_| 0);
            long_path.shared = SharedPathNode::extend(
                &first,
                Arc::from("尾"),
                Some(SharedLearningToken {
                    code: Arc::from("a"),
                    reading: Arc::from([]),
                }),
            );

            let mut other_path = PartialPath::root(&[], &mut |_| 0);
            other_path.shared = SharedPathNode::extend(
                &SharedPathNode::root(),
                Arc::from("末"),
                Some(SharedLearningToken {
                    code: Arc::from("a"),
                    reading: Arc::from([]),
                }),
            );

            let short_key = beam_rank_cache_key(&scoring, &short_path, empty_edge_view, true, None)
                .expect("windowed scorer makes rank cache eligible");
            let long_key = beam_rank_cache_key(&scoring, &long_path, empty_edge_view, true, None)
                .expect("windowed scorer makes rank cache eligible");
            let other_key = beam_rank_cache_key(&scoring, &other_path, empty_edge_view, true, None)
                .expect("windowed scorer makes rank cache eligible");
            assert!(short_key != long_key);
            assert!(short_key != other_key);
        }

        #[test]
        fn path_text_hash_is_stable_across_word_boundaries() {
            let root = SharedPathNode::root();
            let one_word = SharedPathNode::extend(&root, Arc::from("你好世界"), None);
            let split_words = SharedPathNode::extend(
                &SharedPathNode::extend(&root, Arc::from("你好"), None),
                Arc::from("世界"),
                None,
            );

            assert_eq!(one_word.full_text(), split_words.full_text());
            assert_eq!(one_word.text_hash, split_words.text_hash);
            assert_eq!(one_word.text_len, split_words.text_len);
        }

        #[test]
        fn apostrophe_pinyin_paths_reach_the_canonical_dictionary_code() {
            let dictionary =
                MemoryDictionary::new([DictionaryEntry::from_syllables("西安", ["xi", "an"], 100)]);
            let candidates =
                decode_candidates(&dictionary, "xi'an", BeamSearchSettings::new(64, 8));
            assert_eq!(candidates[0].text, "西安");
        }

        #[test]
        fn full_spelling_beam_keeps_exact_route_and_terminal_partial_completions() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("泥哈", ["ni", "ha"], 9_000),
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 9_000),
            ]);
            let candidates =
                decode_candidates(&dictionary, "niha", BeamSearchSettings::new(64, 8));

            assert!(candidates.iter().any(|candidate| candidate.text == "泥哈"));
            assert!(candidates.iter().any(|candidate| candidate.text == "你好"));
        }
    };
    (octagram) => {
        use yivacy_types::CandidateAttribute;
        use super::super::octagram::OctagramScoreCache;
        use super::super::{validate_octagram_file, OctagramModel};
        use crate::beam::{beam_candidates_with_analysis, BeamSearchSettings};
        use crate::scoring::octagram_score_q16_with_scale;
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

        fn score_octagram(model: &OctagramModel, context: &str, word: &str, is_rear: bool) -> f64 {
            let context = model.prepare_context_parts("", context);
            let word = model.prepare_word(word);
            model.score_prepared_word(
                &context,
                &word,
                is_rear,
                &yivacy_rules::OctagramParameters::DEFAULT,
            )
        }

        #[test]
        fn corrected_paths_receive_octagram_scores() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("甲", ["ni"], 100),
                DictionaryEntry::from_syllables("乙", ["ni"], 100),
                DictionaryEntry::from_syllables("丙", ["hao"], 100),
                DictionaryEntry::from_syllables("丁", ["hao"], 100),
            ]);
            let (_file, model) = fixture_model(&[("乙", "丙", 1_000_000)]);
            let analysis = crate::analysis::SegmentationAnalysis::new(&dictionary, "mihao", 1);
            let corrected = beam_candidates_with_analysis(
                &dictionary,
                &analysis,
                BeamSearchSettings::new(64, 8),
                Some(&model),
                &[],
                None,
                None,
            )
            .map(|decoded| {
                decoded
                    .into_iter()
                    .map(|decoded| decoded.candidate)
                    .collect::<Vec<_>>()
            })
            .unwrap();
            assert_eq!(corrected[0].text, "乙丙");
            assert_eq!(corrected[0].attributes, vec![CandidateAttribute::Correction, CandidateAttribute::Gram]);
        }

        #[test]
        fn correction_octagram_cache_matches_direct_effective_scores() {
            let (_file, model) = fixture_model(&[
                ("乙丙丁", "戊己庚", 300_000),
                ("戊己庚", "$", 200_000),
            ]);
            let mut cache = OctagramScoreCache::default();
            let octagram = yivacy_rules::OctagramParameters::DEFAULT;
            for (previous, last, word, is_rear) in [
                ("甲乙", "丙丁", "戊己庚", true),
                ("前乙", "丙丁", "戊己庚辛", true),
                ("", "", "戊己庚辛", false),
            ] {
                let context = format!("{previous}{last}");
                let prepared = model.prepare_context_parts(previous, last);
                let prepared_word = model.prepare_word(word);
                assert_eq!(
                    cache.score_prepared_cached(
                        &model,
                        &prepared,
                        &prepared_word,
                        is_rear,
                        &octagram,
                    ),
                    score_octagram(&model, &context, word, is_rear),
                );
            }
        }

        #[test]
        fn octagram_score_parts_cache_preserves_nul_unicode_and_rear_keys() {
            let (_file, model) = fixture_model(&[
                ("\0", "乙", 300_000),
                ("😀\0中", "丁😀", 300_000),
            ]);
            let mut cache = OctagramScoreCache::default();
            let octagram = yivacy_rules::OctagramParameters::DEFAULT;
            let nul_word = model.prepare_word("乙");
            assert_eq!(cache.score_parts(&model, "", "\0", &nul_word, false, &octagram), 18.0);
            assert_eq!(cache.score_parts(&model, "", "", &nul_word, false, &octagram), -12.0);

            let unicode_word = model.prepare_word("丁😀尾");
            assert_eq!(
                cache.score_parts(&model, "前😀", "\0中", &unicode_word, false, &octagram),
                18.0,
            );

            let (_rear_file, rear_model) = fixture_model(&[("甲乙丙", "$", 300_000)]);
            let mut rear_cache = OctagramScoreCache::default();
            let rear_word = rear_model.prepare_word("甲乙丙");
            assert_eq!(score_octagram(&rear_model, "x", "甲乙丙", true), 12.0);
            assert_eq!(score_octagram(&rear_model, "x", "甲乙丙丁", true), -12.0);
            assert_eq!(
                rear_cache.score_parts(&rear_model, "x", "甲乙丙", &rear_word, true, &octagram),
                12.0,
            );
        }

        #[test]
        fn prepared_rear_lookup_respects_empty_context_and_model_identity() {
            let (_rear_file, rear_model) = fixture_model(&[("甲乙丙", "$", 300_000)]);
            let (_other_file, other_model) = fixture_model(&[("甲乙丙", "$", 100_000)]);
            let octagram = yivacy_rules::OctagramParameters::DEFAULT;
            let prepared_word = rear_model.prepare_word("甲乙丙");
            let rear_context = rear_model.prepare_context_parts("", "x");
            assert!(prepared_word.rear_value.get().is_none());
            assert_eq!(
                rear_model.score_prepared_word(
                    &rear_model.prepare_context_parts("", ""),
                    &prepared_word,
                    true,
                    &octagram,
                ),
                -12.0
            );
            assert_eq!(
                rear_model.score_prepared_word(&rear_context, &prepared_word, false, &octagram),
                -12.0
            );
            assert!(prepared_word.rear_value.get().is_none());
            assert_eq!(
                rear_model.score_prepared_word(&rear_context, &prepared_word, true, &octagram),
                12.0,
            );
            assert_eq!(
                rear_model.score_prepared_word(&rear_context, &prepared_word, false, &octagram),
                -12.0,
            );
            assert_eq!(
                rear_model.score_prepared_word(
                    &rear_model.prepare_context_parts("", ""),
                    &prepared_word,
                    true,
                    &octagram,
                ),
                -12.0,
            );

            assert_eq!(
                other_model.score_prepared_word(
                    &other_model.prepare_context_parts("", "x"),
                    &prepared_word,
                    true,
                    &octagram,
                ),
                -8.0,
            );
        }

        #[test]
        fn split_context_parts_match_concatenated_context_for_unicode_and_boundaries() {
            let (_file, model) = fixture_model(&[
                ("甲乙丙", "丁戊", 300_000),
                ("乙", "丁", 250_000),
                ("丁戊", "$", 200_000),
                ("abc", "xyz", 150_000),
                ("\u{4000}", "\u{4001}", 120_000),
            ]);
            let octagram = yivacy_rules::OctagramParameters::DEFAULT;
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
                let prepared_concatenated = model.prepare_context_parts("", &context);
                let prepared_parts = model.prepare_context_parts(previous, last);
                let prepared_word = model.prepare_word(word);
                assert_eq!(
                    model.score_prepared_word(&prepared_parts, &prepared_word, is_rear, &octagram),
                    model.score_prepared_word(
                        &prepared_concatenated,
                        &prepared_word,
                        is_rear,
                        &octagram,
                    ),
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

        fn encoded_unicode_length(encoded: &[u8]) -> Option<usize> {
            let mut position = 0;
            let mut length = 0;
            while position < encoded.len() {
                let character_bytes = match *encoded.get(position)? {
                    first if first & 0x80 == 0 => 1,
                    first if first & 0xf0 == 0xe0 => usize::from(first & 0x0f) + 1,
                    _ => 2,
                };
                position = position.checked_add(character_bytes)?;
                if position > encoded.len() {
                    return None;
                }
                length += 1;
            }
            Some(length)
        }

        #[test]
        fn octagram_encoded_prefix_boundaries_match_the_compact_unicode_encoding() {
            use super::super::octagram::CompactUnicodeKey;

            for text in [
                "",
                "ascii",
                "\0",
                "\u{4000}",
                "中",
                "\u{a000}",
                "😀",
                "𐀀\u{10ffff}",
                "甲\0😀丁",
            ] {
                let (key, _) = CompactUnicodeKey::from_prefix(text);
                let encoded = key.encode();
                let bytes = encoded.as_slice();
                for byte_length in 0..=bytes.len() {
                    assert_eq!(
                        encoded.unicode_length_at(byte_length),
                        encoded_unicode_length(&bytes[..byte_length]),
                        "text={text:?}, byte_length={byte_length}",
                    );
                }
                assert_eq!(encoded.unicode_length_at(bytes.len() + 1), None);
            }
        }

        #[test]
        fn darts_query_scores_strong_weak_missing_and_whole_query_collocations() {
            let (_file, strong) = fixture_model(&[("甲", "乙丙", 300_000)]);
            assert_eq!(score_octagram(&strong, "甲", "乙丙", false), 18.0);

            let (_file, weak) = fixture_model(&[("乙", "丙", 300_000)]);
            assert_eq!(score_octagram(&weak, "甲乙", "丙", false), 6.0);

            let (_file, whole) = fixture_model(&[("甲", "乙", 200_000)]);
            assert_eq!(score_octagram(&whole, "甲", "乙", false), 8.0);

            let (_file, missing) = fixture_model(&[("甲", "乙", 1_000)]);
            assert_eq!(score_octagram(&missing, "别", "乙", false), -12.0);
        }

        #[test]
        fn query_uses_context_suffix_candidate_prefix_and_highest_score() {
            let (_file, model) = fixture_model(&[("乙丙", "丁", 300_000), ("丙", "丁", 300_000)]);
            // The full two-character context suffix has a normal -12 penalty;
            // the shorter suffix is weak and cannot replace the higher score.
            assert_eq!(score_octagram(&model, "甲乙丙", "丁戊己", false), 18.0);

            let (_file, prefix) = fixture_model(&[("甲", "乙丙", 70_000)]);
            assert_eq!(score_octagram(&prefix, "甲", "乙丙丁", false), -5.0);
        }

        #[test]
        fn rear_marker_adds_its_penalty_and_empty_context_keeps_default_score() {
            let (_file, model) = fixture_model(&[("乙", "$", 300_000)]);
            assert_eq!(score_octagram(&model, "甲", "乙", true), 12.0);
            assert_eq!(score_octagram(&model, "", "乙", true), -12.0);
            assert_eq!(score_octagram(&model, "甲", "乙丙丁戊", true), -12.0);
        }

        #[test]
        fn multi_entry_paths_use_two_prior_words_and_add_fixed_q16_scores() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("甲", ["a"], 100),
                DictionaryEntry::from_literal_code("乙", "b", 100),
                DictionaryEntry::from_literal_code("丙", "c", 100),
                DictionaryEntry::from_literal_code("丁", "d", 100),
            ]);
            let (_file, model) = fixture_model(&[("乙丙", "丁", 520_000)]);
            let baseline = beam_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "abcd", 0),
                BeamSearchSettings::new(8, 8),
                None,
                &[],
                None,
                None,
            )
            .unwrap()
            .into_iter()
            .map(|decoded| decoded.candidate)
            .collect::<Vec<_>>();
            let scored = beam_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "abcd", 0),
                BeamSearchSettings::new(8, 8),
                Some(&model),
                &[],
                None,
                None,
            )
            .unwrap()
            .into_iter()
            .map(|decoded| decoded.candidate)
            .collect::<Vec<_>>();
            let expected_octagram_delta = [
                score_octagram(&model, "甲", "乙", false),
                score_octagram(&model, "甲乙", "丙", false),
                score_octagram(&model, "乙丙", "丁", false),
            ]
            .into_iter()
            .map(|score| {
                octagram_score_q16_with_scale(
                    score,
                    yivacy_rules::OctagramParameters::DEFAULT.q16_per_score_point,
                )
            })
            .fold(0i32, i32::saturating_add);
            assert_eq!(scored[0].text, "甲乙丙丁");
            assert_eq!(
                scored[0].score_q16,
                baseline[0]
                    .score_q16
                    .saturating_add(expected_octagram_delta),
                "the beam adds the model's three applicable edge scores"
            );
            assert_eq!(scored[0].attributes, vec![CandidateAttribute::Gram]);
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
                DictionaryEntry::from_syllables("甲", ["a"], 100),
                DictionaryEntry::from_syllables("丙", ["a"], 100),
                DictionaryEntry::from_literal_code("乙", "b", 100),
                DictionaryEntry::from_literal_code("丁", "b", 100),
            ]);
            let (_file, octagram) = fixture_model(&[("甲", "乙", 300_000)]);
            let octagram_only = beam_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "ab", 0),
                BeamSearchSettings::new(8, 8),
                Some(&octagram),
                &[],
                None,
                None,
            )
            .unwrap();
            let combined = beam_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "ab", 0),
                BeamSearchSettings::new(8, 8),
                Some(&octagram),
                &[],
                Some(&PreferredContext),
                None,
            )
            .unwrap();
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
        fn negative_net_octagram_contribution_does_not_annotate_candidate() {
            let dictionary = MemoryDictionary::new([
                DictionaryEntry::from_syllables("甲", ["a"], 100),
                DictionaryEntry::from_literal_code("乙", "b", 100),
            ]);
            let (_file, model) = fixture_model(&[("丙", "丁", 300_000)]);
            let candidates = beam_candidates_with_analysis(
                &dictionary,
                &crate::SegmentationAnalysis::new(&dictionary, "ab", 0),
                BeamSearchSettings::new(8, 8),
                Some(&model),
                &[],
                None,
                None,
            )
            .unwrap()
            .into_iter()
            .map(|decoded| decoded.candidate)
            .collect::<Vec<_>>();
            assert_eq!(candidates[0].text, "甲乙");
            assert!(candidates[0].attributes.is_empty());
        }

        #[test]
        fn octagram_q16_conversion_rounds_and_saturates() {
            let convert = |score| octagram_score_q16_with_scale(score, 1_024.0);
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
            assert_eq!(score_octagram(&model, "甲", "乙", false), -12.0);
        }
    };
}
