macro_rules! yivacy_tests {
    (ranking) => {
        use super::merge::rank_final_candidates;
        use super::policy::{promote_exact_ascii_words, CandidateRole};
        use super::*;
        use crate::analysis::SegmentationAnalysis;
        use crate::recall::candidate_order;
        use crate::scoring::resolve_initial_octagram_words;
        use crate::tests::{build_gram_bytes, make_dict};
        use yivacy_lm::{encode_unicode, OctagramModel};

        #[test]
        fn prefix_preference_uses_the_decoded_reading() {
            let mut model = crate::tests::TestUserContext::default();
            model.phrase_bonuses.insert(("de".into(), "得".into()), 100);
            let candidate = Candidate {
                id: 0,
                text: "得".into(),
                consumed_code_len: 2,
                code: "de".into(),
                source: CandidateSource::Dictionary,
                score_q16: 0,
                attributes: vec![],
                annotation: None,
            };
            let preferred = |reading| {
                let tokens = [crate::tests::tok("de", "得", &[reading])];
                candidate_has_learning_preference(&candidate, Some(&tokens), Some(&model))
            };
            assert!(!preferred("dei"));
            assert!(preferred("de"));
        }

        #[test]
        fn rank_final_candidates_deduplicates_sorts_and_limits_corrections() {
            let mut candidates = vec![
                Candidate {
                    id: 0,
                    text: "你好".into(),
                    consumed_code_len: 5,
                    code: "nihao".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 500,
                    attributes: vec![],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "你好".into(),
                    consumed_code_len: 5,
                    code: "nihao".into(),
                    source: CandidateSource::Generated,
                    score_q16: 900,
                    attributes: vec![CandidateAttribute::User],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "泥好".into(),
                    consumed_code_len: 5,
                    code: "njhao".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 850,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "尼好".into(),
                    consumed_code_len: 5,
                    code: "njhao".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 820,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "倪好".into(),
                    consumed_code_len: 5,
                    code: "njhao".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 790,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "呢好".into(),
                    consumed_code_len: 5,
                    code: "njhao".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 760,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "腻好".into(),
                    consumed_code_len: 5,
                    code: "njhao".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 750,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "拟好".into(),
                    consumed_code_len: 5,
                    code: "nihao".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 700,
                    attributes: vec![],
                    annotation: None,
                },
            ];
            candidates.extend((0..20).map(|index| Candidate {
                id: 0,
                text: format!("补{index}好"),
                consumed_code_len: 5,
                code: "njhao".into(),
                source: CandidateSource::Dictionary,
                score_q16: 800 - index,
                attributes: vec![CandidateAttribute::Correction],
                annotation: None,
            }));
            for (text, score_q16) in [("泥", 870), ("倪", 730)] {
                candidates.push(Candidate {
                    id: 0,
                    text: text.into(),
                    consumed_code_len: 5,
                    code: "njhao".into(),
                    source: CandidateSource::Dictionary,
                    score_q16,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                });
            }
            let ranked = rank_final_candidates(candidates, "nihao");
            let nihao = ranked.iter().find(|c| c.text == "你好").unwrap();
            assert_eq!(ranked.iter().filter(|c| c.text == "你好").count(), 1);
            assert_eq!(nihao.score_q16, 900);
            assert_eq!(
                ranked
                    .iter()
                    .filter(|c| c.is_correction() && !yivacy_types::is_single_candidate_char(&c.text))
                    .count(),
                yivacy_rules::decoder_defaults::MAX_CORRECTION_CANDIDATES
            );
            assert!(ranked.iter().any(|c| c.text == "泥好"));
            assert!(!ranked.iter().any(|c| c.text == "腻好"));
            assert!(ranked.iter().any(|c| c.text == "泥"));
            assert!(ranked.iter().any(|c| c.text == "倪"));
            assert!(candidate_order(&ranked[0], &ranked[1]).is_le());
        }

        #[test]
        fn full_spelling_precedes_a_higher_scored_abbreviation() {
            let dict = make_dict(&[
                ("huichao", "回潮", 100, &["hui", "chao"]),
                ("huichihao", "会吃好", 90_000, &["hui", "chi", "hao"]),
            ]);
            let ranked = crate::refresh::refresh(
                &dict,
                None,
                None,
                None,
                &crate::refresh::CandidateInput {
                    code: "huichao",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &Default::default(),
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(ranked.candidates[0].0.text, "回潮");
            assert!(ranked.candidates.iter().any(|entry| {
                entry.0.text == "会吃好" && entry.0.is_abbreviation()
            }));
        }

        #[test]
        fn rank_final_candidates_caps_corrections_below_best_full_spelling_candidate_only_when_present() {
            let with_exact = vec![
                Candidate {
                    id: 0,
                    text: "平替".into(),
                    consumed_code_len: 6,
                    code: "pingti".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: -105_000,
                    attributes: vec![],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "平日".into(),
                    consumed_code_len: 6,
                    code: "pingri".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: -90_000,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                },
            ];
            let ranked_exact = rank_final_candidates(with_exact, "pingti");
            assert_eq!(ranked_exact[0].text, "平替");
            assert_eq!(ranked_exact[1].text, "平日");
            assert!(ranked_exact[1].score_q16 < ranked_exact[0].score_q16);

            let typo_only = vec![
                Candidate {
                    id: 0,
                    text: "明天".into(),
                    consumed_code_len: 8,
                    code: "mingtian".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: -50_000,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "米天".into(),
                    consumed_code_len: 8,
                    code: "migntian".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: -120_000,
                    attributes: vec![CandidateAttribute::Abbreviation],
                    annotation: None,
                },
            ];
            let ranked_typo = rank_final_candidates(typo_only, "migntian");
            assert_eq!(ranked_typo[0].text, "明天");
            assert_eq!(ranked_typo[0].score_q16, -50_000);
        }

        #[test]
        fn exact_ascii_reservation_keeps_chinese_first_and_promotes_english_onto_page_one() {
            let make_candidate = |text: String, code: &str, score_q16: i32, role: CandidateRole| {
                (
                    Candidate {
                        id: 0,
                        text,
                        consumed_code_len: code.len() as u16,
                        code: code.into(),
                        source: CandidateSource::Dictionary,
                        score_q16,
                        attributes: vec![],
                        annotation: None,
                    },
                    role,
                )
            };
            let mut arranged: Vec<_> = (0..8)
                .map(|i| {
                    make_candidate(
                        format!("中文词{i}"),
                        "make",
                        5_000 - i * 100,
                        CandidateRole::ExactWord,
                    )
                })
                .collect();
            arranged.push(make_candidate("make".into(), "make", 100, CandidateRole::ExactWord));
            arranged.push(make_candidate("Make".into(), "make", 50, CandidateRole::ExactWord));

            promote_exact_ascii_words(&mut arranged, 5, 4, 2, |candidate| candidate);
            let front: Vec<_> = arranged[..5].iter().map(|(c, _)| c.text.as_str()).collect();
            assert_eq!(front, vec!["中文词0", "中文词1", "中文词2", "make", "Make"]);
            let tail: Vec<_> = arranged[5..].iter().map(|(c, _)| c.text.as_str()).collect();
            assert_eq!(
                tail,
                vec!["中文词3", "中文词4", "中文词5", "中文词6", "中文词7"]
            );

            let mut single_syl: Vec<_> = (0..6)
                .map(|i| {
                    make_candidate(
                        format!("字{i}"),
                        "ai",
                        5_000 - i * 100,
                        CandidateRole::SingleChar,
                    )
                })
                .collect();
            for (text, score) in [("AI", 200), ("ai", 100)] {
                single_syl.push(make_candidate(text.into(), "ai", score, CandidateRole::ExactWord));
            }
            promote_exact_ascii_words(&mut single_syl, 5, 2, 1, |candidate| candidate);
            let single_front: Vec<_> = single_syl[..5]
                .iter()
                .map(|(c, _)| c.text.as_str())
                .collect();
            assert_eq!(single_front, vec!["字0", "字1", "字2", "字3", "AI"]);
        }

        #[test]
        fn rank_final_candidates_normalizes_separated_exact_word_and_uses_it_for_correction_gating() {
            let candidates = vec![
                Candidate {
                    id: 0,
                    text: "西安".into(),
                    consumed_code_len: 5,
                    code: "xian".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 100_000,
                    attributes: vec![],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "希安".into(),
                    consumed_code_len: 5,
                    code: "xi'an".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 200,
                    attributes: vec![],
                    annotation: None,
                },
                Candidate {
                    id: 0,
                    text: "西安错".into(),
                    consumed_code_len: 5,
                    code: "xi'na".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 400,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                },
            ];
            let ranked = rank_final_candidates(candidates, "xi'an");
            let xian = ranked.iter().find(|c| c.text == "西安").unwrap();
            assert_eq!(xian.code, "xi'an");
            assert!(
                !ranked.iter().any(|c| c.text == "西安错"),
                "exact single-token candidate must participate in ordinary_best and gate weak correction: {ranked:?}"
            );
        }

        #[test]
        fn prefix_score_bounds_stays_active_with_initial_octagram_context() {
            let mut key = encode_unicode("中国");
            key.extend_from_slice(&encode_unicode("人"));
            let model = OctagramModel::from_bytes(build_gram_bytes(&[(&key, 80_000)])).unwrap();
            let dict = make_dict(&[("ren", "人", 5_000, &["ren"])]);
            let analysis = SegmentationAnalysis::new(&dict, "re", 0);
            let model_settings = BeamModelSettings::for_dictionary(&dict, 100, 32);
            let scoring = BeamScoringContext {
                octagram: Some(&model),
                initial_context: &[],
                octagram_context: "中国",
                user_context_word: None,
                user_context: None,
            };
            let ranker = CandidateRanker::new(
                &dict,
                &analysis,
                &model_settings,
                scoring,
                None,
                "re",
                false,
            );
            let bounds = ranker
                .prefix_score_bounds()
                .expect("initial Octagram context must keep prefix_score_bounds active");
            assert!(bounds.context_adjustment_upper_q16 > 0);
        }

        #[test]
        fn root_context_takes_octagram_words_from_committed_text_but_history_from_tokens() {
            let dict = make_dict(&[("chi", "吃", 5_000, &["chi"])]);
            let analysis = SegmentationAnalysis::new(&dict, "ch", 0);
            let model_settings = BeamModelSettings::for_dictionary(&dict, 100, 32);
            let committed = [yivacy_types::LearningToken {
                code: "chi".into(),
                text: "吃".into(),
                reading: vec!["chi".into()],
            }];
            let scoring = BeamScoringContext {
                octagram: None,
                initial_context: &committed,
                octagram_context: "喜欢",
                user_context_word: None,
                user_context: None,
            };
            let ranker =
                CandidateRanker::new(&dict, &analysis, &model_settings, scoring, None, "ch", false);

            // The trailing Octagram context word comes from the composition, the
            // preceding one from the last committed token.
            let (previous, last) = resolve_initial_octagram_words(
                ranker.scoring.initial_context,
                ranker.scoring.octagram_context,
            );
            assert_eq!(previous, "喜欢");
            assert_eq!(last, "吃");
            // Session history carries committed token text only, never the
            // composition's Octagram context.
            assert_eq!(ranker.root_history.tokens, ["吃".to_owned()].into());
        }

        #[test]
        fn composed_prefix_partial_candidate_is_synthesized_at_front_of_partial_section() {
            let dict = make_dict(&[
                ("jintian", "今天", 10_000, &["jin", "tian"] as &[&str]),
                ("tianqi", "天气", 10_000, &["tian", "qi"]),
                ("zhen", "真", 5_000, &["zhen"]),
                ("hao", "好", 10_000, &["hao"]),
                ("hao", "号", 5_000, &["hao"]),
            ]);
            let run = |code: &str| {
                crate::refresh::refresh(
                    &dict,
                    None,
                    None,
                    None,
                    &crate::refresh::CandidateInput {
                        code,
                        context: &[],
                        octagram_context: "",
                        user_context_word: None,
                        reranker_context: "".into(),
                        prior_utf16_len: 0,
                        parameters: &Default::default(),
                        previous_cache: None,
                        cancellation: None,
                    },
                    None,
                )
                .unwrap()
                .unwrap()
            };

            let plain = run("jintiantianqizhenhao");
            assert_eq!(plain.candidates[0].0.text, "今天天气真好");
            let prefix_idx = plain
                .candidates
                .iter()
                .position(|(candidate, _)| candidate.text == "今天天气真")
                .expect("expected synthesized composed prefix candidate");
            let (prefix_candidate, prefix_meta) = &plain.candidates[prefix_idx];
            assert_eq!(prefix_candidate.consumed_code_len, 17);
            assert_eq!(prefix_candidate.code, "jintiantianqizhen");
            assert_eq!(
                prefix_meta
                    .token_path
                    .iter()
                    .map(|token| (token.text.as_str(), token.code.as_str()))
                    .collect::<Vec<_>>(),
                vec![("今天", "jintian"), ("天气", "tianqi"), ("真", "zhen")]
            );
            let first_partial_idx = plain
                .candidates
                .iter()
                .position(|(candidate, _)| {
                    usize::from(candidate.consumed_code_len) < 20
                        && !yivacy_types::is_single_candidate_char(&candidate.text)
                        && !candidate.is_correction()
                })
                .unwrap();
            assert_eq!(prefix_idx, first_partial_idx);

            let separated = run("jin'tian'tian'qi'zhen'hao");
            assert_eq!(separated.candidates[0].0.text, "今天天气真好");
            let sep_idx = separated
                .candidates
                .iter()
                .position(|(candidate, _)| candidate.text == "今天天气真")
                .expect("expected synthesized composed prefix candidate for apostrophe-separated code");
            assert_eq!(separated.candidates[sep_idx].0.consumed_code_len, 22);
            assert_eq!(
                separated.candidates[sep_idx]
                    .1
                    .token_path
                    .iter()
                    .map(|token| token.text.as_str())
                    .collect::<Vec<_>>(),
                vec!["今天", "天气", "真"]
            );
        }

        fn merge_candidate(text: &str, code: &str, score_q16: i32) -> Candidate {
            Candidate {
                id: 0,
                text: text.to_owned(),
                consumed_code_len: text.chars().count() as u16,
                code: code.to_owned(),
                source: CandidateSource::Dictionary,
                score_q16,
                attributes: Vec::new(),
                annotation: None,
            }
        }

        #[test]
        fn merge_keeps_one_sources_fields_after_the_winner_is_chosen() {
            let mut incumbent = RankedEntry::recalled(
                merge_candidate("甲乙", "jia", 500),
                Some(7),
                CandidateMatchKind::FullSpelling,
            );
            incumbent.lookup_code = Some("jia-alt".to_owned());
            incumbent.token_path = vec![crate::tests::tok("jia", "甲乙", &["jia"])];
            incumbent.is_prefix_completion = true;
            let incoming = RankedEntry::decoded(
                merge_candidate("甲乙", "yi", 100),
                CandidateMatchKind::Abbreviation,
                vec![crate::tests::tok("yi", "甲乙", &["yi"])],
                true,
                true,
            );
            let merged = merge_regular_and_corrections(
                vec![incoming.clone(), incumbent.clone()],
                "jia",
                "jia",
                0,
                None,
                false,
                None,
            );
            assert_eq!(merged.len(), 1);
            let entry = &merged[0];
            assert_eq!(entry.candidate.score_q16, 500);
            assert_eq!(entry.key_id, Some(7));
            assert_eq!(entry.lookup_code.as_deref(), Some("jia-alt"));
            assert_eq!(entry.match_kind, CandidateMatchKind::FullSpelling);
            assert_eq!(entry.token_path[0].code, "jia");
            assert!(!entry.uses_penalized_embedded_literal);
            assert!(!entry.has_reservable_embedded_ascii);
            assert!(entry.is_prefix_completion);

            let better_incoming = RankedEntry::decoded(
                merge_candidate("甲乙", "yi", 900),
                CandidateMatchKind::Abbreviation,
                vec![crate::tests::tok("yi", "甲乙", &["yi"])],
                true,
                true,
            );
            let merged = merge_regular_and_corrections(
                vec![incumbent, better_incoming],
                "jia",
                "jia",
                0,
                None,
                false,
                None,
            );
            assert_eq!(merged.len(), 1);
            let entry = &merged[0];
            assert_eq!(entry.candidate.score_q16, 900);
            assert_eq!(entry.key_id, None);
            assert_eq!(entry.lookup_code, None);
            assert_eq!(entry.match_kind, CandidateMatchKind::Abbreviation);
            assert_eq!(entry.token_path[0].code, "yi");
            assert!(entry.uses_penalized_embedded_literal);
            assert!(entry.has_reservable_embedded_ascii);
            assert!(entry.is_prefix_completion);
        }

        #[test]
        fn merge_only_backfills_a_matching_reading_into_a_pathless_winner() {
            let dict = make_dict(&[(
                "fupinxiangying",
                "幅频响应",
                1000,
                &["fu", "pin", "xiang", "ying"] as &[&str],
            )]);
            let key_id = dict
                .resolve_edge_key_id(
                    "fupinxiangying",
                    Some(&[
                        "fu".to_owned(),
                        "pin".to_owned(),
                        "xiang".to_owned(),
                        "ying".to_owned(),
                    ]),
                )
                .expect("dictionary key should exist");
            let winner = RankedEntry::recalled(
                merge_candidate("幅频响应", "fupinxiangying", 500),
                Some(key_id),
                CandidateMatchKind::FullSpelling,
            );
            let matching = RankedEntry::decoded(
                merge_candidate("幅频响应", "fupinxiangying", 100),
                CandidateMatchKind::Abbreviation,
                vec![
                    crate::tests::tok("fupin", "幅频", &["fu", "pin"]),
                    crate::tests::tok("xiangying", "响应", &["xiang", "ying"]),
                ],
                true,
                true,
            );
            let merged = merge_regular_and_corrections(
                vec![matching, winner.clone()],
                "fupinxiangying",
                "fupinxiangying",
                0,
                None,
                false,
                Some(&dict),
            );
            assert_eq!(merged.len(), 1);
            let entry = &merged[0];
            assert_eq!(entry.candidate.score_q16, 500);
            assert_eq!(entry.match_kind, CandidateMatchKind::FullSpelling);
            assert_eq!(entry.key_id, Some(key_id));
            assert_eq!(entry.lookup_code, None);
            assert_eq!(entry.token_path.len(), 2);
            assert_eq!(
                entry.token_path[1].reading,
                vec!["xiang".to_owned(), "ying".to_owned()]
            );
            assert!(!entry.uses_penalized_embedded_literal);
            assert!(!entry.has_reservable_embedded_ascii);

            let mismatched = RankedEntry::decoded(
                merge_candidate("幅频响应", "fupinxiangying", 100),
                CandidateMatchKind::Abbreviation,
                vec![
                    crate::tests::tok("fupin", "幅频", &["fu", "pin"]),
                    crate::tests::tok("xiangying", "响应", &["xiang", "yin"]),
                ],
                true,
                true,
            );
            let merged = merge_regular_and_corrections(
                vec![mismatched, winner],
                "fupinxiangying",
                "fupinxiangying",
                0,
                None,
                false,
                Some(&dict),
            );
            assert_eq!(merged.len(), 1);
            assert!(merged[0].token_path.is_empty());
        }
    };
    (rerank) => {
        use super::*;
        #[cfg(feature = "neural-reranker")]
        use std::path::{Path, PathBuf};
        #[cfg(feature = "neural-reranker")]
        use std::sync::Arc;
        #[cfg(feature = "neural-reranker")]
        use yivacy_dict::{DictionaryEntry, MemoryDictionary};
        #[cfg(feature = "neural-reranker")]
        use yivacy_lm::NeuralReranker;
        #[cfg(feature = "neural-reranker")]
        use yivacy_rules::EngineParameters;
        #[cfg(feature = "neural-reranker")]
        use yivacy_types::{Candidate, CandidateAttribute, CandidateSource};

        #[test]
        fn correction_reservation_preserves_first_and_batch_size() {
            assert_eq!(
                variant_slots(0..20, 8, |&index| index == 17),
                [0, 1, 2, 3, 4, 5, 6, 17]
            );
            assert_eq!(
                variant_slots(0..20, 6, |&index| index == 2),
                [0, 1, 2, 3, 4, 5]
            );
        }

        #[test]
        fn lexical_scoring_limits_and_roles() {
            let (limit, character) = lexical_scoring(1, 20).unwrap();
            assert_eq!(limit, 32);
            assert!(character.accepts_lexical_role(CandidateRole::SingleChar));
            assert!(!character.accepts_lexical_role(CandidateRole::ExactWord));
            for count in 2..=4 {
                let (limit, linear) = lexical_scoring(count, 20).unwrap();
                assert_eq!(limit, 8);
                assert_eq!(lexical_scoring(count, 3), Some((3, linear)));
                assert!(linear.accepts_lexical_role(CandidateRole::ExactWord));
                assert!(linear.accepts_lexical_role(CandidateRole::ComposedSentence));
                assert!(!linear.accepts_lexical_role(CandidateRole::PartialWord));
            }
            assert_eq!(lexical_scoring(5, 20), None);
            assert_eq!(MAX_RERANK_VARIANT_WORDS, 16);
        }

        #[test]
        fn relaxed_junk_sentence_margin_admits_the_composed_candidate() {
            use crate::analysis::{CandidateMatchKind, SegmentationAnalysis};
            use crate::ranking::{CandidateRanker, RankedEntry};
            use crate::scoring::{BeamModelSettings, BeamScoringContext};
            use crate::tests::{make_dict, TestUserContext};
            use yivacy_types::{Candidate, CandidateSource};

            let dict = make_dict(&[
                ("ti", "题", 5_000, &["ti"]),
                ("ce", "册", 5_000, &["ce"]),
            ]);
            let analysis = SegmentationAnalysis::new(&dict, "tice", 0);
            let model_settings = BeamModelSettings::for_dictionary(&dict, 100, 32);
            let user_context = TestUserContext {
                active: true,
                ..Default::default()
            };
            let scoring = BeamScoringContext {
                octagram: None,
                initial_context: &[],
                octagram_context: "",
                user_context_word: None,
                user_context: Some(&user_context),
            };
            let ranker = CandidateRanker::new(
                &dict,
                &analysis,
                &model_settings,
                scoring,
                None,
                "tice",
                false,
            );
            let candidate = |text: &str, score_q16: i32| Candidate {
                id: 0,
                text: text.into(),
                consumed_code_len: 4,
                code: "tice".into(),
                source: CandidateSource::Dictionary,
                score_q16,
                attributes: vec![],
                annotation: None,
            };
            let exact = RankedEntry::recalled(
                candidate("体测", -78_479),
                None,
                CandidateMatchKind::FullSpelling,
            );
            let composed = RankedEntry::decoded(
                candidate("题册", -156_022),
                CandidateMatchKind::FullSpelling,
                vec![
                    crate::tests::tok("ti", "题", &["ti"]),
                    crate::tests::tok("ce", "册", &["ce"]),
                ],
                false,
                false,
            );

            let (retained, _) = ranker.apply_bucket_quotas(vec![exact, composed], None, false);
            assert!(
                retained
                    .iter()
                    .any(|(entry, role)| entry.candidate.text == "题册"
                        && *role == CandidateRole::ComposedSentence),
                "a sentence 97,543 Q16 below the best exact word must survive the relaxed margin"
            );
        }

        #[test]
        fn post_rerank_trim_limits_only_reranked_sentences_and_protects_top_ranks() {
            use crate::analysis::{CandidateMatchKind, SegmentationAnalysis};
            use crate::ranking::{CandidateRanker, RankedEntry};
            use crate::scoring::{BeamModelSettings, BeamScoringContext};
            use crate::tests::make_dict;
            use yivacy_types::{Candidate, CandidateAttribute, CandidateSource};

            let dict = make_dict(&[
                ("ni", "你", 5_000, &["ni"]),
                ("hao", "好", 5_000, &["hao"]),
                ("ma", "吗", 5_000, &["ma"]),
            ]);
            let analysis = SegmentationAnalysis::new(&dict, "nihaoma", 0);
            let model_settings = BeamModelSettings::for_dictionary(&dict, 100, 32);
            let scoring = BeamScoringContext {
                octagram: None,
                initial_context: &[],
                octagram_context: "",
                user_context_word: None,
                user_context: None,
            };
            let ranker = CandidateRanker::new(
                &dict,
                &analysis,
                &model_settings,
                scoring,
                None,
                "nihaoma",
                false,
            );
            let make_entry = |text: String, onnx: bool| {
                let attributes = if onnx {
                    vec![CandidateAttribute::Onnx]
                } else {
                    Vec::new()
                };
                RankedEntry::decoded(
                    Candidate {
                        id: 0,
                        text,
                        consumed_code_len: 7,
                        code: "nihaoma".into(),
                        source: CandidateSource::Dictionary,
                        score_q16: 0,
                        attributes,
                        annotation: None,
                    },
                    CandidateMatchKind::FullSpelling,
                    vec![
                        crate::tests::tok("ni", "你", &["ni"]),
                        crate::tests::tok("hao", "好", &["hao"]),
                    ],
                    false,
                    false,
                )
            };
            let character = |index: u32| char::from_u32(0x4e00 + index).expect("valid CJK scalar");
            let mut ranked: Vec<_> = (0..15)
                .map(|index| {
                    make_entry(
                        format!("你{}吗{}", character(index), character(index + 32)),
                        true,
                    )
                })
                .collect();
            // Only the first two same-stem sentences survive. Do not spend a
            // third reserved slot on a protected entry that stem dedup rejects.
            let protected = ["今天天气", "今天天晴", "今天天阴"].map(String::from);
            ranked.extend(protected.iter().cloned().map(|text| make_entry(text, true)));
            ranked.extend((15..18).map(|index| {
                make_entry(
                    format!("你{}吗{}", character(index), character(index + 32)),
                    false,
                )
            }));
            ranker.trim_reranked_sentences(&mut ranked, 12, &protected);

            let reranked_count = ranked
                .iter()
                .filter(|entry| entry.candidate.has_attribute(CandidateAttribute::Onnx))
                .count();
            let unreranked_count = ranked
                .iter()
                .filter(|entry| !entry.candidate.has_attribute(CandidateAttribute::Onnx))
                .count();
            assert_eq!(reranked_count, 12, "reranked sentence quota");
            assert_eq!(unreranked_count, 3, "unreranked pagination tail");
            for text in &protected[..2] {
                assert!(
                    ranked.iter().any(|entry| &entry.candidate.text == text),
                    "protected sentence {text} must survive beyond the ordinary quota"
                );
            }
            assert!(!ranked.iter().any(|entry| entry.candidate.text == protected[2]));
        }

        #[cfg(feature = "neural-reranker")]
        fn repo_root() -> PathBuf {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../..")
                .canonicalize()
                .expect("repo root should resolve")
        }

        #[cfg(feature = "neural-reranker")]
        fn open_test_reranker() -> NeuralReranker {
            let root = repo_root();
            let dir = root.join("assets/reranker");
            let dylib = std::env::var_os("ORT_DYLIB_PATH")
                .map(PathBuf::from)
                .filter(|path| path.is_file())
                .or_else(|| {
                    let staged = root.join("build/onnxruntime/onnxruntime.dll");
                    staged.is_file().then_some(staged)
                });
            NeuralReranker::open_from_bytes(
                &std::fs::read(dir.join("yivacyime_lm_v3.int8.onnx")).unwrap(),
                &std::fs::read(dir.join("tokenizer.json")).unwrap(),
                &std::fs::read(root.join("tests/fixtures/reranker-linear.json")).unwrap(),
                dylib.as_deref(),
            )
            .expect("bundled reranker should open")
        }

        #[cfg(feature = "neural-reranker")]
        #[test]
        fn permute_selected_in_place_handles_cycles_and_identity() {
            let mut items = ["a", "b", "c", "d", "e", "f"];
            // Indices 1, 2, 4, 5 undergo: two disjoint swaps / 3-cycle + fixed.
            permute_selected_in_place(&mut items, &[1, 2, 4, 5], &[2, 0, 1, 3]);
            assert_eq!(items, ["a", "e", "b", "d", "c", "f"]);

            let mut identity = [10, 20, 30];
            permute_selected_in_place(&mut identity, &[0, 2], &[0, 1]);
            assert_eq!(identity, [10, 20, 30]);
        }

        #[cfg(feature = "neural-reranker")]
        #[test]
        fn long_rerank_respects_total_batch_limit_for_exact_words() {
            let reranker = open_test_reranker();
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("今天天气", ["jin", "tian", "tian", "qi"], 100_000),
                DictionaryEntry::from_syllables("金田天气", ["jin", "tian", "tian", "qi"], 99_000),
                DictionaryEntry::from_syllables("津田天气", ["jin", "tian", "tian", "qi"], 98_000),
            ]);
            let mut params = EngineParameters::default();
            params.reranker.max_candidates = 2;
            let result = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "jintiantianqi",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &Arc::new(params),
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(result.candidates.len(), 3);
            assert_eq!(
                result
                    .candidates
                    .iter()
                    .filter(|(candidate, _)| candidate.has_attribute(CandidateAttribute::Onnx))
                    .count(),
                2
            );
        }

        #[cfg(feature = "neural-reranker")]
        #[test]
        fn reranker_keeps_two_best_stem_variants() {
            let reranker = open_test_reranker();
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 90_000),
                DictionaryEntry::from_syllables("天气", ["tian", "qi"], 90_000),
                DictionaryEntry::from_syllables("真豪", ["zhen", "hao"], 120_000),
                DictionaryEntry::from_syllables("真好", ["zhen", "hao"], 90_000),
                DictionaryEntry::from_syllables("真浩", ["zhen", "hao"], 60_000),
            ]);
            let run = |reranker: Option<&NeuralReranker>, params: &Arc<EngineParameters>| {
                crate::refresh::refresh(
                    &dict,
                    None,
                    reranker,
                    None,
                    &crate::refresh::CandidateInput {
                        code: "jintiantianqizhenhao",
                        context: &[],
                        octagram_context: "",
                        user_context_word: None,
                        reranker_context: "".into(),
                        prior_utf16_len: 0,
                        parameters: params,
                        previous_cache: None,
                        cancellation: None,
                    },
                    None,
                )
                .unwrap()
                .unwrap()
            };

            let default_params = Arc::new(EngineParameters::default());
            let baseline = run(None, &default_params);
            assert_eq!(baseline.candidates[0].0.text, "今天天气真豪");
            let tails: Vec<_> = baseline.candidates.iter()
                .map(|entry| entry.0.text.as_str())
                .filter(|text| text.starts_with("今天天气真"))
                .collect();
            assert_eq!(tails, ["今天天气真豪", "今天天气真好"]);

            // Check both the default cap and a tight cap (max_candidates <= sentence_limit)
            // so post-rerank stem deduplication runs regardless of max_candidates.
            let mut tight = EngineParameters::default();
            tight.reranker.max_candidates = 2;
            for params in [default_params, Arc::new(tight)] {
                let reranked = run(Some(&reranker), &params);
                assert_eq!(reranked.candidates[0].0.text, "今天天气真好");
                assert!(reranked.candidates[0]
                    .0
                    .has_attribute(CandidateAttribute::Onnx));

                let sentences: Vec<&str> = reranked
                    .candidates
                    .iter()
                    .filter(|entry| {
                        entry.0.consumed_code_len == 20
                            && entry.0.text.chars().count() == 6
                    })
                    .map(|entry| entry.0.text.as_str())
                    .collect();
                assert!(
                    sentences.len()
                        <= yivacy_rules::decoder_defaults::MAX_LONG_SENTENCE_CANDIDATES,
                    "sentence limit exceeded: {sentences:?}"
                );
                assert_eq!(
                    sentences.iter().filter(|text| text.starts_with("今天天气真")).count(),
                    2,
                    "{sentences:?}"
                );
            }
        }

        #[cfg(feature = "neural-reranker")]
        #[test]
        fn variant_rerank_scores_unsupported_slot_zero_candidates() {
            let reranker = open_test_reranker();
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("覅查结果", ["zhi", "liang", "jian", "du"], 120_000),
                DictionaryEntry::from_syllables("质量监督", ["zhi", "liang", "jian", "du"], 90_000),
            ]);
            let params = Arc::new(EngineParameters::default());
            let out = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "zljd",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(out.candidates[0].0.text, "质量监督");
            let unsupported = out
                .candidates
                .iter()
                .find(|entry| entry.0.text == "覅查结果")
                .expect("unsupported abbreviation candidate should remain visible");
            assert!(
                unsupported.0.has_attribute(CandidateAttribute::Onnx),
                "slot-0 unsupported candidate must participate in reranking"
            );
        }

        #[cfg(feature = "neural-reranker")]
        #[test]
        fn four_character_compositions_require_left_context() {
            let reranker = open_test_reranker();
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("今田", ["jin", "tian"], 100_000),
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 95_000),
                DictionaryEntry::from_syllables("天起", ["tian", "qi"], 100_000),
                DictionaryEntry::from_syllables("天气", ["tian", "qi"], 95_000),
            ]);
            let mut parameters = EngineParameters::default();
            parameters.reranker.context_enabled = true;
            parameters.reranker.min_code_len = 16;
            let params = Arc::new(parameters);
            let run = |context: &str| {
                crate::refresh::refresh(
                    &dict,
                    None,
                    Some(&reranker),
                    None,
                    &crate::refresh::CandidateInput {
                        code: "jintiantianqi",
                        context: &[],
                        octagram_context: "",
                        user_context_word: None,
                        reranker_context: context.into(),
                        prior_utf16_len: 0,
                        parameters: &params,
                        previous_cache: None,
                        cancellation: None,
                    },
                    None,
                )
                .unwrap()
                .unwrap()
            };

            // Without a left context the mid/short channel stays closed.
            let plain = run("");
            assert!(!plain
                .candidates
                .iter()
                .any(|entry| entry.0.has_attribute(CandidateAttribute::Onnx)));

            // With one, the ambiguous phrase is reranked.
            let conditioned = run("我们刚才在讨论");
            assert!(conditioned
                .candidates
                .iter()
                .any(|entry| entry.0.has_attribute(CandidateAttribute::Onnx)));
        }

        #[cfg(feature = "neural-reranker")]
        #[test]
        fn short_channel_skips_rerank_when_the_engine_is_confident() {
            let reranker = open_test_reranker();
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("今田", ["jin", "tian"], 400_000),
                DictionaryEntry::from_syllables("天起", ["tian", "qi"], 400_000),
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 1_000),
                DictionaryEntry::from_syllables("天气", ["tian", "qi"], 1_000),
                DictionaryEntry::from_syllables("好", ["hao"], 400_000),
            ]);
            let mut parameters = EngineParameters::default();
            parameters.reranker.context_enabled = true;
            parameters.reranker.min_code_len = 20;
            let params = Arc::new(parameters);
            let out = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "jintiantianqihao",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "我们刚才在讨论".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(out.candidates[0].0.text, "今田天起好");
            assert!(!out
                .candidates
                .iter()
                .any(|entry| entry.0.has_attribute(CandidateAttribute::Onnx)));
        }

        #[cfg(feature = "neural-reranker")]
        #[test]
        fn neural_reranker_scores_and_reranks_sentences_while_keeping_short_words() {
            let reranker = open_test_reranker();

            let cand_bad = Candidate {
                id: 1,
                text: "今天天气真豪".to_owned(),
                consumed_code_len: 20,
                code: "jintiantianqizhenhao".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: -100_000,
                attributes: vec![CandidateAttribute::Gram],
                annotation: None,
            };
            let cand_good = Candidate {
                id: 2,
                text: "今天天气真好".to_owned(),
                consumed_code_len: 20,
                code: "jintiantianqizhenhao".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: -110_000,
                attributes: Vec::new(),
                annotation: None,
            };
            fn input(candidate: &Candidate) -> RerankCandidate<'_> {
                RerankCandidate {
                    candidate,
                    segment_count: 1,
                    single_char_tokens: 0,
                    is_exact_word: true,
                    reading: None,
                }
            }
            let order = reranker
                .rerank_order(
                    "jintiantianqizhenhao",
                    "",
                    &[input(&cand_bad), input(&cand_good)],
                    yivacy_rules::FuzzyPinyinConfig::default(),
                    yivacy_lm::LinearEosPolicy::Include,
                    None,
                )
                .unwrap();
            assert_eq!(order, vec![1, 0]);

            let ai_bad = Candidate {
                id: 3,
                text: "人工只能的发展非常迅速".to_owned(),
                consumed_code_len: 31,
                code: "rengongzhinengdefazhanfeichangxunsu".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: -120_000,
                attributes: Vec::new(),
                annotation: None,
            };
            let ai_good = Candidate {
                id: 4,
                text: "人工智能的发展非常迅速".to_owned(),
                consumed_code_len: 31,
                code: "rengongzhinengdefazhanfeichangxunsu".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: -130_000,
                attributes: Vec::new(),
                annotation: None,
            };
            let order_ai = reranker
                .rerank_order(
                    "rengongzhinengdefazhanfeichangxunsu",
                    "",
                    &[input(&ai_bad), input(&ai_good)],
                    yivacy_rules::FuzzyPinyinConfig::default(),
                    yivacy_lm::LinearEosPolicy::Include,
                    None,
                )
                .unwrap();
            assert_eq!(order_ai, vec![1, 0]);

            // Cancellation returns None before scoring.
            let cancelled = AtomicBool::new(true);
            assert!(reranker
                .rerank_order(
                    "jintiantianqizhenhao",
                    "",
                    &[input(&cand_bad), input(&cand_good)],
                    yivacy_rules::FuzzyPinyinConfig::default(),
                    yivacy_lm::LinearEosPolicy::Include,
                    Some(&cancelled),
                )
                .is_none());

            // End-to-end refresh test: without left context, inputs below the long
            // threshold stay in engine order while long sentences rerank.
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("今田", ["jin", "tian"], 100_000),
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 95_000),
                DictionaryEntry::from_syllables("天起", ["tian", "qi"], 100_000),
                DictionaryEntry::from_syllables("天气", ["tian", "qi"], 95_000),
                DictionaryEntry::from_syllables("真好", ["zhen", "hao"], 100_000),
                DictionaryEntry::from_syllables("拟好", ["ni", "hao"], 40_000),
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 10_000),
                DictionaryEntry::from_syllables("天其", ["tian", "qi"], 90_000),
                DictionaryEntry::from_syllables("今田天起", ["jin", "tian", "tian", "qi"], 120_000),
                DictionaryEntry::from_syllables("今天天气", ["jin", "tian", "tian", "qi"], 100_000),
            ]);
            let mut parameters = EngineParameters::default();
            parameters.reranker.min_code_len = 16;
            let params = Arc::new(parameters);

            let short_out = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "nihao",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(short_out.candidates[0].0.text, "拟好");
            assert!(!short_out.candidates[0]
                .0
                .has_attribute(CandidateAttribute::Onnx));

            // A 4-char phrase (code_len = 14) only reranks when a left context is
            // available; without one the engine order stands.
            let phrase_out = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "jintiantianqi",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(phrase_out.candidates[0].0.text, "今田天起");
            assert!(!phrase_out.candidates[0]
                .0
                .has_attribute(CandidateAttribute::Onnx));

            let baseline_sent = crate::refresh::refresh(
                &dict,
                None,
                None,
                None,
                &crate::refresh::CandidateInput {
                    code: "jintiantianqizhenhao",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(baseline_sent.candidates[0].0.text, "今田天起真好");
            assert!(!baseline_sent.candidates[0]
                .0
                .has_attribute(CandidateAttribute::Onnx));

            let sent_out = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "jintiantianqizhenhao",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(sent_out.candidates[0].0.text, "今天天气真好");
            assert!(sent_out.candidates[0]
                .0
                .has_attribute(CandidateAttribute::Onnx));
        }

        #[cfg(feature = "neural-reranker")]
        #[test]
        fn neural_reranker_gates_incomplete_spelling_and_promotes_beyond_cap() {
            let reranker = open_test_reranker();
            // Give 今天/天气 lower weight than homophones (distinct stems so sentence_stem_prefix
            // keeps them) so beam places "今天天气真好" outside MAX_LONG_SENTENCE_CANDIDATES (6) before
            // ONNX reranking, while reranking promotes it into the final cap and excludes User-tagged candidates.
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("今田", ["jin", "tian"], 120_000),
                DictionaryEntry::from_syllables("金田", ["jin", "tian"], 115_000),
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 90_000),
                DictionaryEntry::from_syllables("天起", ["tian", "qi"], 120_000),
                DictionaryEntry::from_syllables("天其", ["tian", "qi"], 115_000),
                DictionaryEntry::from_syllables("天气", ["tian", "qi"], 90_000),
                DictionaryEntry::from_syllables("真好", ["zhen", "hao"], 100_000),
            ]);
            let params = Arc::new(EngineParameters::default());

            let full_out = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "jintiantianqizhenhao",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(full_out.candidates[0].0.text, "今天天气真好");
            assert!(full_out.candidates[0]
                .0
                .has_attribute(CandidateAttribute::Onnx));
            let composed_sentences: Vec<_> = full_out
                .candidates
                .iter()
                .filter(|c| {
                    c.0.consumed_code_len == 20 && c.0.text.chars().count() == 6
                })
                .collect();
            assert!(
                composed_sentences.len() <= yivacy_rules::decoder_defaults::MAX_LONG_SENTENCE_CANDIDATES,
                "expected at most {} final composed sentences, got {composed_sentences:?}",
                yivacy_rules::decoder_defaults::MAX_LONG_SENTENCE_CANDIDATES
            );

            // User-attributed candidates must be skipped by ONNX reranking and retain their user slot.
            struct TestUserSink(Arc<dyn yivacy_types::ContextScoreSnapshot>);
            impl yivacy_types::LearningSink for TestUserSink {
                fn record(&self, _event: yivacy_types::LearningEvent) -> bool {
                    true
                }
                fn context_score_snapshot(&self) -> Option<Arc<dyn yivacy_types::ContextScoreSnapshot>> {
                    Some(Arc::clone(&self.0))
                }
            }
            struct UserPhraseContext;
            impl yivacy_types::ContextScoreSnapshot for UserPhraseContext {
                fn owner_id(&self) -> u64 {
                    std::ptr::from_ref(self) as u64
                }
                fn has_ranking_data(&self) -> bool {
                    true
                }
                fn phrase_bonus_q16(&self, code: &str, text: &str) -> i32 {
                    if code == "jintiantianqizhenhao" && text == "今田天起真好" {
                        80_000
                    } else {
                        0
                    }
                }
                fn score_q16(&self, _prev_word: &str, _word: &str) -> i32 {
                    0
                }
                fn is_permanent_phrase(&self, code: &str, text: &str) -> bool {
                    code == "jintiantianqizhenhao" && text == "今田天起真好"
                }
            }
            let user_sink = TestUserSink(Arc::new(UserPhraseContext));
            let user_out = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                Some(&user_sink),
                &crate::refresh::CandidateInput {
                    code: "jintiantianqizhenhao",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            let user_entry = user_out
                .candidates
                .iter()
                .find(|c| c.0.text == "今田天起真好")
                .expect("user phrase should remain in output");
            assert!(user_entry.0.has_attribute(CandidateAttribute::User));
            assert!(!user_entry.0.has_attribute(CandidateAttribute::Onnx));

            // Incomplete spelling (>= 20 chars) must not trigger ONNX reranker.
            let incomplete_out = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "jintiantianqizhenhaom",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert!(!incomplete_out
                .candidates
                .iter()
                .any(|c| c.0.has_attribute(CandidateAttribute::Onnx)));
        }

        #[cfg(feature = "neural-reranker")]
        #[test]
        fn non_cancelled_rerank_failure_falls_back_to_engine_order_while_cancellation_aborts() {
            let root = repo_root();
            let dir = root.join("assets/reranker");
            let dylib = std::env::var_os("ORT_DYLIB_PATH")
                .map(PathBuf::from)
                .filter(|path| path.is_file())
                .or_else(|| {
                    let staged = root.join("build/onnxruntime/onnxruntime.dll");
                    staged.is_file().then_some(staged)
                });
            let weights_text = std::fs::read_to_string(root.join("tests/fixtures/reranker-linear.json"))
                .unwrap()
                .replace(
                    "\"weights\": [0,0,0,0,0, 0,-1,0,0,0, 0,0,0,0,0, 0,0,0,0,0, 0,0,0,0,0, 0,0]",
                    "\"weights\": [0,0,0,0,0, 0,1e38,0,0,0, 0,0,0,0,0, 0,0,0,0,0, 0,0,0,0,0, 0,0]",
                )
                .replace(
                    "\"std\": [1,1,1,1,1, 1,10,1,1,1, 1,1,1,1,1, 1,1,1,1,1, 1,1,1,1,1, 1,1]",
                    "\"std\": [1,1,1,1,1, 1,1e-5,1,1,1, 1,1,1,1,1, 1,1,1,1,1, 1,1,1,1,1, 1,1]",
                );
            let failing_reranker = NeuralReranker::open_from_bytes(
                &std::fs::read(dir.join("yivacyime_lm_v3.int8.onnx")).unwrap(),
                &std::fs::read(dir.join("tokenizer.json")).unwrap(),
                weights_text.as_bytes(),
                dylib.as_deref(),
            )
            .expect("reranker with finite weights should open");

            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("今田", ["jin", "tian"], 120_000),
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 90_000),
                DictionaryEntry::from_syllables("天起", ["tian", "qi"], 120_000),
                DictionaryEntry::from_syllables("天气", ["tian", "qi"], 90_000),
                DictionaryEntry::from_syllables("真好", ["zhen", "hao"], 100_000),
            ]);
            let params = Arc::new(EngineParameters::default());

            let baseline = crate::refresh::refresh(
                &dict,
                None,
                None,
                None,
                &crate::refresh::CandidateInput {
                    code: "jintiantianqizhenhao",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();

            // Non-cancelled rerank_order failure preserves engine-ordered candidates
            // without marking them as Onnx-reranked.
            let fallback = crate::refresh::refresh(
                &dict,
                None,
                Some(&failing_reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "jintiantianqizhenhao",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .expect("non-cancelled rerank failure must fall back instead of aborting refresh");
            assert_eq!(fallback.candidates[0].0.text, baseline.candidates[0].0.text);
            assert!(!fallback
                .candidates
                .iter()
                .any(|c| c.0.has_attribute(CandidateAttribute::Onnx)));

            // Cancelled refresh still aborts and returns None.
            let cancelled = std::sync::atomic::AtomicBool::new(true);
            let aborted = crate::refresh::refresh(
                &dict,
                None,
                Some(&failing_reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "jintiantianqizhenhao",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: Some(&cancelled),
                },
                None,
            )
            .unwrap();
            assert!(aborted.is_none());
        }

        #[cfg(feature = "neural-reranker")]
        #[test]
        fn contextual_to_long_boundary_transitions_channels_at_code_len_twelve() {
            assert_eq!(yivacy_rules::RerankerParameters::DEFAULT.min_chars, 4);
            assert_eq!(yivacy_rules::RerankerParameters::DEFAULT.max_candidates, 20);

            let reranker = open_test_reranker();
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("中国", ["zhong", "guo"], 100_000),
                DictionaryEntry::from_syllables("钟国", ["zhong", "guo"], 99_500),
                DictionaryEntry::from_syllables("人", ["ren"], 100_000),
                DictionaryEntry::from_syllables("仁", ["ren"], 99_500),
                DictionaryEntry::from_syllables("人民", ["ren", "min"], 100_000),
                DictionaryEntry::from_syllables("人名", ["ren", "min"], 99_500),
            ]);
            let params = Arc::new(EngineParameters::default());

            // Length 11 (Contextual): 3-char composed sentences are reranked.
            let len11 = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "zhongguoren",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "我们都是".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert!(
                len11
                    .candidates
                    .iter()
                    .any(|c| c.0.text.chars().count() == 3 && c.0.has_attribute(CandidateAttribute::Onnx)),
                "expected 3-char sentence to be reranked at length 11"
            );

            // Length 14 (Long, >= min_code_len 12): 4-char composed sentences are reranked under Long.
            let len14 = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "zhongguorenmin",
                    context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    reranker_context: "我们都是".into(),
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert!(
                len14
                    .candidates
                    .iter()
                    .any(|c| c.0.text.chars().count() == 4 && c.0.has_attribute(CandidateAttribute::Onnx)),
                "expected 4-char sentence to be reranked at length >= 12"
            );
            let onnx_count = len14
                .candidates
                .iter()
                .filter(|c| c.0.has_attribute(CandidateAttribute::Onnx))
                .count();
            assert!(
                onnx_count <= usize::from(yivacy_rules::RerankerParameters::DEFAULT.max_candidates),
                "expected at most 20 Onnx-reranked candidates, got {onnx_count}"
            );
        }
    };
}
