macro_rules! yivacy_tests {
    (scoring) => {
        use super::*;
        use crate::tests::{make_dict, tok, TestUserContext};
        use yivacy_lm::OctagramContextCache;
        use yivacy_types::LearnedWord;

        #[test]
        fn structural_bonus_requires_the_particle_reading() {
            for (word, code) in [
                ("的", "de"),
                ("地", "de"),
                ("得", "de"),
                ("了", "le"),
                ("着", "zhe"),
                ("过", "guo"),
            ] {
                assert_eq!(function_word_bonus_q16(word, code, false), 12_288);
                assert_eq!(function_word_bonus_q16(word, code, true), 8_192);
            }
            for (word, code) in [("地", "di"), ("得", "dei"), ("德国", "deguo"), ("能", "neng")] {
                assert_eq!(function_word_bonus_q16(word, code, false), 0);
            }
        }

        #[test]
        fn dictionary_scale_normalizes_prior_and_learned_anchor() {
            let dict = |heavy, light| {
                make_dict(&[
                    ("yi", "一", heavy, &["yi"]),
                    ("yi", "乙", light, &["yi"]),
                    ("yi", "〇", 0, &["yi"]),
                ])
            };
            let base_dict = dict(1_000, 10);
            let scaled_dict = dict(10_000, 100);
            let base_scale = DictionaryWeightScale::new(&base_dict);
            let scaled_scale = DictionaryWeightScale::new(&scaled_dict);

            assert_eq!(base_scale.score_q16(1_000), scaled_scale.score_q16(10_000));
            assert_eq!(base_scale.score_q16(10), scaled_scale.score_q16(100));
            assert!(base_scale.score_q16(10) > base_scale.score_q16(0));
            assert!(base_scale.score_q16(0) < 0);

            let zero_entry = base_dict
                .lookup("yi", usize::MAX)
                .into_iter()
                .find(|e| e.text() == "〇")
                .unwrap();
            let zero_meta = PreparedEntryMetadata::new(
                BeamEntry::Image(zero_entry),
                &BeamModelSettings::default_test(),
                None,
                0,
            );
            assert!(zero_meta.score_q16() < 0);

            // The anchor is the mean positive weight (505 and 5050), so it moves with
            // the corpus and the normalized score stays put across weight scales.
            assert_eq!(
                base_scale.learned_score_q16(),
                scaled_scale.learned_score_q16()
            );

            // A learned phrase starts above the zero-weight floor and below the
            // heaviest row, instead of at the very bottom of the corpus.
            assert!(base_scale.learned_score_q16() > base_scale.score_q16(0));
            assert!(base_scale.learned_score_q16() < base_scale.score_q16(1_000));

            // Equal usage on equal prior weight must rank identically: a learned phrase
            // and a dictionary row at the mean weight share one scale.
            assert_eq!(base_scale.learned_score_q16(), base_scale.score_q16(505));

            let learned = LearnedWord {
                code: "yi".into(),
                text: "一".into(),
                reading: vec!["yi".into()],
                preference_q16: 0,
                permanent: false,
            };
            let learned_meta = PreparedEntryMetadata::new(
                BeamEntry::Learned(&learned),
                &BeamModelSettings::for_dictionary(
                    &base_dict,
                    ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
                    ranking_defaults::BOUNDARY_PENALTY_UNITS,
                ),
                None,
                0,
            );
            assert_eq!(learned_meta.score_q16(), base_scale.learned_score_q16());
        }

        #[test]
        fn user_history_window_caches_windowed_scores_and_respects_penalties() {
            let mut ctx = TestUserContext {
                active: true,
                history_window: Some(1),
                ..Default::default()
            };
            ctx.bigrams.insert(("前".into(), "后".into()), 10_000);
            ctx.history_scores
                .insert((vec!["前".into()], "后".into()), 12_000);

            let dict = make_dict(&[("hou", "后", 100, &["hou"])]);
            let entry = dict.lookup("hou", 1).into_iter().next().unwrap();
            let settings = BeamModelSettings::new(100, 3, DictionaryWeightScale::default());
            let meta = PreparedEntryMetadata::new(BeamEntry::Image(entry), &settings, None, 0);

            let mut octagram_contexts = OctagramContextCache::with_default_limit();
            let mut cache = BeamScoreCache::new(&mut octagram_contexts);
            let history_a = HistorySnapshot::new(vec!["远A".into(), "前".into()]);
            let history_b = HistorySnapshot::new(vec!["远B".into(), "前".into()]);
            let weight_percent = settings.user_context_weight_percent();
            let entry = BeamEntry::Image(entry);
            let score_a = cache.user_score_q16_prepared(
                &ctx,
                &history_a.rank_key(&ctx),
                entry,
                weight_percent,
                &meta,
            );
            assert_eq!(score_a, 6_000);
            assert_eq!(cache.user_scores.len(), 1);

            let score_b = cache.user_score_q16_prepared(
                &ctx,
                &history_b.rank_key(&ctx),
                entry,
                weight_percent,
                &meta,
            );
            // Shares cached window entry despite different earlier token "远B".
            assert_eq!(cache.user_scores.len(), 1);
            assert_eq!(score_b, score_a);

            // Non-windowed scoring with distinct history preserves separate cache keys.
            let mut unwindowed_ctx = TestUserContext {
                active: true,
                history_window: None,
                ..Default::default()
            };
            unwindowed_ctx
                .bigrams
                .insert(("前".into(), "后".into()), 10_000);
            let history_a2 = HistorySnapshot::new(vec!["远A".into(), "前".into()]);
            let history_b2 = HistorySnapshot::new(vec!["远B".into(), "前".into()]);
            for history in [&history_a2, &history_b2] {
                let _ = cache.user_score_q16_prepared(
                    &unwindowed_ctx,
                    &history.rank_key(&unwindowed_ctx),
                    entry,
                    weight_percent,
                    &meta,
                );
            }
            assert_eq!(cache.user_scores.len(), 3);
        }

        #[test]
        fn octagram_context_merges_into_root_words_without_entering_user_history() {
            assert_eq!(
                resolve_initial_octagram_words(&[], "喜欢"),
                ("".into(), "喜欢".into())
            );
            assert_eq!(
                resolve_initial_octagram_words(&[tok("chi", "吃", &["chi"])], "喜欢"),
                ("喜欢".into(), "吃".into())
            );
            assert_eq!(
                resolve_initial_octagram_words(
                    &[tok("zhen", "真", &["zhen"]), tok("hao", "好", &["hao"])],
                    "今天"
                ),
                ("今天真".into(), "好".into())
            );
            assert_eq!(
                resolve_initial_octagram_words(
                    &[
                        tok("jintian", "今天", &["jin", "tian"]),
                        tok("tianqi", "天气", &["tian", "qi"])
                    ],
                    "前文"
                ),
                ("前文今天".into(), "天气".into())
            );
            assert_eq!(
                resolve_initial_octagram_words(
                    &[
                        tok("jintiantianqi", "今天天气", &["jin", "tian", "tian", "qi"]),
                        tok("zhenhao", "真好", &["zhen", "hao"])
                    ],
                    "前文"
                ),
                ("今天天气".into(), "真好".into())
            );
        }
    };
}
