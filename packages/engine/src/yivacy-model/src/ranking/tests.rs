macro_rules! yivacy_tests {
    (ranking) => {
        use super::merge::rank_final_candidates;
        use super::policy::{promote_exact_ascii_words, CandidateRole};
        use super::*;
        use crate::analysis::SegmentationAnalysis;
        use crate::recall::candidate_order;
        use crate::tests::{build_gram_bytes, make_dict, tok, TestUserContext};
        use std::collections::BTreeMap;
        use yivacy_lm::{encode_unicode, OctagramModel};
        use yivacy_rules::LOWER_Q16;
        use yivacy_types::CandidateOverride;

        #[test]
        fn rank_final_candidates_deduplicates_sorts_and_limits_corrections() {
            let candidates = vec![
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
            let ranked = rank_final_candidates(candidates, "nihao");
            let nihao = ranked.iter().find(|c| c.text == "你好").unwrap();
            assert_eq!(ranked.iter().filter(|c| c.text == "你好").count(), 1);
            assert_eq!(nihao.score_q16, 900);
            assert_eq!(
                ranked
                    .iter()
                    .filter(|c| c.attributes.contains(&CandidateAttribute::Correction))
                    .count(),
                yivacy_rules::decoder_defaults::MAX_CORRECTION_CANDIDATES
            );
            assert!(ranked.iter().any(|c| c.text == "泥好"));
            assert!(!ranked.iter().any(|c| c.text == "腻好"));
            assert!(candidate_order(&ranked[0], &ranked[1]).is_le());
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
        fn candidate_override_offsets_reach_every_path_that_shares_the_derived_key() {
            let dict = make_dict(&[
                ("ni", "你", 1_000, &["ni"]),
                ("hao", "好", 1_000, &["hao"]),
                ("nihao", "你好", 200, &["ni", "hao"]),
            ]);
            let analysis = SegmentationAnalysis::new(&dict, "nihao", 0);
            let model_settings = BeamModelSettings::for_dictionary(&dict, 100, 32);
            let user_context = TestUserContext {
                active: true,
                overrides: BTreeMap::from([(
                    ("nihao".to_owned(), "你好".to_owned()),
                    CandidateOverride::new(CandidateOverrideKind::Lower),
                )]),
                ..Default::default()
            };
            let scoring = BeamScoringContext {
                octagram: None,
                initial_context: &[],
                octagram_context: "",
                user_context: Some(&user_context),
            };
            let ranker = CandidateRanker::new(
                &dict,
                &analysis,
                &model_settings,
                scoring,
                None,
                "nihao",
                false,
            );

            let candidate = |code: &str, text: &str| Candidate {
                id: 0,
                text: text.to_owned(),
                consumed_code_len: 5,
                code: code.to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: 0,
                attributes: Vec::new(),
                annotation: None,
            };
            let mut entries = vec![
                // Whole-word path: one token whose own code already matches.
                RankedEntry::decoded(
                    candidate("nihao", "你好"),
                    CandidateMatchKind::FullSpelling,
                    vec![tok("nihao", "你好", &["ni", "hao"])],
                    false,
                    false,
                ),
                // Composed path: no single edge carries the phrase code.
                RankedEntry::decoded(
                    candidate("nihao", "你好"),
                    CandidateMatchKind::FullSpelling,
                    vec![tok("ni", "你", &["ni"]), tok("hao", "好", &["hao"])],
                    false,
                    false,
                ),
                // Abbreviated path: only the derived canonical reading matches.
                RankedEntry::decoded(
                    candidate("nh", "你好"),
                    CandidateMatchKind::Abbreviation,
                    vec![tok("ni", "你", &["ni"]), tok("hao", "好", &["hao"])],
                    false,
                    false,
                ),
                // Recalled entry without a decoded path falls back to its own code.
                RankedEntry::recalled(
                    candidate("nihao", "你好"),
                    None,
                    CandidateMatchKind::FullSpelling,
                ),
                // Same reading, different text: no override recorded.
                RankedEntry::decoded(
                    candidate("nihao", "泥嚎"),
                    CandidateMatchKind::FullSpelling,
                    vec![tok("nihao", "泥嚎", &["ni", "hao"])],
                    false,
                    false,
                ),
                // A correction keys by its own code, so a derived reading that
                // matches the override must not reach it.
                RankedEntry::decoded(
                    Candidate {
                        attributes: vec![CandidateAttribute::Correction],
                        ..candidate("nh", "你好")
                    },
                    CandidateMatchKind::Abbreviation,
                    vec![tok("ni", "你", &["ni"]), tok("hao", "好", &["hao"])],
                    false,
                    false,
                ),
                // A correction whose own code carries the override still gets it.
                RankedEntry::decoded(
                    Candidate {
                        attributes: vec![CandidateAttribute::Correction],
                        ..candidate("nihao", "你好")
                    },
                    CandidateMatchKind::FullSpelling,
                    vec![tok("ni", "你", &["ni"]), tok("hao", "好", &["hao"])],
                    false,
                    false,
                ),
            ];
            ranker.apply_candidate_override_offsets(&mut entries);

            assert_eq!(entries[0].candidate.score_q16, LOWER_Q16);
            assert_eq!(entries[1].candidate.score_q16, LOWER_Q16);
            assert_eq!(entries[2].candidate.score_q16, LOWER_Q16);
            assert_eq!(entries[3].candidate.score_q16, LOWER_Q16);
            assert_eq!(entries[4].candidate.score_q16, 0);
            assert_eq!(entries[5].candidate.score_q16, 0);
            assert_eq!(entries[6].candidate.score_q16, LOWER_Q16);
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
                user_context: None,
            };
            let ranker =
                CandidateRanker::new(&dict, &analysis, &model_settings, scoring, None, "ch", false);

            // The trailing Octagram context word comes from the composition, the
            // preceding one from the last committed token.
            assert_eq!(ranker.root_previous_word, "喜欢");
            assert_eq!(ranker.root_last_word, "吃");
            // Session history carries committed token text only, never the
            // composition's Octagram context.
            assert_eq!(ranker.root_history.tokens, ["吃".to_owned()].into());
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
                &std::fs::read(dir.join("yivacyime_lm_v2.int8.onnx")).unwrap(),
                &std::fs::read(dir.join("tokenizer.json")).unwrap(),
                &std::fs::read(dir.join("reranker.json")).unwrap(),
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
        fn reranker_reranks_stem_variants_before_deduplicating() {
            let reranker = open_test_reranker();
            // "真豪" outweighs "真好" in the dictionary, so the engine prefers the
            // wrong tail character. Only ONNX can flip the pair, and only if the
            // stem-prefix dedup waits until after reranking.
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 90_000),
                DictionaryEntry::from_syllables("天气", ["tian", "qi"], 90_000),
                DictionaryEntry::from_syllables("真豪", ["zhen", "hao"], 120_000),
                DictionaryEntry::from_syllables("真好", ["zhen", "hao"], 90_000),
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
                        reranker_context: "",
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
            assert_eq!(baseline.candidates[0].candidate.text, "今天天气真豪");

            // Check both the default cap and a tight cap (max_candidates <= sentence_limit)
            // so post-rerank stem deduplication runs regardless of max_candidates.
            let mut tight = EngineParameters::default();
            tight.reranker.max_candidates = 2;
            for params in [default_params, Arc::new(tight)] {
                let reranked = run(Some(&reranker), &params);
                assert_eq!(reranked.candidates[0].candidate.text, "今天天气真好");
                assert!(reranked.candidates[0]
                    .candidate
                    .has_attribute(CandidateAttribute::Onnx));

                let sentences: Vec<&str> = reranked
                    .candidates
                    .iter()
                    .filter(|entry| {
                        entry.candidate.consumed_code_len == 20
                            && entry.candidate.text.chars().count() == 6
                    })
                    .map(|entry| entry.candidate.text.as_str())
                    .collect();
                assert!(
                    sentences.len()
                        <= yivacy_rules::decoder_defaults::MAX_LONG_SENTENCE_CANDIDATES,
                    "expected at most 3 composed sentences, got {sentences:?}"
                );
                let stems: Vec<String> = sentences
                    .iter()
                    .map(|text| text.chars().take(5).collect())
                    .collect();
                let mut unique = stems.clone();
                unique.sort();
                unique.dedup();
                assert_eq!(
                    unique.len(),
                    stems.len(),
                    "stems not deduplicated: {stems:?}"
                );
            }
        }

        #[cfg(feature = "neural-reranker")]
        #[test]
        fn short_channel_requires_left_context() {
            let reranker = open_test_reranker();
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("今田", ["jin", "tian"], 100_000),
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 95_000),
                DictionaryEntry::from_syllables("天起", ["tian", "qi"], 100_000),
                DictionaryEntry::from_syllables("天气", ["tian", "qi"], 95_000),
            ]);
            let mut parameters = EngineParameters::default();
            parameters.reranker.context_enabled = true;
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
                        reranker_context: context,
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
                .any(|entry| entry.candidate.has_attribute(CandidateAttribute::Onnx)));

            // With one, the ambiguous phrase is reranked.
            let conditioned = run("我们刚才在讨论");
            assert!(conditioned
                .candidates
                .iter()
                .any(|entry| entry.candidate.has_attribute(CandidateAttribute::Onnx)));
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
            ]);
            let mut parameters = EngineParameters::default();
            parameters.reranker.context_enabled = true;
            let params = Arc::new(parameters);
            let out = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "jintiantianqi",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "我们刚才在讨论",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(out.candidates[0].candidate.text, "今田天起");
            assert!(!out
                .candidates
                .iter()
                .any(|entry| entry.candidate.has_attribute(CandidateAttribute::Onnx)));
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
            let order = reranker
                .rerank_order("jintiantianqizhenhao", "", &[&cand_bad, &cand_good], None)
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
                    &[&ai_bad, &ai_good],
                    None,
                )
                .unwrap();
            assert_eq!(order_ai, vec![1, 0]);

            // Cancellation returns None before scoring.
            let cancelled = AtomicBool::new(true);
            assert!(reranker
                .rerank_order("jintiantianqizhenhao", "", &[&cand_bad, &cand_good], Some(&cancelled))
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
            let params = Arc::new(EngineParameters::default());

            let short_out = crate::refresh::refresh(
                &dict,
                None,
                Some(&reranker),
                None,
                &crate::refresh::CandidateInput {
                    code: "nihao",
                    context: &[],
                    octagram_context: "",
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(short_out.candidates[0].candidate.text, "拟好");
            assert!(!short_out.candidates[0]
                .candidate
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
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(phrase_out.candidates[0].candidate.text, "今田天起");
            assert!(!phrase_out.candidates[0]
                .candidate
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
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(baseline_sent.candidates[0].candidate.text, "今田天起真好");
            assert!(!baseline_sent.candidates[0]
                .candidate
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
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(sent_out.candidates[0].candidate.text, "今天天气真好");
            assert!(sent_out.candidates[0]
                .candidate
                .has_attribute(CandidateAttribute::Onnx));
        }

        #[cfg(feature = "neural-reranker")]
        #[test]
        fn neural_reranker_gates_incomplete_spelling_and_promotes_beyond_cap() {
            let reranker = open_test_reranker();
            // Give 今天/天气 lower weight than homophones (distinct stems so sentence_stem_prefix
            // keeps them) so beam places "今天天气真好" outside top 3 before ONNX reranking, while
            // reranking promotes it into the final top-3 cap and excludes User-tagged candidates.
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
                    reranker_context: "",
                    prior_utf16_len: 0,
                    parameters: &params,
                    previous_cache: None,
                    cancellation: None,
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(full_out.candidates[0].candidate.text, "今天天气真好");
            assert!(full_out.candidates[0]
                .candidate
                .has_attribute(CandidateAttribute::Onnx));
            let composed_sentences: Vec<_> = full_out
                .candidates
                .iter()
                .filter(|c| {
                    c.candidate.consumed_code_len == 20 && c.candidate.text.chars().count() == 6
                })
                .collect();
            assert!(
                composed_sentences.len() <= yivacy_rules::decoder_defaults::MAX_LONG_SENTENCE_CANDIDATES,
                "expected at most 3 final composed sentences, got {composed_sentences:?}"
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
                fn word_preference_q16(&self, _word: &str) -> i32 {
                    0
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
                    reranker_context: "",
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
                .find(|c| c.candidate.text == "今田天起真好")
                .expect("user phrase should remain in output");
            assert!(user_entry.candidate.has_attribute(CandidateAttribute::User));
            assert!(!user_entry.candidate.has_attribute(CandidateAttribute::Onnx));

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
                    reranker_context: "",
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
                .any(|c| c.candidate.has_attribute(CandidateAttribute::Onnx)));

        }
    };
}
