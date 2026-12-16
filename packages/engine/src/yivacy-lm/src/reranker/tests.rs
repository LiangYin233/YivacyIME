macro_rules! yivacy_tests {
    (reranker) => {
        use super::*;
        use std::path::{Path, PathBuf};
        use yivacy_types::{Candidate, CandidateAttribute, CandidateSource, ErrorCode};

        fn repo_root() -> PathBuf {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../../..")
                .canonicalize()
                .expect("repo root should resolve")
        }

        struct RerankerTestAssets {
            onnx_bytes: Vec<u8>,
            tokenizer_bytes: Vec<u8>,
            weights_bytes: Vec<u8>,
            dylib_path: Option<PathBuf>,
        }

        fn reranker_test_assets() -> RerankerTestAssets {
            let root = repo_root();
            let dir = root.join("assets/reranker");
            let dylib_path = std::env::var_os("ORT_DYLIB_PATH")
                .map(PathBuf::from)
                .filter(|path| path.is_file())
                .or_else(|| {
                    let staged = root.join("build/onnxruntime/onnxruntime.dll");
                    staged.is_file().then_some(staged)
                });
            RerankerTestAssets {
                onnx_bytes: std::fs::read(dir.join("yivacyime_lm_v4.int8.onnx")).unwrap(),
                tokenizer_bytes: std::fs::read(dir.join("tokenizer.json")).unwrap(),
                weights_bytes: std::fs::read(root.join("tests/fixtures/reranker-linear.json")).unwrap(),
                dylib_path,
            }
        }

        fn open_test_reranker() -> NeuralReranker {
            let assets = reranker_test_assets();
            NeuralReranker::open_from_bytes(
                &assets.onnx_bytes,
                &assets.tokenizer_bytes,
                &assets.weights_bytes,
                assets.dylib_path.as_deref(),
            )
            .expect("bundled reranker should open")
        }

        fn input(candidate: &Candidate) -> RerankCandidate<'_> {
            RerankCandidate {
                candidate,
                segment_count: 1,
                single_char_tokens: 0,
                is_exact_word: true,
                reading: None,
            }
        }

        fn assert_close(actual: f32, expected: f32, tol: f32, label: &str) {
            assert!(
                (actual - expected).abs() <= tol,
                "{label}: actual={actual} expected={expected} diff={}",
                (actual - expected).abs()
            );
        }

        #[test]
        fn encode_with_context_matches_plain_encoding_without_context() {
            let tok = BpeTokenizer::from_bytes(&reranker_test_assets().tokenizer_bytes).unwrap();
            assert_eq!(tok.encode_with_context("", "你好", 0), None);
            assert_eq!(tok.encode_with_context("上文", "你好", 0), None);
            for text in ["今天天气真好", "你好", ""] {
                let (ids, start) = tok
                    .encode_with_context("", text, 128)
                    .expect("candidate should fit");
                let mut expected = vec![tok.bos_id];
                expected.extend(tok.encode_raw(text));
                expected.push(tok.eos_id);
                assert_eq!(ids, expected);
                assert_eq!(start, 1);
            }

            let context = "我们下午去了图书馆然后";
            let candidate = "看书";
            let (ids, start) = tok
                .encode_with_context(context, candidate, 128)
                .expect("candidate should fit");
            assert_eq!(ids[0], tok.bos_id);
            assert_eq!(ids.last().copied(), Some(tok.eos_id));
            let candidate_ids = tok.encode_raw(candidate);
            assert_eq!(start, 1 + context.chars().count());
            assert_eq!(
                &ids[start..start + candidate_ids.len()],
                candidate_ids.as_slice()
            );

            // A tight window keeps the candidate whole and only trims the context tail.
            let (tight, tight_start) = tok
                .encode_with_context(context, candidate, 8)
                .expect("candidate should fit");
            assert_eq!(tight.len(), 8);
            assert_eq!(tight_start, 5);
            assert_eq!(
                &tight[tight_start..tight_start + candidate_ids.len()],
                candidate_ids.as_slice()
            );
        }

        #[test]
        fn encode_with_context_ids_matches_encode_with_context() {
            let tok = BpeTokenizer::from_bytes(&reranker_test_assets().tokenizer_bytes).unwrap();
            assert_eq!(tok.encode_with_context_ids(None, "你好", 0), None);
            assert_eq!(tok.encode_with_context_ids(Some(&[]), "你好", 0), None);

            // Empty left_context (`None`) allows `max_seq_len - 1` candidate tokens,
            // whereas non-empty context (`Some(...)`) reserves EOS (`max_seq_len - 2`)
            // even if `context_ids` is empty.
            assert_eq!(
                tok.encode_with_context_ids(None, "你好", 3),
                tok.encode_with_context("", "你好", 3)
            );
            assert!(tok.encode_with_context_ids(None, "你好", 3).is_some());
            assert_eq!(tok.encode_with_context_ids(Some(&[]), "你好", 3), None);

            for max_seq_len in [2, 3, 8, 128] {
                for candidate in ["", "你", "你好", "今天天气真好"] {
                    assert_eq!(
                        tok.encode_with_context_ids(None, candidate, max_seq_len),
                        tok.encode_with_context("", candidate, max_seq_len),
                        "empty context mismatch for candidate={candidate} max_seq_len={max_seq_len}"
                    );
                }
                for context in ["上文", "我们下午去了图书馆然后"] {
                    let context_ids = tok.encode_raw(context);
                    for candidate in ["", "你", "看书", "今天天气真好"] {
                        assert_eq!(
                            tok.encode_with_context_ids(Some(&context_ids), candidate, max_seq_len),
                            tok.encode_with_context(context, candidate, max_seq_len),
                            "context mismatch for context={context} candidate={candidate} max_seq_len={max_seq_len}"
                        );
                    }
                }
            }
        }

        #[test]
        fn character_prior_uses_natural_log_units() {
            assert!((character_score(4096, -1.0) + 0.757_398_5).abs() < 1e-6);
        }

        #[test]
        fn variant_score_caps_engine_prior_and_protects_exact_candidates() {
            let neural = variant_score(4.0, -100.0, false, false);
            let clamped = -4.0 - VARIANT_BASE_DELTA_WEIGHT * 9.0_f32.ln();
            assert_close(neural, clamped, 1e-6, "clamped variant score");
            assert!(
                variant_score(3.0, -1.0, false, false) > variant_score(4.0, 0.0, false, false),
                "one NLL unit must outweigh a one-unit engine-prior gap"
            );
            let correction = variant_score(4.0, 0.0, true, true);
            assert_close(
                correction,
                -4.0 - VARIANT_CORRECTION_PENALTY,
                1e-6,
                "correction penalty",
            );
        }

        #[test]
        fn neural_reranker_conditions_scores_on_left_context() {
            let reranker = open_test_reranker();
            let score = |context: &str| {
                reranker
                    .inner
                    .scorer
                    .score_texts(context.into(), &["她"], None)
                    .expect("scoring should succeed")
            };
            let plain = score("");
            let female = score("小红对小明说");
            let male = score("小明对小红说");
            assert_ne!(plain, female, "left context must change conditional NLL");
            assert_ne!(female, male, "different left contexts must not share a cache entry");
        }

        #[test]
        fn host_context_neither_reads_nor_populates_shared_scores() {
            let reranker = open_test_reranker();
            let scorer = &reranker.inner.scorer;
            let context = "小红对小刚说";
            let text = "她";
            assert!(scorer
                .score_texts(TextScoringContext::Host(context), &[text], None)
                .is_some());
            assert!(scorer.cache_for_test().get(context, text).is_none());

            let dummy = Default::default();
            scorer.cache_for_test().insert((context.to_owned(), text.to_owned()), dummy);
            assert_ne!(
                scorer.score_texts(TextScoringContext::Host(context), &[text], None),
                Some(vec![dummy]),
            );
            assert_eq!(scorer.cache_for_test().get(context, text), Some(dummy));
        }

        #[test]
        fn left_context_changes_the_reranked_top_choice() {
            let reranker = open_test_reranker();
            let candidates: Vec<Candidate> = ["事实", "实施", "试试"]
                .iter()
                .enumerate()
                .map(|(index, text)| Candidate {
                    id: index as u32 + 1,
                    text: (*text).to_owned(),
                    consumed_code_len: 6,
                    code: "shishi".to_owned(),
                    source: CandidateSource::Dictionary,
                    score_q16: -100_000,
                    attributes: Vec::new(),
                    annotation: None,
                })
                .collect();
            let refs: Vec<_> = candidates.iter().map(input).collect();
            let top = |context: &str| {
                let order = reranker
                    .rerank_order(
                        "shishi",
                        context,
                        &refs,
                        yivacy_rules::FuzzyPinyinConfig::default(),
                        LinearEosPolicy::Include,
                        None,
                    )
                    .expect("rerank should succeed");
                candidates[order[0]].text.clone()
            };
            assert_eq!(top(""), "试试");
            assert_eq!(top("小红对小明说"), "事实");
            // Repeating a conditional query must be served consistently.
            assert_eq!(top("小红对小明说"), top("小红对小明说"));
        }

        #[test]
        fn bpe_tokenizer_matches_python_golden_ids() {
            let assets = reranker_test_assets();
            let tok = BpeTokenizer::from_bytes(&assets.tokenizer_bytes).unwrap();
            // The bundled character-level vocabulary ships without BPE merges, so
            // every segment maps one token per character.
            assert_eq!(tok.encode_raw("不好意思"), vec![7, 15, 115, 359]);
            assert_eq!(tok.encode_raw("今天天气真好"), vec![215, 40, 40, 217, 117, 15]);
            assert_eq!(
                tok.encode_raw("人工智能的发展非常迅速"),
                vec![12, 79, 752, 34, 4, 62, 282, 376, 185, 1731, 617]
            );
            assert_eq!(
                tok.encode_raw("Hello世界123!"),
                vec![7301, 7272, 7279, 7279, 7282, 310, 432, 7259, 7260, 7261, 7226]
            );
            assert_eq!(
                tok.encode_raw("女士旅行攻略"),
                vec![211, 450, 739, 63, 1081, 938]
            );
        }

        #[test]
        fn linear_schema_requires_order_and_accumulates_in_f32() {
            let shipped = std::fs::read(repo_root().join("assets/reranker/reranker.json")).unwrap();
            LinearRerankerWeights::from_bytes(&shipped)
                .expect("shipped reranker weights should parse");

            let bytes = std::fs::read(repo_root().join("tests/fixtures/reranker-linear.json")).unwrap();
            let mut raw: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let load = |value: &serde_json::Value| {
                LinearRerankerWeights::from_bytes(&serde_json::to_vec(value).unwrap())
            };
            raw["weights"][0] = serde_json::json!(16777216);
            raw["weights"][1] = serde_json::json!(1);
            raw["weights"][2] = serde_json::json!(-16777216);
            let score = load(&raw).unwrap().score(&[1.0; features::FEATURE_COUNT]);
            assert!((score.unwrap() - 0.9).abs() < 1e-6, "score={score:?}");
            raw["feature_names"].as_array_mut().unwrap().swap(0, 1);
            assert!(load(&raw).is_err());
            raw["feature_names"].as_array_mut().unwrap().pop();
            assert!(load(&raw).is_err());
        }

        #[test]
        fn shipped_reranker_activates_structural_features_and_top_k() {
            let bytes = std::fs::read(repo_root().join("assets/reranker/reranker.json")).unwrap();
            let raw: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(raw["top_k"], 20);
            let names = raw["feature_names"].as_array().unwrap();
            let weights = raw["weights"].as_array().unwrap();
            for name in [
                "attr_gram",
                "segment_count",
                "mean_token_len",
                "single_char_token_ratio",
                "is_exact_word",
                "is_multi_word_compound",
            ] {
                let index = names
                    .iter()
                    .position(|candidate| candidate == name)
                    .unwrap_or_else(|| panic!("missing feature {name}"));
                let weight = weights[index].as_f64().unwrap();
                assert_ne!(weight, 0.0, "structural feature {name} must be active");
            }
        }

        #[test]
        fn linear_weights_clamp_normalized_features() {
            let bytes =
                std::fs::read(repo_root().join("tests/fixtures/reranker-linear.json")).unwrap();
            let mut raw: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            for weight in raw["weights"].as_array_mut().unwrap() {
                *weight = serde_json::json!(0.0);
            }
            raw["weights"][0] = serde_json::json!(1.0);
            raw["mean"][0] = serde_json::json!(0.0);
            raw["std"][0] = serde_json::json!(0.05);
            let weights =
                LinearRerankerWeights::from_bytes(&serde_json::to_vec(&raw).unwrap()).unwrap();
            let mut features = [0.0f32; features::FEATURE_COUNT];
            features[0] = 100.0;
            assert_eq!(weights.score(&features), Some(6.0));
            features[0] = -100.0;
            assert_eq!(weights.score(&features), Some(-6.0));
        }

        #[test]
        fn lm_rank_recip_prefers_lower_nll_and_exclude_drops_eos_features() {
            let candidates: Vec<Candidate> = ["事实", "实施"]
                .iter()
                .enumerate()
                .map(|(index, text)| Candidate {
                    id: index as u32 + 1,
                    text: (*text).to_owned(),
                    consumed_code_len: 6,
                    code: "shishi".to_owned(),
                    source: CandidateSource::Dictionary,
                    score_q16: -100_000,
                    attributes: Vec::new(),
                    annotation: None,
                })
                .collect();
            let refs: Vec<_> = candidates.iter().map(input).collect();
            let lm = [
                LmTextScore {
                    mean_nll: 2.0,
                    sum_nll: 10.0,
                    mean_nll_no_eos: 2.5,
                    sum_nll_no_eos: 7.5,
                    eos_nll: 2.5,
                },
                LmTextScore {
                    mean_nll: 4.0,
                    sum_nll: 20.0,
                    mean_nll_no_eos: 4.5,
                    sum_nll_no_eos: 13.5,
                    eos_nll: 6.5,
                },
            ];
            let included = features::build_feature_rows(
                "shishi",
                &refs,
                &lm,
                FuzzyPinyinConfig::default(),
                LinearEosPolicy::Include,
            );
            assert_eq!(included[0][9], 1.0);
            assert_eq!(included[1][9], 0.5);
            assert_eq!(included[0][25], 2.5);
            assert_eq!(included[0][26], 2.5);

            let excluded = features::build_feature_rows(
                "shishi",
                &refs,
                &lm,
                FuzzyPinyinConfig::default(),
                LinearEosPolicy::Exclude,
            );
            assert_eq!(excluded[0][5], 2.5);
            assert_eq!(excluded[0][6], 7.5);
            assert_eq!(excluded[0][9], 1.0);
            assert_eq!(excluded[0][25], 0.0);
            assert_eq!(excluded[0][26], 0.0);
        }

        #[test]
        fn rerank_variants_prefers_lower_nll_and_short_circuits_small_batches() {
            let reranker = open_test_reranker();
            let make_cand = |id: u32, text: &str, code: &str, attrs: Vec<CandidateAttribute>| Candidate {
                id,
                text: text.to_owned(),
                consumed_code_len: code.len() as u16,
                code: code.to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: 0,
                attributes: attrs,
                annotation: None,
            };
            let single = make_cand(1, "施工现场", "sgxc", vec![CandidateAttribute::Abbreviation]);
            assert_eq!(reranker.rerank_variants(None, "", &[], None), Some(Vec::new()));
            assert_eq!(
                reranker.rerank_variants(None, "", &[input(&single)], None),
                Some(vec![0])
            );

            let gibberish = make_cand(1, "森高夕次", "sgxc", vec![CandidateAttribute::Abbreviation]);
            let natural = make_cand(2, "施工现场", "sgxc", vec![CandidateAttribute::Abbreviation]);
            let order = reranker
                .rerank_variants(None, "", &[input(&gibberish), input(&natural)], None)
                .expect("variant rerank should succeed");
            assert_eq!(order, vec![1, 0]);

            let exact_bad = make_cand(1, "今田天起", "jintiantianqi", Vec::new());
            let exact_good = make_cand(2, "今天天气", "jintiantianqi", Vec::new());
            let abbr = make_cand(3, "斤添田契", "jintiantianqi", vec![CandidateAttribute::Abbreviation]);
            let exact_order = reranker
                .rerank_variants(
                    Some(("jintiantianqi", yivacy_rules::FuzzyPinyinConfig::default())),
                    "",
                    &[input(&exact_bad), input(&exact_good), input(&abbr)],
                    None,
                )
                .expect("variant rerank with exact spelling should succeed");
            assert_eq!(exact_order.len(), 3);
            let exact_pos_good = exact_order.iter().position(|&idx| idx == 1).unwrap();
            let exact_pos_bad = exact_order.iter().position(|&idx| idx == 0).unwrap();
            assert!(exact_pos_good < exact_pos_bad);
        }

        #[test]
        fn rerank_variants_uses_no_eos_mean_for_short_words() {
            let reranker = open_test_reranker();
            let make_cand = |id: u32, text: &str, q16: i32| Candidate {
                id,
                text: text.to_owned(),
                consumed_code_len: 5,
                code: "jixzz".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: q16,
                attributes: vec![CandidateAttribute::Abbreviation],
                annotation: None,
            };
            let candidates = [
                make_cand(1, "继续作战", -91_985),
                make_cand(2, "继续战争", -92_240),
                make_cand(3, "继续征战", -92_382),
                make_cand(4, "机械制造", -93_078),
                make_cand(5, "继续增长", -94_151),
            ];
            let refs: Vec<_> = candidates.iter().map(input).collect();
            let order = reranker
                .rerank_variants(None, "", &refs, None)
                .expect("variant rerank should succeed");
            assert_eq!(order[0], 3, "短词应去除 EOS 误罚后由神经分转正");
        }

        #[test]
        fn rerank_variants_accepts_unknown_slot_zero_candidates() {
            let reranker = open_test_reranker();
            let make_cand = |id: u32, text: &str, q16: i32, attrs: Vec<CandidateAttribute>| {
                Candidate {
                    id,
                    text: text.to_owned(),
                    consumed_code_len: 14,
                    code: "fiaochajieguo".to_owned(),
                    source: CandidateSource::Dictionary,
                    score_q16: q16,
                    attributes: attrs,
                    annotation: None,
                }
            };
            let candidates = [
                make_cand(1, "覅查结果", -183_580, Vec::new()),
                make_cand(
                    2,
                    "调查结果",
                    -114_035,
                    vec![CandidateAttribute::Correction],
                ),
            ];
            let refs: Vec<_> = candidates.iter().map(input).collect();
            let order = reranker
                .rerank_variants(None, "", &refs, None)
                .expect("unknown text must still be scored");
            assert_eq!(order[0], 1);
        }

        #[test]
        fn rerank_variants_keeps_short_exact_incumbent_only_on_small_margins() {
            let reranker = open_test_reranker();
            let make_cand = |id: u32, text: &str, q16: i32| Candidate {
                id,
                text: text.to_owned(),
                consumed_code_len: 10,
                code: "bendibushu".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: q16,
                attributes: Vec::new(),
                annotation: None,
            };
            let close = [
                make_cand(1, "本地部署", -151_541),
                make_cand(2, "本地不熟", -156_671),
                make_cand(3, "本地步数", -157_970),
                make_cand(4, "本地部属", -164_632),
                make_cand(5, "本地不输", -165_319),
                make_cand(6, "本地布书", -177_009),
            ];
            let refs: Vec<_> = close.iter().map(input).collect();
            let order = reranker
                .rerank_variants(None, "", &refs, None)
                .expect("variant rerank should succeed");
            assert_eq!(order[0], 0, "小神经分差不应推翻短全拼首选");

            // Equal text isolates the prior from the LM. Keep the gap below 0.3.
            let mut mixed = [
                make_cand(1, "本地部署", -2048),
                make_cand(2, "本地部署", 0),
            ];
            mixed[0].attributes.push(CandidateAttribute::Abbreviation);
            let refs: Vec<_> = mixed.iter().map(input).collect();
            let order = reranker.rerank_variants(None, "", &refs, None).expect("mixed batch");
            assert_eq!(order[0], 1, "后续全拼候选不应触发对简拼首选的保护");

            let clear = [
                make_cand(1, "会已推迟", -150_445),
                make_cand(2, "会议推迟", -156_012),
            ];
            let refs: Vec<_> = clear.iter().map(input).collect();
            let order = reranker
                .rerank_variants(None, "", &refs, None)
                .expect("variant rerank should succeed");
            assert_eq!(order[0], 1, "明显的神经分优势仍应完成置换");
        }

        #[test]
        fn engine_reading_controls_polyphonic_alignment() {
            let candidate = Candidate {
                id: 1,
                text: "银行".to_owned(),
                consumed_code_len: 7,
                code: "yinhang".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: 0,
                attributes: Vec::new(),
                annotation: None,
            };
            let rows = features::build_feature_rows(
                "yin'hang",
                &[
                    RerankCandidate { reading: Some(&["yin", "xing"]), ..input(&candidate) },
                    RerankCandidate { reading: Some(&["yin", "hang"]), ..input(&candidate) },
                ],
                &[LmTextScore::default(); 2],
                FuzzyPinyinConfig::default(),
                LinearEosPolicy::Include,
            );
            assert_eq!(&rows[0][15..18], &[0.0; 3]);
            assert_eq!(&rows[1][15..18], &[1.0; 3]);
            assert_eq!(
                &rows[1][20..],
                &[1.0, 2.0, 0.0, 1.0, 0.0, 0.0, 0.0]
            );
        }

        #[test]
        fn features_and_linear_weights_match_golden_values() {
            let assets = reranker_test_assets();
            let weights = LinearRerankerWeights::from_bytes(&assets.weights_bytes).unwrap();

            let default_fuzzy = yivacy_rules::FuzzyPinyinConfig::default();
            assert_eq!(
                features::resolve_syllables_for_code(
                    "nvshilvxinggonglve",
                    "女士旅行攻略",
                    default_fuzzy,
                ),
                (
                    vec![
                        "nv".to_owned(),
                        "shi".to_owned(),
                        "lv".to_owned(),
                        "xing".to_owned(),
                        "gong".to_owned(),
                        "lve".to_owned(),
                    ],
                    1.0,
                    1.0,
                )
            );
            assert_eq!(
                features::resolve_syllables_for_code(
                    "jintiantianqizhenhao",
                    "今天天气真好",
                    default_fuzzy,
                )
                .1,
                1.0
            );
            assert_eq!(
                features::resolve_syllables_for_code("jttqzh", "今天天气真好", default_fuzzy),
                (
                    vec![
                        "jin".to_owned(),
                        "tian".to_owned(),
                        "tian".to_owned(),
                        "qi".to_owned(),
                        "zhen".to_owned(),
                        "hao".to_owned(),
                    ],
                    1.0,
                    0.0,
                )
            );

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
            let rows = features::build_feature_rows(
                "jintiantianqizhenhao",
                &[
                    RerankCandidate { segment_count: 4, single_char_tokens: 2, is_exact_word: false, ..input(&cand_bad) },
                    RerankCandidate { segment_count: 3, is_exact_word: false, ..input(&cand_good) },
                ],
                &[
                    LmTextScore {
                        mean_nll: 5.000956,
                        sum_nll: 25.004782,
                        mean_nll_no_eos: 4.8,
                        sum_nll_no_eos: 19.2,
                        eos_nll: 5.804782,
                    },
                    LmTextScore {
                        mean_nll: 3.463903,
                        sum_nll: 13.855612,
                        mean_nll_no_eos: 3.2,
                        sum_nll_no_eos: 9.6,
                        eos_nll: 4.255612,
                    },
                ],
                default_fuzzy,
                LinearEosPolicy::Include,
            );
            let golden0: [f32; features::FEATURE_COUNT] = [
                -1.0, 0.0, -1.0, 1.0, 0.0, 5.000956, 25.004782, 1.0, 1.0, 0.5,
                6.0, 1.9459101, 6.0, 14.0, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0,
                4.0, 1.5, 0.5, 0.0, 0.0, 4.8, 5.804782,
            ];
            let golden1: [f32; features::FEATURE_COUNT] = [
                -2.0, 0.5, -1.1, -1.0, -0.1, 3.463903, 13.855612, -1.0, -1.0, 1.0,
                6.0, 1.9459101, 6.0, 14.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.0,
                3.0, 2.0, 0.0, 0.0, 1.0, 3.2, 4.255612,
            ];
            for i in 0..features::FEATURE_COUNT {
                assert_close(rows[0][i], golden0[i], 1e-4, &format!("feat0[{i}]"));
                assert_close(rows[1][i], golden1[i], 1e-4, &format!("feat1[{i}]"));
            }
            assert_close(
                weights.score(&rows[0]).expect("finite features should score"),
                -1.5004782,
                1e-3,
                "score0",
            );
            assert_close(
                weights.score(&rows[1]).expect("finite features should score"),
                -0.3855612,
                1e-3,
                "score1",
            );

            // Polyphonic characters (银行 hang, 长城 chang) must still resolve full_pinyin_match/seg_match = 1.0.
            for (code, text) in [
                ("lue", "略"),
                ("nue", "虐"),
                ("ai2hao", "AI2好"),
                ("zhongguorenminyinhang", "中国人民银行"),
                ("zhoumoxiangqukanchangchengwenwuzhan", "周末想去看长城文物展"),
            ] {
                let cand = Candidate {
                    id: 1,
                    text: text.to_owned(),
                    consumed_code_len: code.len() as u16,
                    code: code.to_owned(),
                    source: CandidateSource::Dictionary,
                    score_q16: -100_000,
                    attributes: Vec::new(),
                    annotation: None,
                };
                let poly_rows =
                    features::build_feature_rows(
                        code,
                        &[input(&cand)],
                        &[LmTextScore {
                            mean_nll: 4.0,
                            sum_nll: 20.0,
                            mean_nll_no_eos: 4.0,
                            sum_nll_no_eos: 16.0,
                            eos_nll: 4.0,
                        }],
                        default_fuzzy,
                        LinearEosPolicy::Include,
                    );
                assert_eq!(&poly_rows[0][15..18], &[1.0; 3]);
            }

            // Fuzzy pinyin alignment resolves typed fuzzy syllables when enabled.
            let mut fuzzy_zh_z = default_fuzzy;
            fuzzy_zh_z.zh_z = true;
            assert_eq!(
                features::resolve_syllables_for_code(
                    "woxihuanzongguo",
                    "我喜欢中国",
                    default_fuzzy,
                )
                .1,
                0.0
            );
            let (fuzzy_syllables, fuzzy_seg, fuzzy_ratio) = features::resolve_syllables_for_code(
                "woxihuanzongguo",
                "我喜欢中国",
                fuzzy_zh_z,
            );
            assert_eq!(
                fuzzy_syllables,
                vec!["wo", "xi", "huan", "zong", "guo"]
            );
            assert_close(fuzzy_seg as f32, 1.0, 1e-6, "fuzzy seg_match");
            assert_close(fuzzy_ratio as f32, 1.0, 1e-6, "fuzzy seg_full_ratio");

            let mut fuzzy_in_ing = default_fuzzy;
            fuzzy_in_ing.in_ing = true;
            assert_eq!(
                features::resolve_syllables_for_code("jingtian", "今天", fuzzy_in_ing),
                (vec!["jing".to_owned(), "tian".to_owned()], 1.0, 1.0)
            );
        }

        #[test]
        fn lm_score_cache_evicts_least_recently_used_entries_and_keys_on_context() {
            // Bounded LRU eviction in LmScoreCache drops only the least recently used entries.
            let mut cache = ort_backend::LmScoreCache::default();
            let score = |mean, sum| ort_backend::LmTextScore {
                mean_nll: mean,
                sum_nll: sum,
                mean_nll_no_eos: mean,
                sum_nll_no_eos: mean,
                eos_nll: 0.0,
            };
            for i in 0..(ort_backend::MAX_NLL_CACHE_ENTRIES + 2) {
                cache.insert(
                    (String::new(), format!("s{i}")),
                    score(i as f32, i as f32),
                );
            }
            assert!(cache.get("", "s0").is_none());
            assert!(cache.get("", "s1").is_none());
            assert!(cache.get("", "s2").is_some());
            assert!(cache
                .get("", &format!("s{}", ort_backend::MAX_NLL_CACHE_ENTRIES + 1))
                .is_some());

            // A read refreshes recency, so `s3` outlives the never-read `s4`.
            assert!(cache.get("", "s3").is_some());
            cache.insert((String::new(), "x0".to_owned()), score(0.0, 0.0));
            cache.insert((String::new(), "x1".to_owned()), score(0.0, 0.0));
            assert!(cache.get("", "s3").is_some());
            assert!(cache.get("", "s4").is_none());

            // The same candidate under different left contexts must not share a cache entry.
            cache.insert(("上文".to_owned(), "候选".to_owned()), score(1.0, 2.0));
            cache.insert(("另一段".to_owned(), "候选".to_owned()), score(3.0, 4.0));
            assert_eq!(cache.get("上文", "候选"), Some(score(1.0, 2.0)));
            assert_eq!(cache.get("另一段", "候选"), Some(score(3.0, 4.0)));

            // Updating an existing key via `insert` refreshes its recency, and repeated
            // refreshes beyond 2 * MAX_NLL_CACHE_ENTRIES trigger compaction without losing LRU order.
            let mut compact_cache = ort_backend::LmScoreCache::default();
            for i in 0..ort_backend::MAX_NLL_CACHE_ENTRIES {
                compact_cache.insert(
                    (String::new(), format!("k{i}")),
                    score(i as f32, 0.0),
                );
            }
            for round in 0..3 {
                for i in 0..ort_backend::MAX_NLL_CACHE_ENTRIES {
                    let val = (i + round * 10_000) as f32;
                    compact_cache.insert(
                        (String::new(), format!("k{i}")),
                        score(val, 1.0),
                    );
                }
            }
            // Refresh k0 via `insert` so k1 becomes the least-recently-used entry.
            compact_cache.insert((String::new(), "k0".to_owned()), score(99.0, 99.0));
            compact_cache.insert((String::new(), "new".to_owned()), score(1.0, 1.0));
            assert_eq!(compact_cache.get("", "k0"), Some(score(99.0, 99.0)));
            assert_eq!(compact_cache.get("", "k1"), None);
            assert_eq!(compact_cache.get("", "new"), Some(score(1.0, 1.0)));
        }

        fn tokenizer_bytes(vocab: &[(&str, i64)]) -> Vec<u8> {
            let vocab = vocab
                .iter()
                .map(|(token, id)| ((*token).to_owned(), *id))
                .collect::<std::collections::BTreeMap<_, _>>();
            serde_json::to_vec(&serde_json::json!({
                "model": {
                    "vocab": vocab,
                    "merges": [],
                },
            }))
            .expect("test tokenizer should serialize")
        }

        #[test]
        fn tokenizer_validates_ids_and_reports_sparse_vocab_bound() {
            let sparse = BpeTokenizer::from_bytes(&tokenizer_bytes(&[
                ("<pad>", 0),
                ("<unk>", 1),
                ("<s>", 2),
                ("</s>", 4),
                ("a", 7),
            ]))
            .expect("sparse nonnegative ids should be representable");
            assert_eq!(sparse.min_vocab_size(), 8);
            assert_eq!(sparse.token_id("a"), Some(7));

            let negative = BpeTokenizer::from_bytes(&tokenizer_bytes(&[
                ("<pad>", -1),
                ("<unk>", 1),
                ("<s>", 2),
                ("</s>", 3),
            ]))
            .err()
            .expect("negative ids should be rejected");
            assert_eq!(negative.code(), ErrorCode::CorruptPack);

            let duplicate = BpeTokenizer::from_bytes(&tokenizer_bytes(&[
                ("<pad>", 0),
                ("<unk>", 0),
                ("<s>", 2),
                ("</s>", 3),
            ]))
            .err()
            .expect("duplicate ids should be rejected");
            assert_eq!(duplicate.code(), ErrorCode::CorruptPack);

            let out_of_range = BpeTokenizer::from_bytes(&tokenizer_bytes(&[
                ("<pad>", 0),
                ("<unk>", 1),
                ("<s>", 2),
                ("</s>", 3),
                ("huge", i64::MAX),
            ]))
            .err()
            .expect("out-of-range ids should be rejected");
            assert_eq!(out_of_range.code(), ErrorCode::CorruptPack);
        }

        #[test]
        fn tokenizer_rejects_candidates_that_do_not_fit() {
            let tok = BpeTokenizer::from_bytes(&reranker_test_assets().tokenizer_bytes).unwrap();
            assert!(tok.encode_with_context("", "你好", 2).is_none());
            assert!(tok.encode_with_context("上文", "你好", 3).is_none());
            assert!(tok.encode_with_context("上文", "你", 3).is_some());
        }

        #[test]
        fn nonfinite_scores_are_rejected_before_ranking() {
            let assets = reranker_test_assets();
            let weights = LinearRerankerWeights::from_bytes(&assets.weights_bytes).unwrap();
            let finite = [0.0f32; features::FEATURE_COUNT];
            assert!(weights.score(&finite).is_some());

            let mut nan_features = finite;
            nan_features[0] = f32::NAN;
            assert!(weights.score(&nan_features).is_none());
            let mut infinite_features = finite;
            infinite_features[0] = f32::INFINITY;
            assert!(weights.score(&infinite_features).is_none());

            assert_eq!(features::stable_rank_indices(&[2.0, 2.0, 1.0]), Some(vec![0, 1, 2]));
            assert!(features::stable_rank_indices(&[1.0, f32::NAN]).is_none());
            assert!(features::stable_rank_indices(&[1.0, f32::INFINITY]).is_none());

            assert!(ort_backend::token_nll(&[0.0, f32::NAN], 0).is_none());
            assert!(ort_backend::token_nll(&[0.0, f32::INFINITY], 0).is_none());
            assert!(ort_backend::token_nll(&[0.0], 1).is_none());
        }

        #[test]
        fn select_top_k_orders_descending_with_token_id_tie_breaks() {
            let ids = [(0usize, '你'), (1, '好'), (2, '世'), (3, '界')];
            let row = [0.5f32, 2.0, 0.5, -1.0];
            assert_eq!(
                ort_backend::select_top_k(&row, &ids, 3),
                vec![
                    CharPrediction { ch: '好', logit: 2.0 },
                    CharPrediction { ch: '你', logit: 0.5 },
                    CharPrediction { ch: '世', logit: 0.5 },
                ]
            );
            // `top_k >= len` ranks every entry, and ids past the row width are skipped.
            assert_eq!(ort_backend::select_top_k(&row, &ids, 9).len(), 4);
            let wide = [(0usize, '你'), (9usize, '好')];
            assert_eq!(
                ort_backend::select_top_k(&[1.0], &wide, 2),
                vec![CharPrediction { ch: '你', logit: 1.0 }]
            );
        }

        #[test]
        fn cjk_char_ids_lists_single_character_vocabulary_entries() {
            let tok = BpeTokenizer::from_bytes(&reranker_test_assets().tokenizer_bytes).unwrap();
            let ids = tok.cjk_char_ids();
            assert!(ids.len() > 1_000);
            let mut previous_id = None;
            for &(id, ch) in ids {
                assert!(is_unified_cjk(ch), "{ch} must be a unified CJK character");
                assert!(id < tok.min_vocab_size());
                assert_eq!(tok.token_id(ch.encode_utf8(&mut [0u8; 4])), Some(id));
                assert!(previous_id.is_none_or(|previous| previous < id));
                previous_id = Some(id);
            }
            // The four special tokens are not characters and must be absent.
            assert!(ids.iter().all(|&(id, _)| id > tok.eos_id as usize));
        }

        #[test]
        fn predict_next_returns_descending_single_cjk_characters() {
            let reranker = open_test_reranker();
            let predictions = reranker
                .predict_next("今天天气", 8, None)
                .expect("prediction should succeed");
            assert!(!predictions.is_empty());
            assert!(predictions.len() <= 8);
            for prediction in &predictions {
                assert!(is_unified_cjk(prediction.ch));
            }
            for pair in predictions.windows(2) {
                assert!(pair[0].logit >= pair[1].logit);
            }

            // The prediction reads the same last position as the candidate scoring path.
            let mut buffer = [0u8; 4];
            let top_text: &str = predictions[0].ch.encode_utf8(&mut buffer);
            let logit = reranker
                .inner
                .scorer
                .score_next_characters("今天天气", std::iter::once(top_text), None)
                .expect("scoring should succeed")[0];
            assert_close(logit, predictions[0].logit, 1e-5, "top logit");
        }

        #[test]
        fn predict_next_conditions_on_left_context() {
            let reranker = open_test_reranker();
            let female = reranker.predict_next("小红对小明说", 5, None).unwrap();
            let male = reranker.predict_next("小明对小红说", 5, None).unwrap();
            assert_ne!(female, male);
        }

        #[test]
        fn predict_next_handles_empty_zero_and_unbounded_top_k() {
            let reranker = open_test_reranker();
            assert!(!reranker.predict_next("", 4, None).unwrap().is_empty());
            assert!(reranker.predict_next("今天天气", 0, None).unwrap().is_empty());
            let all = reranker.predict_next("今天天气", usize::MAX, None).unwrap();
            assert!(all.len() > 1_000);
            assert!(all.iter().all(|prediction| is_unified_cjk(prediction.ch)));
            for pair in all.windows(2) {
                assert!(pair[0].logit >= pair[1].logit);
            }
        }

        #[test]
        fn predict_next_keeps_only_the_trailing_context_window() {
            let reranker = open_test_reranker();
            let long: String = "一二三四五六七八九十".repeat(4);
            let tail: String = long
                .chars()
                .skip(long.chars().count() - RERANKER_CONTEXT_CHARS)
                .collect();
            assert_eq!(
                reranker.predict_next(&long, 5, None),
                reranker.predict_next(&tail, 5, None)
            );
        }

        #[test]
        fn top1_hysteresis_preserves_incumbent_only_below_margin() {
            // Winner 2 beats incumbent 0 by less than TOP1_HYSTERESIS_MARGIN:
            // incumbent 0 moves to slot 0 while relative order of others (2, 3, 1) stays intact.
            let below_scores = [0.0_f32, -0.5, TOP1_HYSTERESIS_MARGIN * 0.5, -0.2];
            let mut below_order = features::stable_rank_indices(&below_scores).unwrap();
            assert_eq!(below_order, vec![2, 0, 3, 1]);
            apply_top1_hysteresis(&mut below_order, &below_scores, TOP1_HYSTERESIS_MARGIN);
            assert_eq!(below_order, vec![0, 2, 3, 1]);

            // Winner 2 beats incumbent 0 by exactly TOP1_HYSTERESIS_MARGIN: flipped to 2.
            let at_scores = [0.0_f32, -0.5, TOP1_HYSTERESIS_MARGIN, -0.2];
            let mut at_order = features::stable_rank_indices(&at_scores).unwrap();
            apply_top1_hysteresis(&mut at_order, &at_scores, TOP1_HYSTERESIS_MARGIN);
            assert_eq!(at_order, vec![2, 0, 3, 1]);

            // Winner 2 beats incumbent 0 by more than TOP1_HYSTERESIS_MARGIN: flipped to 2.
            let above_scores = [0.0_f32, -0.5, TOP1_HYSTERESIS_MARGIN * 2.0, -0.2];
            let mut above_order = features::stable_rank_indices(&above_scores).unwrap();
            apply_top1_hysteresis(&mut above_order, &above_scores, TOP1_HYSTERESIS_MARGIN);
            assert_eq!(above_order, vec![2, 0, 3, 1]);
        }
    };
    (reranker_disabled) => {
        use super::*;

        #[test]
        fn disabled_reranker_returns_unsupported_pack() {
            assert_eq!(
                NeuralReranker::open_from_bytes(&[], &[], &[], None).unwrap_err(),
                YivacyError::new(ErrorCode::UnsupportedPack)
            );
            assert!(NeuralReranker.predict_next("今天天气", 4, None).is_none());
        }
    };
}
