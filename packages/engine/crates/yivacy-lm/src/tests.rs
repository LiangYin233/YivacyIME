macro_rules! yivacy_tests {
    (octagram) => {
        use super::*;
        use yivacy_types::ErrorCode;

        include!("../../../../../tests/fixtures/octagram_darts.rs");

        #[test]
        fn open_and_validate_reject_bad_headers_and_invalid_darts_bounds() {
            let mut minimal = vec![0u8; 52];
            minimal[..FORMAT.len()].copy_from_slice(FORMAT);
            minimal[36..52].copy_from_slice(
                &[
                    2u32.to_le_bytes(),
                    4i32.to_le_bytes(),
                    0u32.to_le_bytes(),
                    1u32.to_le_bytes(),
                ]
                .concat(),
            );
            assert!(validate_octagram_bytes(&minimal).is_ok());

            let mut bad_magic = minimal.clone();
            bad_magic[0] = b'X';
            assert_eq!(OctagramModel::from_bytes(bad_magic).unwrap_err().code(), ErrorCode::UnsupportedPack);

            for mutate in [
                |b: &mut Vec<u8>| b.truncate(40),
                |b: &mut Vec<u8>| b[FORMAT.len() + 2] = 1,
                |b: &mut Vec<u8>| b[36..40].copy_from_slice(&0u32.to_le_bytes()),
                |b: &mut Vec<u8>| b[40..44].copy_from_slice(&0i32.to_le_bytes()),
                |b: &mut Vec<u8>| b[40..44].copy_from_slice(&6i32.to_le_bytes()),
                |b: &mut Vec<u8>| b[44..48].copy_from_slice(&(1u32 << 8).to_le_bytes()),
                |b: &mut Vec<u8>| b[48..52].copy_from_slice(&0u32.to_le_bytes()),
            ] {
                let mut corrupted = minimal.clone();
                mutate(&mut corrupted);
                assert_eq!(validate_octagram_bytes(&corrupted).unwrap_err().code(), ErrorCode::CorruptPack);
            }

            // Distinct model instances keep distinct monotonic identities; clones share one.
            let key = encode_unicode("甲");
            let first = OctagramModel::from_bytes(build_gram_bytes(&[(&key, 1)])).unwrap();
            let first_id = first.owner_id();
            assert_eq!(first_id, first.clone().owner_id());
            let second = OctagramModel::from_bytes(build_gram_bytes(&[(&key, 2)])).unwrap();
            assert!(second.owner_id() > first_id);
        }

        #[test]
        fn collocation_weak_collocation_and_rear_penalties_match_darts_trie() {
            let mut ab_key = encode_unicode("一二");
            ab_key.extend_from_slice(&encode_unicode("三四"));
            let mut weak_key = encode_unicode("甲");
            weak_key.extend_from_slice(&encode_unicode("乙"));
            let mut rear_key = encode_unicode("尾词");
            rear_key.push(b'$');

            assert_ne!(encode_unicode("\u{4E00}"), encode_unicode("\u{4E01}"));
            assert!(!encode_unicode("A\u{4E00}🚀").contains(&0));

            let bytes = build_gram_bytes(&[
                (&ab_key, 20_000),
                (&weak_key, 150_000),
                (&rear_key, 100_000),
            ]);
            let model = OctagramModel::from_shared(Arc::new(bytes)).unwrap();

            let strong_ctx = model.prepare_context_history(&['一', '二']);
            let strong_word = model.prepare_word("三四");
            let strong_score = model.score_prepared_word(&strong_ctx, &strong_word, false);
            assert!((strong_score - (2.0 + yivacy_rules::octagram_defaults::COLLOCATION_PENALTY)).abs() < 1e-9);

            let weak_ctx = model.prepare_context_history(&['甲']);
            let weak_word = model.prepare_word("乙丙");
            let weak_score = model.score_prepared_word(&weak_ctx, &weak_word, false);
            assert!((weak_score - (15.0 + yivacy_rules::octagram_defaults::WEAK_COLLOCATION_PENALTY)).abs() < 1e-9);

            let rear_ctx = model.prepare_context_history(&['无', '关']);
            let rear_word = model.prepare_word("尾词");
            let rear_score = model.score_prepared_word(&rear_ctx, &rear_word, true);
            assert!((rear_score - (10.0 + yivacy_rules::octagram_defaults::REAR_PENALTY)).abs() < 1e-9);
            assert!(
                (model.score_prepared_word(&rear_ctx, &rear_word, false)
                    - yivacy_rules::octagram_defaults::NON_COLLOCATION_PENALTY)
                    .abs()
                    < 1e-9
            );

            // Empty context with is_rear=true still evaluates `$` rear penalty,
            // and up to 5-char context matches long collocations.
            let empty_ctx = model.prepare_context_history(&[]);
            assert!(empty_ctx.constant_score(false).is_some());
            assert!(empty_ctx.constant_score(true).is_none());
            assert!(
                (model.score_prepared_word(&empty_ctx, &rear_word, true)
                    - (10.0 + yivacy_rules::octagram_defaults::REAR_PENALTY))
                    .abs()
                    < 1e-9
            );

            let mut long_key = encode_unicode("一二三四五");
            long_key.extend_from_slice(&encode_unicode("六"));
            let mut four_rear = encode_unicode("四字成语");
            four_rear.push(b'$');
            let long_bytes =
                build_gram_bytes(&[(&long_key, 40_000), (&four_rear, 120_000)]);
            let long_model = OctagramModel::from_bytes(long_bytes).unwrap();
            let long_ctx = long_model.prepare_context_history(&['零', '一', '二', '三', '四', '五']);
            let long_word = long_model.prepare_word("六");
            assert!(
                (long_model.score_prepared_word(&long_ctx, &long_word, false)
                    - (4.0 + yivacy_rules::octagram_defaults::COLLOCATION_PENALTY))
                    .abs()
                    < 1e-9
            );
            let idiom_word = long_model.prepare_word("四字成语");
            assert!(
                (long_model.score_prepared_word(&empty_ctx, &idiom_word, true)
                    - (12.0 + yivacy_rules::octagram_defaults::REAR_PENALTY))
                    .abs()
                    < 1e-9
            );
        }

        #[test]
        fn canonical_live_suffix_key_and_full_cache_hits_remain_exact() {
            let mut zhong_guo = encode_unicode("中");
            zhong_guo.extend_from_slice(&encode_unicode("国"));
            let mut guo_rear = encode_unicode("国");
            guo_rear.push(b'$');
            let bytes = build_gram_bytes(&[(&zhong_guo, 100_000), (&guo_rear, 50_000)]);
            let model = OctagramModel::from_bytes(bytes).expect("gram fixture should open");
            let word = model.prepare_word("国");

            let dead_a = model.prepare_context_history(&['丙', '中']);
            let dead_b = model.prepare_context_history(&['丁', '中']);
            assert_eq!(dead_a.scoring_suffix_key(), dead_b.scoring_suffix_key());
            assert_eq!(model.score_prepared_word(&dead_a, &word, false), model.score_prepared_word(&dead_b, &word, false));

            // Entire context `"中"` is live (`first_live_is_full_context = true`), whereas `"丙中"`
            // trims dead leading `'丙'` (`first_live_is_full_context = false`). Keep their keys distinct.
            let full_live = model.prepare_context_history(&['中']);
            assert_ne!(full_live.scoring_suffix_key(), dead_a.scoring_suffix_key());

            let mut cache = OctagramContextCache::new(4);
            let cached_z = cache.prepare_history_cached(&model, &['中']);
            assert_eq!(cache.contexts.len(), 1);
            let cached_a = cache.prepare_history_cached(&model, &['丙', '中']);
            let cached_b = cache.prepare_history_cached(&model, &['丁', '中']);
            let cached_c = cache.prepare_history_cached(&model, &['甲', '中']);
            assert_eq!(cache.contexts.len(), 4);
            assert_eq!(cached_a.scoring_suffix_key(), dead_a.scoring_suffix_key());
            assert_eq!(cached_b.scoring_suffix_key(), dead_b.scoring_suffix_key());
            assert_eq!(cached_c.scoring_suffix_key(), cached_a.scoring_suffix_key());

            // At max_entries, further misses still compute exact results without overflowing
            // while existing cached entries keep serving identical keys.
            let uncached_d = cache.prepare_history_cached(&model, &['乙', '中']);
            assert_eq!(uncached_d.scoring_suffix_key(), dead_a.scoring_suffix_key());
            assert_eq!(cache.contexts.len(), 4);
            assert_eq!(cache.prepare_history_cached(&model, &['中']).scoring_suffix_key(), cached_z.scoring_suffix_key());

            // Over 3/4 capacity (4 * 3 / 4 = 3), trim_between_refreshes clears contexts.
            cache.trim_between_refreshes();
            assert!(cache.contexts.is_empty());

            // Capacity math must not overflow for the largest possible bound.
            let mut huge = OctagramContextCache::new(usize::MAX);
            huge.trim_between_refreshes();
            assert!(huge.contexts.is_empty());
        }

        #[test]
        fn multi_char_context_ignores_single_char_prefix_on_multi_char_word() {
            let mut key_single = encode_unicode("我们");
            key_single.extend_from_slice(&encode_unicode("小"));
            let mut key_two_prefix = encode_unicode("长城");
            key_two_prefix.extend_from_slice(&encode_unicode("文物"));
            let mut key_one_ctx_word = encode_unicode("吃");
            key_one_ctx_word.extend_from_slice(&encode_unicode("宵夜"));
            let mut key_one_char_word = encode_unicode("去吃");
            key_one_char_word.extend_from_slice(&encode_unicode("饭"));

            let bytes = build_gram_bytes(&[
                (&key_single, 137_013),
                (&key_two_prefix, 150_000),
                (&key_one_ctx_word, 136_740),
                (&key_one_char_word, 158_640),
            ]);
            let model = OctagramModel::from_bytes(bytes).unwrap();

            // 2-char context + 1st char of multi-char word should NOT grant collocation bonus.
            let women_ctx = model.prepare_context_history(&['我', '们']);
            let xiao_yinger = model.prepare_word("小婴儿");
            let women_score = model.score_prepared_word(&women_ctx, &xiao_yinger, false);
            assert!((women_score - yivacy_rules::octagram_defaults::NON_COLLOCATION_PENALTY).abs() < 1e-9, "got={women_score}");

            // 2-char context + 1-char whole word still scores full collocation.
            let quchi_ctx = model.prepare_context_history(&['去', '吃']);
            let fan_word = model.prepare_word("饭");
            assert!(
                (model.score_prepared_word(&quchi_ctx, &fan_word, false)
                    - (15.864 + yivacy_rules::octagram_defaults::COLLOCATION_PENALTY))
                    .abs()
                    < 1e-9
            );

            // 2-char context + 2-char prefix of longer word ("文物展") still scores full collocation.
            let changcheng_ctx = model.prepare_context_history(&['长', '城']);
            let wenwuzhan = model.prepare_word("文物展");
            assert!(
                (model.score_prepared_word(&changcheng_ctx, &wenwuzhan, false)
                    - (15.0 + yivacy_rules::octagram_defaults::COLLOCATION_PENALTY))
                    .abs()
                    < 1e-9
            );

            // 1-char context + 2-char word ("吃" + "宵夜") still scores full collocation.
            let chi_ctx = model.prepare_context_history(&['吃']);
            let xiaoye = model.prepare_word("宵夜");
            assert!(
                (model.score_prepared_word(&chi_ctx, &xiaoye, false)
                    - (13.674 + yivacy_rules::octagram_defaults::COLLOCATION_PENALTY))
                    .abs()
                    < 1e-9
            );

            // Context-only + rear split matches score_prepared_word and collocation upper bound holds.
            let mut rear_key = encode_unicode("宵夜");
            rear_key.push(b'$');
            let mut weak_rear_key = encode_unicode("弱尾");
            weak_rear_key.push(b'$');
            let split_model = OctagramModel::from_bytes(build_gram_bytes(&[
                (&key_one_ctx_word, 136_740),
                (&rear_key, 200_000),
                (&weak_rear_key, 10_000),
            ]))
            .unwrap();
            let split_ctx = split_model.prepare_context_history(&['吃']);
            let empty_ctx = split_model.prepare_context_history(&[]);
            assert!(!empty_ctx.has_live_context());
            assert!(split_ctx.has_live_context());
            assert_eq!(
                split_model.collocation_upper_bounds_q16(&empty_ctx, 2_560.0).any,
                0
            );
            let coll_upper = split_model.collocation_upper_bounds_q16(&split_ctx, 2_560.0).any;
            let xiaoye_word = split_model.prepare_word("宵夜");
            let weak_rear_word = split_model.prepare_word("弱尾");
            for (ctx, word) in [
                (&split_ctx, &xiaoye_word),
                (&split_ctx, &weak_rear_word),
                (&empty_ctx, &xiaoye_word),
                (&empty_ctx, &weak_rear_word),
            ] {
                let ctx_only = OctagramModel::score_prepared_word_context_in(
                    split_model.raw_array_view(),
                    ctx,
                    word,
                );
                let combined = match split_model.rear_score_raw(word) {
                    Some(rear) => ctx_only.max(rear),
                    None => ctx_only,
                };
                assert_eq!(combined, split_model.score_prepared_word(ctx, word, true));
                assert_eq!(ctx_only, split_model.score_prepared_word(ctx, word, false));
                let net_ctx = ((ctx_only - yivacy_rules::octagram_defaults::NON_COLLOCATION_PENALTY)
                    * 2_560.0)
                    .round() as i32;
                assert!(net_ctx <= coll_upper);
            }
        }

        #[test]
        fn collocation_upper_bounds_distinguish_weak_strong_empty_and_extreme_scales() {
            let mut key_ab = encode_unicode("甲");
            key_ab.extend_from_slice(&encode_unicode("乙"));
            let mut key_rear = encode_unicode("丙");
            key_rear.push(b'$');
            let model = OctagramModel::from_bytes(build_gram_bytes(&[
                (&key_ab, 200_000),
                (&key_rear, 250_000),
            ]))
            .unwrap();
            let q16 = yivacy_rules::octagram_defaults::Q16_PER_SCORE_POINT;

            // Empty / dead context has zero collocation bound.
            let empty_ctx = model.prepare_context_history(&[]);
            assert_eq!(
                model.collocation_upper_bounds_q16(&empty_ctx, q16),
                CollocationUpperQ16::default()
            );

            // Non-full 1-char live suffix ('丙甲' -> only '甲' is live) gets WEAK penalty for single-char words.
            let partial_live = model.prepare_context_history(&['丙', '甲']);
            let full_live = model.prepare_context_history(&['甲']);
            let partial_bounds = model.collocation_upper_bounds_q16(&partial_live, q16);
            let full_bounds = model.collocation_upper_bounds_q16(&full_live, q16);
            assert_eq!(partial_bounds, partial_live.collocation_bounds_q16());
            assert_eq!(full_bounds, full_live.collocation_bounds_q16());
            assert!(
                partial_bounds.single_char < full_bounds.single_char,
                "weak 1-char penalty bound ({}) should be tighter than strong ({})",
                partial_bounds.single_char,
                full_bounds.single_char
            );
            assert_eq!(partial_bounds.multi_char, full_bounds.multi_char);
            assert_eq!(
                partial_bounds.any,
                partial_bounds.single_char.max(partial_bounds.multi_char)
            );
            assert_eq!(
                full_bounds.any,
                full_bounds.single_char.max(full_bounds.multi_char)
            );

            // Actual score stays <= computed bound.
            let yi = model.prepare_word("乙");
            let yi_raw = OctagramModel::score_prepared_word_context_in(
                model.raw_array_view(),
                &partial_live,
                &yi,
            );
            let yi_q16 = ((yi_raw - yivacy_rules::octagram_defaults::NON_COLLOCATION_PENALTY)
                * q16)
                .round() as i32;
            assert!(yi_q16 <= partial_bounds.single_char);

            // Non-finite or negative scale falls back conservatively to i32::MAX.
            assert_eq!(
                model.collocation_upper_bounds_q16(&full_live, f64::NAN).any,
                i32::MAX
            );
            assert_eq!(
                model.collocation_upper_bounds_q16(&full_live, -1.0).any,
                i32::MAX
            );
        }
    };
    (prediction) => {
        use super::*;
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::Arc;
        use yivacy_rules::ranking_defaults::Q16_SCORE_UNIT;
        use yivacy_types::{ContextScoreSnapshot, LearningEvent, LearningSink};

        struct FakeSnapshot {
            scores: Vec<(String, i32)>,
            requested_limit: AtomicUsize,
        }

        impl ContextScoreSnapshot for FakeSnapshot {
            fn owner_id(&self) -> u64 {
                0
            }

            fn score_q16(&self, _previous_word: &str, _next_word: &str) -> i32 {
                0
            }

            fn predict_context_bigrams(
                &self,
                _left_context: &str,
                max_candidates: usize,
            ) -> Vec<(String, i32)> {
                self.requested_limit.store(max_candidates, Ordering::SeqCst);
                self.scores.iter().take(max_candidates).cloned().collect()
            }
        }

        struct FakeLearningSink {
            snapshot: Option<Arc<FakeSnapshot>>,
            snapshot_calls: AtomicUsize,
        }

        impl FakeLearningSink {
            fn new(scores: Option<Vec<(String, i32)>>) -> Self {
                Self {
                    snapshot: scores.map(|scores| {
                        Arc::new(FakeSnapshot {
                            scores,
                            requested_limit: AtomicUsize::new(0),
                        })
                    }),
                    snapshot_calls: AtomicUsize::new(0),
                }
            }

            fn requested_limit(&self) -> usize {
                self.snapshot
                    .as_ref()
                    .map_or(0, |snapshot| snapshot.requested_limit.load(Ordering::SeqCst))
            }
        }

        impl LearningSink for FakeLearningSink {
            fn record(&self, _event: LearningEvent) -> bool {
                false
            }

            fn context_score_snapshot(&self) -> Option<Arc<dyn ContextScoreSnapshot>> {
                self.snapshot_calls.fetch_add(1, Ordering::SeqCst);
                let snapshot = self.snapshot.as_ref()?;
                let snapshot: Arc<FakeSnapshot> = Arc::clone(snapshot);
                let snapshot: Arc<dyn ContextScoreSnapshot> = snapshot;
                Some(snapshot)
            }
        }

        #[test]
        fn predict_next_sources_handle_missing_unsupported_and_zero_limits() {
            let predicate = |text: &str, logit: f32| NextPrediction {
                text: text.to_owned(),
                logit,
            };
            let empty = NextPredictionSources {
                reranker: None,
                learning_sink: None,
            };
            assert_eq!(empty.predict_next("", 0).unwrap_err().code(), ErrorCode::UnsupportedPack);
            assert_eq!(empty.predict_next("今天天气", 4).unwrap_err().code(), ErrorCode::UnsupportedPack);

            let sink = FakeLearningSink::new(Some(vec![
                ("很".to_string(), Q16_SCORE_UNIT * 2),
                ("很好".to_string(), Q16_SCORE_UNIT),
            ]));
            let sources = NextPredictionSources {
                reranker: None,
                learning_sink: Some(&sink),
            };
            assert!(sources.predict_next("今天天气", 0).unwrap().is_empty());
            assert_eq!(sink.snapshot_calls.load(Ordering::SeqCst), 0);
            assert_eq!(sink.requested_limit(), 0);

            assert_eq!(
                sources.predict_next("今天天气", 2).unwrap(),
                vec![
                    predicate("很", bigram_log_score(Q16_SCORE_UNIT * 2)),
                    predicate("很好", bigram_log_score(Q16_SCORE_UNIT)),
                ]
            );
            assert_eq!(sink.snapshot_calls.load(Ordering::SeqCst), 1);
            assert_eq!(sink.requested_limit(), 2);

            let missing = FakeLearningSink::new(None);
            let sources = NextPredictionSources {
                reranker: None,
                learning_sink: Some(&missing),
            };
            assert!(sources.predict_next("今天天气", 4).unwrap().is_empty());
            assert_eq!(missing.snapshot_calls.load(Ordering::SeqCst), 1);
        }

        #[test]
        fn predictions_sort_fuse_bigrams_and_truncate() {
            let p = |text: &str, logit: f32| NextPrediction {
                text: text.to_owned(),
                logit,
            };
            let predictions = vec![
                CharPrediction { ch: '乙', logit: 1.0 },
                CharPrediction { ch: '甲', logit: 1.0 },
                CharPrediction { ch: '丙', logit: 0.5 },
            ];
            assert_eq!(char_predictions(predictions.clone(), 2), vec![p("乙", 1.0), p("甲", 1.0)]);
            assert!(char_predictions(predictions, 0).is_empty());

            let predictions = vec![
                CharPrediction { ch: '你', logit: 3.0 },
                CharPrediction { ch: '我', logit: 1.0 },
            ];
            let bonus = PREDICTION_USER_BIGRAM_ALPHA * bigram_log_score(Q16_SCORE_UNIT);
            assert_eq!(
                fuse_predictions(
                    predictions,
                    vec![
                        ("你好".to_string(), Q16_SCORE_UNIT),
                        ("很".to_string(), Q16_SCORE_UNIT),
                    ],
                    8,
                ),
                vec![
                    p("你好", 3.0 + bonus),
                    p("你", 3.0),
                    p("很", 1.0 + bonus),
                    p("我", 1.0),
                ]
            );

            // With an empty character pool, learned bigrams use the zero floor.
            assert_eq!(
                fuse_predictions(Vec::new(), vec![("龘好".to_string(), Q16_SCORE_UNIT)], 4),
                vec![p(
                    "龘好",
                    PREDICTION_USER_BIGRAM_ALPHA * bigram_log_score(Q16_SCORE_UNIT)
                )]
            );

            // A learned single character keeps its bigram bonus, and ties sort by text.
            assert_eq!(
                fuse_predictions(
                    vec![CharPrediction { ch: '好', logit: 1.0 }],
                    vec![("好".to_string(), Q16_SCORE_UNIT)],
                    8,
                ),
                vec![p("好", 1.0 + bonus)]
            );
            let tied = fuse_predictions(
                vec![
                    CharPrediction { ch: '甲', logit: 1.0 },
                    CharPrediction { ch: '乙', logit: 1.0 },
                ],
                vec![("乙".to_string(), 0)],
                8,
            );
            assert_eq!(tied.iter().map(|p| p.text.as_str()).collect::<Vec<_>>(), vec!["乙", "甲"]);
            assert_eq!(
                fuse_predictions(
                    vec![
                        CharPrediction { ch: '甲', logit: 1.0 },
                        CharPrediction { ch: '乙', logit: 1.0 },
                    ],
                    vec![("乙".to_string(), 0)],
                    1,
                )
                .len(),
                1
            );
        }
    };
}
