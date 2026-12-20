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
                weights_bytes: std::fs::read(root.join("tests/fixtures/reranker-linear.json"))
                    .unwrap(),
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

        fn make_candidate(
            id: u32,
            text: &str,
            code: &str,
            score_q16: i32,
            attributes: Vec<CandidateAttribute>,
        ) -> Candidate {
            Candidate {
                id,
                text: text.to_owned(),
                consumed_code_len: code.len() as u16,
                code: code.to_owned(),
                source: CandidateSource::Dictionary,
                score_q16,
                attributes,
                annotation: None,
            }
        }

        fn assert_close(actual: f32, expected: f32, tol: f32, label: &str) {
            assert!((actual - expected).abs() <= tol, "{label}: actual={actual} expected={expected} diff={}", (actual - expected).abs());
        }

        #[test]
        fn tokenizer_encodes_golden_ids_context_windows_and_cjk_vocabulary() {
            let assets = reranker_test_assets();
            let tok = BpeTokenizer::from_bytes(&assets.tokenizer_bytes).unwrap();
            // The bundled character-level vocabulary ships without BPE merges, so
            // every segment maps one token per character.
            assert_eq!(tok.encode_raw("不好意思"), vec![7, 15, 115, 359]);
            assert_eq!(tok.encode_raw("Hello世界123!"), vec![7301, 7272, 7279, 7279, 7282, 310, 432, 7259, 7260, 7261, 7226]);
            assert_eq!(tok.encode_raw("人工智能的发展非常迅速"), vec![12, 79, 752, 34, 4, 62, 282, 376, 185, 1731, 617]);

            assert_eq!(tok.encode_with_context("", "你好", 0), None);
            assert_eq!(tok.encode_with_context("上文", "你好", 0), None);
            let (ids, start) = tok
                .encode_with_context("", "你好", 128)
                .expect("candidate should fit");
            let mut expected = vec![tok.bos_id];
            expected.extend(tok.encode_raw("你好"));
            expected.push(tok.eos_id);
            assert_eq!(ids, expected);
            assert_eq!(start, 1);

            let context = "我们下午去了图书馆然后";
            let candidate = "看书";
            let (ids, start) = tok
                .encode_with_context(context, candidate, 128)
                .expect("candidate should fit");
            assert_eq!(ids[0], tok.bos_id);
            assert_eq!(ids.last().copied(), Some(tok.eos_id));
            let candidate_ids = tok.encode_raw(candidate);
            assert_eq!(start, 1 + context.chars().count());
            assert_eq!(&ids[start..start + candidate_ids.len()], candidate_ids.as_slice());

            // A tight window keeps the candidate whole and only trims the context tail.
            let (tight, tight_start) = tok
                .encode_with_context(context, candidate, 8)
                .expect("candidate should fit");
            assert_eq!(tight.len(), 8);
            assert_eq!(tight_start, 5);
            assert_eq!(&tight[tight_start..tight_start + candidate_ids.len()], candidate_ids.as_slice());

            // Empty left_context (`None`) allows `max_seq_len - 1` candidate tokens,
            // whereas non-empty context (`Some(...)`) reserves EOS (`max_seq_len - 2`)
            // even if `context_ids` is empty.
            assert_eq!(tok.encode_with_context_ids(None, "你好", 0), None);
            assert_eq!(tok.encode_with_context_ids(Some(&[]), "你好", 0), None);
            assert_eq!(tok.encode_with_context_ids(None, "你好", 3), tok.encode_with_context("", "你好", 3));
            assert!(tok.encode_with_context_ids(None, "你好", 3).is_some());
            assert_eq!(tok.encode_with_context_ids(Some(&[]), "你好", 3), None);
            let context_ids = tok.encode_raw("上文");
            assert_eq!(tok.encode_with_context_ids(Some(&context_ids), "今天天气真好", 64), tok.encode_with_context("上文", "今天天气真好", 64));

            assert!(tok.encode_with_context("", "你好", 2).is_none());
            assert!(tok.encode_with_context("上文", "你好", 3).is_none());
            assert!(tok.encode_with_context("上文", "你", 3).is_some());

            // Single-character CJK vocabulary entries are ordered by id and map back to it.
            let ids = tok.cjk_char_ids();
            assert!(ids.len() > 1_000);
            assert!(ids.iter().all(|&(id, ch)| {
                id > tok.eos_id as usize
                    && id < tok.min_vocab_size()
                    && is_unified_cjk(ch)
                    && tok.token_id(ch.encode_utf8(&mut [0u8; 4])) == Some(id)
            }));
            assert!(ids.windows(2).all(|pair| pair[0].0 < pair[1].0));
        }

        #[test]
        fn contextual_policy_defaults_and_char_formula() {
            let shipped = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../assets/reranker/reranker.json")).unwrap();
            let current = LinearRerankerWeights::from_bytes(&shipped).unwrap().contextual;
            assert_eq!((current.char_prior_weight, current.lexical_exact_word_overturn_min_delta, current.char_rare_reading_share_threshold), (0.15, 1.60, 0.05));
            let mut json: serde_json::Value = serde_json::from_slice(&shipped).unwrap();
            for key in ["char_prior_weight", "lexical_exact_word_overturn_min_delta", "char_rare_reading_share_threshold"] {
                json.as_object_mut().unwrap().remove(key);
            }
            let old = LinearRerankerWeights::from_bytes(&serde_json::to_vec(&json).unwrap()).unwrap().contextual;
            assert_eq!((old.char_prior_weight, old.lexical_exact_word_overturn_min_delta, old.char_rare_reading_share_threshold), (0.35, 0.0, 0.0));
            let alpha = current.char_prior_weight;
            assert_close(character_score(alpha, 4096, 1.0, None), 1.0 + alpha * std::f32::consts::LN_2, 1e-6, "R1");
            for (q, base, effective) in [(4096, -4096, -4096), (-8192, -4096, -8192)] {
                assert_close(character_score(alpha, q, 1.0, Some((0.01, base))), character_score(alpha, effective, (1.0 + 0.01_f64.ln()) as f32, None), 1e-6, "P2");
            }
            assert_close(character_score(alpha, 0, 0.0, Some((0.0, 0))), 1e-6_f32.ln(), 1e-6, "log floor");
        }

        #[test]
        fn lexical_guard_moves_only_the_incumbent_and_only_for_a_role_change() {
            for (delta, roles, margin, expected) in [
                (1.59, [true, false, false], 1.6, [0, 2, 1]),
                (1.60, [true, false, false], 1.6, [0, 2, 1]),
                (1.61, [true, false, false], 1.6, [2, 1, 0]),
                (0.50, [false, true, false], 1.6, [2, 1, 0]),
                (0.50, [true, false, true], 1.6, [2, 1, 0]),
                (0.50, [true, false, false], 0.0, [2, 1, 0]),
            ] {
                let mut order = [2, 1, 0];
                protect_lexical_word(&mut order, &[0.0, 0.3, delta], |i| roles[i], margin);
                assert_eq!(order, expected);
            }
        }

        #[test]
        fn variant_score_caps_engine_prior_and_protects_exact_candidates() {
            assert!((character_score(0.35, 4096, -1.0, None) + 0.757_398_5).abs() < 1e-6);
            let neural = variant_score(4.0, -100.0, false, false);
            let clamped = -4.0 - VARIANT_BASE_DELTA_WEIGHT * 9.0_f32.ln();
            assert_close(neural, clamped, 1e-6, "clamped variant score");
            assert!(
                variant_score(3.0, -1.0, false, false) > variant_score(4.0, 0.0, false, false),
                "one NLL unit must outweigh a one-unit engine-prior gap"
            );
            let correction = variant_score(4.0, 0.0, true, true);
            assert_close(correction, -4.0 - VARIANT_CORRECTION_PENALTY, 1e-6, "correction penalty",);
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
        fn left_context_changes_the_reranked_top_choice() {
            let reranker = open_test_reranker();
            let candidates: Vec<_> = ["事实", "实施", "试试"]
                .iter()
                .enumerate()
                .map(|(index, text)| {
                    make_candidate(index as u32 + 1, text, "shishi", -100_000, Vec::new())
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
            assert_eq!(top("小红对小明说"), top("小红对小明说"));
        }

        #[test]
        fn host_context_neither_reads_nor_populates_shared_scores() {
            let reranker = open_test_reranker();
            let scorer = &reranker.inner.scorer;
            let context = "小红对小刚说";
            let text = "她";
            assert!(scorer.score_texts(TextScoringContext::Host(context), &[text], None).is_some());
            assert!(scorer.cache_for_test().get(context, text).is_none());

            let dummy = Default::default();
            scorer
                .cache_for_test()
                .insert((context.to_owned(), text.to_owned()), dummy);
            assert_ne!(scorer.score_texts(TextScoringContext::Host(context), &[text], None), Some(vec![dummy]),);
            assert_eq!(scorer.cache_for_test().get(context, text), Some(dummy));
        }

        #[test]
        fn linear_schema_requires_order_and_accumulates_in_f32() {
            let shipped =
                std::fs::read(repo_root().join("assets/reranker/reranker.json")).unwrap();
            LinearRerankerWeights::from_bytes(&shipped)
                .expect("shipped reranker weights should parse");

            let bytes =
                std::fs::read(repo_root().join("tests/fixtures/reranker-linear.json")).unwrap();
            let mut raw: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
            let load = |value: &serde_json::Value| {
                LinearRerankerWeights::from_bytes(&serde_json::to_vec(value).unwrap())
            };
            raw["weights"][0] = serde_json::json!(16777216);
            raw["weights"][1] = serde_json::json!(1);
            raw["weights"][2] = serde_json::json!(-16_777_216);
            let score = load(&raw).unwrap().score(&[1.0; features::FEATURE_COUNT]);
            assert!((score.unwrap() - 0.9).abs() < 1e-6, "score={score:?}");
            raw["feature_names"].as_array_mut().unwrap().swap(0, 1);
            assert!(load(&raw).is_err());
            raw["feature_names"].as_array_mut().unwrap().pop();
            assert!(load(&raw).is_err());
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
            let candidates = [
                make_candidate(1, "事实", "shishi", -100_000, Vec::new()),
                make_candidate(2, "实施", "shishi", -100_000, Vec::new()),
            ];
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
            let single = make_candidate(
                1,
                "施工现场",
                "sgxc",
                0,
                vec![CandidateAttribute::Abbreviation],
            );
            assert_eq!(reranker.rerank_variants(None, "", &[], None), Some(Vec::new()));
            assert_eq!(reranker.rerank_variants(None, "", &[input(&single)], None), Some(vec![0]));

            let gibberish = make_candidate(
                1,
                "森高夕次",
                "sgxc",
                0,
                vec![CandidateAttribute::Abbreviation],
            );
            let natural = make_candidate(
                2,
                "施工现场",
                "sgxc",
                0,
                vec![CandidateAttribute::Abbreviation],
            );
            let order = reranker
                .rerank_variants(None, "", &[input(&gibberish), input(&natural)], None)
                .expect("variant rerank should succeed");
            assert_eq!(order, vec![1, 0]);

            let exact_bad = make_candidate(1, "今田天起", "jintiantianqi", 0, Vec::new());
            let exact_good = make_candidate(2, "今天天气", "jintiantianqi", 0, Vec::new());
            let abbr = make_candidate(
                3,
                "斤添田契",
                "jintiantianqi",
                0,
                vec![CandidateAttribute::Abbreviation],
            );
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
            let candidates = [
                make_candidate(1, "继续作战", "jixzz", -91_985, vec![CandidateAttribute::Abbreviation]),
                make_candidate(2, "继续战争", "jixzz", -92_240, vec![CandidateAttribute::Abbreviation]),
                make_candidate(3, "继续征战", "jixzz", -92_382, vec![CandidateAttribute::Abbreviation]),
                make_candidate(4, "机械制造", "jixzz", -93_078, vec![CandidateAttribute::Abbreviation]),
                make_candidate(5, "继续增长", "jixzz", -94_151, vec![CandidateAttribute::Abbreviation]),
            ];
            let refs: Vec<_> = candidates.iter().map(input).collect();
            let order = reranker
                .rerank_variants(None, "", &refs, None)
                .expect("variant rerank should succeed");
            assert_eq!(order[0], 3, "短词应去除 EOS 误罚后由神经分转正");
        }

        #[test]
        fn rerank_variants_keeps_short_exact_incumbent_only_on_small_margins() {
            let reranker = open_test_reranker();
            let close = [
                make_candidate(1, "本地部署", "bendibushu", -151_541, Vec::new()),
                make_candidate(2, "本地不熟", "bendibushu", -156_671, Vec::new()),
                make_candidate(3, "本地步数", "bendibushu", -157_970, Vec::new()),
                make_candidate(4, "本地部属", "bendibushu", -164_632, Vec::new()),
                make_candidate(5, "本地不输", "bendibushu", -165_319, Vec::new()),
                make_candidate(6, "本地布书", "bendibushu", -177_009, Vec::new()),
            ];
            let refs: Vec<_> = close.iter().map(input).collect();
            let order = reranker
                .rerank_variants(None, "", &refs, None)
                .expect("variant rerank should succeed");
            assert_eq!(order[0], 0, "小神经分差不应推翻短全拼首选");

            // Equal text isolates the prior from the LM. Keep the gap below 0.3.
            let mixed = [
                make_candidate(1, "本地部署", "bendibushu", -2048, vec![CandidateAttribute::Abbreviation]),
                make_candidate(2, "本地部署", "bendibushu", 0, Vec::new()),
            ];
            let refs: Vec<_> = mixed.iter().map(input).collect();
            let order = reranker
                .rerank_variants(None, "", &refs, None)
                .expect("mixed batch");
            assert_eq!(order[0], 1, "后续全拼候选不应触发对简拼首选的保护");

            let clear = [
                make_candidate(1, "会已推迟", "bendibushu", -150_445, Vec::new()),
                make_candidate(2, "会议推迟", "bendibushu", -156_012, Vec::new()),
            ];
            let refs: Vec<_> = clear.iter().map(input).collect();
            let order = reranker
                .rerank_variants(None, "", &refs, None)
                .expect("variant rerank should succeed");
            assert_eq!(order[0], 1, "明显的神经分优势仍应完成置换");
        }

        #[test]
        fn engine_reading_controls_polyphonic_alignment() {
            let candidate = make_candidate(1, "银行", "yinhang", 0, Vec::new());
            let rows = features::build_feature_rows(
                "yin'hang",
                &[
                    RerankCandidate {
                        reading: Some(&["yin", "xing"]),
                        ..input(&candidate)
                    },
                    RerankCandidate {
                        reading: Some(&["yin", "hang"]),
                        ..input(&candidate)
                    },
                ],
                &[LmTextScore::default(); 2],
                FuzzyPinyinConfig::default(),
                LinearEosPolicy::Include,
            );
            assert_eq!(&rows[0][15..18], &[0.0; 3]);
            assert_eq!(&rows[1][15..18], &[1.0; 3]);
            assert_eq!(&rows[1][20..], &[1.0, 2.0, 0.0, 1.0, 0.0, 0.0, 0.0]);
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
            let cand_bad = make_candidate(
                1,
                "今天天气真豪",
                "jintiantianqizhenhao",
                -100_000,
                vec![CandidateAttribute::Gram],
            );
            let cand_good = make_candidate(
                2,
                "今天天气真好",
                "jintiantianqizhenhao",
                -110_000,
                Vec::new(),
            );
            let rows = features::build_feature_rows(
                "jintiantianqizhenhao",
                &[
                    RerankCandidate {
                        segment_count: 4,
                        single_char_tokens: 2,
                        is_exact_word: false,
                        ..input(&cand_bad)
                    },
                    RerankCandidate {
                        segment_count: 3,
                        is_exact_word: false,
                        ..input(&cand_good)
                    },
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
            // Linear scores pin the aggregated feature rows without mirroring every column.
            assert_close(weights.score(&rows[0]).unwrap(), -1.5004782, 1e-3, "score0");
            assert_close(weights.score(&rows[1]).unwrap(), -0.3855612, 1e-3, "score1");

            // Polyphonic characters (银行 hang, 长城 chang) must still resolve full_pinyin_match/seg_match = 1.0.
            for (code, text) in [
                ("zhongguorenminyinhang", "中国人民银行"),
                ("zhoumoxiangqukanchangchengwenwuzhan", "周末想去看长城文物展"),
            ] {
                let cand = make_candidate(1, text, code, -100_000, Vec::new());
                let poly_rows = features::build_feature_rows(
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
            let (fuzzy_syllables, fuzzy_seg, fuzzy_ratio) = features::resolve_syllables_for_code(
                "woxihuanzongguo",
                "我喜欢中国",
                fuzzy_zh_z,
            );
            assert_eq!(fuzzy_syllables, vec!["wo", "xi", "huan", "zong", "guo"]);
            assert_close(fuzzy_seg as f32, 1.0, 1e-6, "fuzzy seg_match");
            assert_close(fuzzy_ratio as f32, 1.0, 1e-6, "fuzzy seg_full_ratio");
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
            assert!(cache.get("", &format!("s{}", ort_backend::MAX_NLL_CACHE_ENTRIES + 1)).is_some());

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
                compact_cache.insert((String::new(), format!("k{i}")), score(i as f32, 0.0));
            }
            for round in 0..3 {
                for i in 0..ort_backend::MAX_NLL_CACHE_ENTRIES {
                    let val = (i + round * 10_000) as f32;
                    compact_cache.insert((String::new(), format!("k{i}")), score(val, 1.0));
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

            for vocab in [
                vec![
                    ("<pad>", -1),
                    ("<unk>", 1),
                    ("<s>", 2),
                    ("</s>", 3),
                ],
                vec![
                    ("<pad>", 0),
                    ("<unk>", 0),
                    ("<s>", 2),
                    ("</s>", 3),
                ],
                vec![
                    ("<pad>", 0),
                    ("<unk>", 1),
                    ("<s>", 2),
                    ("</s>", 3),
                    ("huge", i64::MAX),
                ],
            ] {
                let error = BpeTokenizer::from_bytes(&tokenizer_bytes(&vocab))
                    .err()
                    .expect("invalid token ids should be rejected");
                assert_eq!(error.code(), ErrorCode::CorruptPack);
            }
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
            assert_eq!(ort_backend::select_top_k(&[1.0], &wide, 2), vec![CharPrediction { ch: '你', logit: 1.0 }]);
        }

        #[test]
        fn predict_next_returns_descending_conditioned_and_windowed_characters() {
            let reranker = open_test_reranker();
            let predictions = reranker
                .predict_next("今天天气", 8, None)
                .expect("prediction should succeed");
            assert!(!predictions.is_empty());
            assert!(predictions.len() <= 8);
            assert!(predictions.iter().all(|p| is_unified_cjk(p.ch)));
            assert!(predictions.windows(2).all(|pair| pair[0].logit >= pair[1].logit));

            // The prediction reads the same last position as the candidate scoring path.
            let mut buffer = [0u8; 4];
            let top_text: &str = predictions[0].ch.encode_utf8(&mut buffer);
            let logit = reranker
                .inner
                .scorer
                .score_next_characters("今天天气".into(), std::iter::once(top_text), None, None)
                .expect("scoring should succeed")[0];
            assert_close(logit, predictions[0].logit, 1e-5, "top logit");

            // Left context changes conditional predictions.
            assert_ne!(reranker.predict_next("小红对小明说", 5, None).unwrap(), reranker.predict_next("小明对小红说", 5, None).unwrap());

            // Empty input, zero limit, and unbounded top_k boundaries.
            assert!(!reranker.predict_next("", 4, None).unwrap().is_empty());
            assert!(reranker.predict_next("今天天气", 0, None).unwrap().is_empty());
            let all = reranker.predict_next("今天天气", usize::MAX, None).unwrap();
            assert!(all.len() > 1_000);
            assert!(all.iter().all(|prediction| is_unified_cjk(prediction.ch)));
            assert!(all.windows(2).all(|pair| pair[0].logit >= pair[1].logit));

            // Only the trailing context window is scored.
            let long: String = "一二三四五六七八九十".repeat(4);
            let tail: String = long
                .chars()
                .skip(long.chars().count() - RERANKER_CONTEXT_CHARS)
                .collect();
            assert_eq!(
                reranker.predict_next(long.as_str(), 5, None),
                reranker.predict_next(tail.as_str(), 5, None)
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

        #[test]
        fn last_logits_cache_lru_key_matching_and_lifecycle() {
            use ort_backend::{
                ContextSource, LastLogitsCache, LastLogitsCacheKey, SpecialTokens,
            };

            let special_a = SpecialTokens {
                pad_id: 0,
                unk_id: 1,
                bos_id: 2,
                eos_id: 3,
            };
            let special_b = SpecialTokens {
                eos_id: 4,
                ..special_a
            };
            let key = |model_id, context_source, special_tokens, tokens: &[i64]| {
                LastLogitsCacheKey {
                    model_id,
                    context_source,
                    special_tokens,
                    prefix_tokens: tokens.to_vec().into_boxed_slice(),
                }
            };

            // Zero-capacity cache never retains entries.
            let mut disabled = LastLogitsCache::with_capacity(0);
            disabled.insert(
                disabled.generation(),
                key(1, ContextSource::Session, special_a, &[2, 10]),
                &[1.0, 2.0],
            );
            assert!(disabled.is_empty());

            // Single-entry MRU retains only the most recent context.
            let mut mru = LastLogitsCache::with_capacity(1);
            let g0 = mru.generation();
            mru.insert(g0, key(1, ContextSource::Session, special_a, &[2, 10]), &[1.0, 2.0]);
            mru.insert(g0, key(1, ContextSource::Session, special_a, &[2, 20]), &[3.0, 4.0]);
            assert_eq!(mru.len(), 1);
            assert_eq!(
                mru.get(1, ContextSource::Session, special_a, &[2, 10]),
                None
            );
            assert_eq!(
                mru.get(1, ContextSource::Session, special_a, &[2, 20]),
                Some([3.0, 4.0].as_slice())
            );

            // Key distinguishes model_id, context_source, special_tokens, and prefix_tokens.
            assert_eq!(
                mru.get(2, ContextSource::Session, special_a, &[2, 20]),
                None
            );
            assert_eq!(
                mru.get(1, ContextSource::Host, special_a, &[2, 20]),
                None
            );
            assert_eq!(
                mru.get(1, ContextSource::Session, special_b, &[2, 20]),
                None
            );

            // Bounded LRU evicts only the least recently used entry.
            let mut lru = LastLogitsCache::with_capacity(2);
            let gl = lru.generation();
            lru.insert(gl, key(1, ContextSource::Session, special_a, &[2, 1]), &[1.0]);
            lru.insert(gl, key(1, ContextSource::Session, special_a, &[2, 2]), &[2.0]);
            // Touch [2, 1] so [2, 2] becomes LRU.
            assert_eq!(
                lru.get(1, ContextSource::Session, special_a, &[2, 1]),
                Some([1.0].as_slice())
            );
            lru.insert(gl, key(1, ContextSource::Session, special_a, &[2, 3]), &[3.0]);
            assert_eq!(lru.stats().evictions, 1);
            assert_eq!(
                lru.get(1, ContextSource::Session, special_a, &[2, 2]),
                None
            );
            assert_eq!(
                lru.get(1, ContextSource::Session, special_a, &[2, 1]),
                Some([1.0].as_slice())
            );
            assert_eq!(
                lru.get(1, ContextSource::Session, special_a, &[2, 3]),
                Some([3.0].as_slice())
            );

            // Switching model_id drops prior model entries.
            lru.insert(gl, key(2, ContextSource::Session, special_a, &[2, 9]), &[9.0]);
            assert_eq!(lru.len(), 1);
            assert_eq!(
                lru.get(1, ContextSource::Session, special_a, &[2, 1]),
                None
            );
            assert_eq!(
                lru.get(2, ContextSource::Session, special_a, &[2, 9]),
                Some([9.0].as_slice())
            );

            // Clearing invalidates stale-generation inserts and releases allocated memory.
            let stale_gen = lru.generation();
            lru.clear();
            assert!(lru.is_empty());
            assert_eq!(lru.allocated_bytes(), 0);
            lru.insert(
                stale_gen,
                key(2, ContextSource::Session, special_a, &[2, 9]),
                &[9.0],
            );
            assert!(lru.is_empty());
        }

        #[test]
        fn last_logits_cache_shares_between_rerank_and_predict_with_bitwise_parity() {
            let reranker = open_test_reranker();
            let scorer = &reranker.inner.scorer;
            let ctx = "今天天气";
            let cands_a = ["好", "坏", "热", "冷"];
            let cands_b = ["雨", "雪", "晴", "风", "阴"];

            // Uncached baseline via Host context (must bypass cache completely).
            scorer.reset_onnx_call_count();
            scorer.last_logits_cache_for_test().reset_stats();
            let baseline_preds = reranker
                .predict_next(TextScoringContext::Host(ctx), 16, None)
                .expect("host prediction");
            let baseline_a = scorer
                .score_next_characters(
                    TextScoringContext::Host(ctx),
                    cands_a.iter().copied(),
                    None,
                    None,
                )
                .expect("host score a");
            let baseline_b = scorer
                .score_next_characters(
                    TextScoringContext::Host(ctx),
                    cands_b.iter().copied(),
                    None,
                    None,
                )
                .expect("host score b");
            assert_eq!(scorer.onnx_call_count(), 3);
            assert!(scorer.last_logits_cache_for_test().is_empty());
            assert_eq!(scorer.last_logits_cache_for_test().stats().bypasses, 3);

            // Repeated refresh, predict-then-input, and different candidate sets share 1 ONNX call.
            scorer.reset_onnx_call_count();
            scorer.last_logits_cache_for_test().reset_stats();
            let preds_first = reranker
                .predict_next(ctx, 16, None)
                .expect("cached prediction first");
            let preds_repeat = reranker
                .predict_next(ctx, 16, None)
                .expect("cached prediction repeat");
            let scores_a = scorer
                .score_next_characters(ctx.into(), cands_a.iter().copied(), None, None)
                .expect("cached score a");
            let scores_b = scorer
                .score_next_characters(ctx.into(), cands_b.iter().copied(), None, None)
                .expect("cached score b");
            assert_eq!(scorer.onnx_call_count(), 1, "all 4 calls must share 1 forward pass");
            let stats = scorer.last_logits_cache_for_test().stats();
            assert_eq!((stats.hits, stats.misses, stats.entries), (3, 1, 1));

            // Bitwise equality of logits and predictions.
            assert_eq!(preds_first.len(), baseline_preds.len());
            for (actual, expected) in preds_first.iter().zip(&baseline_preds) {
                assert_eq!(actual.ch, expected.ch);
                assert_eq!(actual.logit.to_bits(), expected.logit.to_bits());
            }
            for (actual, expected) in preds_repeat.iter().zip(&baseline_preds) {
                assert_eq!(actual.ch, expected.ch);
                assert_eq!(actual.logit.to_bits(), expected.logit.to_bits());
            }
            for (actual, expected) in scores_a.iter().zip(&baseline_a) {
                assert_eq!(actual.to_bits(), expected.to_bits());
            }
            for (actual, expected) in scores_b.iter().zip(&baseline_b) {
                assert_eq!(actual.to_bits(), expected.to_bits());
            }

            // Different candidate order/subsets via rerank_characters match uncached bitwise.
            let cand_structs_a: Vec<Candidate> = cands_a
                .iter()
                .enumerate()
                .map(|(i, text)| make_candidate(i as u32 + 1, text, "a", -10_000, Vec::new()))
                .collect();
            let cand_refs_a: Vec<(&Candidate, Option<(f64, i32)>)> =
                cand_structs_a.iter().map(|c| (c, None)).collect();
            let order_cached = reranker
                .rerank_characters(ctx, &cand_refs_a, None)
                .expect("cached rerank");
            let order_host = reranker
                .rerank_characters(TextScoringContext::Host(ctx), &cand_refs_a, None)
                .expect("host rerank");
            assert_eq!(order_cached, order_host);
            assert_eq!(scorer.onnx_call_count(), 2, "only Host call should run ONNX");

            // Backspace-retype toggling between ctx and ctx2 hits the small bounded LRU.
            let ctx2 = "小红对小明说";
            scorer.reset_onnx_call_count();
            let _ = reranker.predict_next(ctx2, 8, None).unwrap();
            let _ = reranker.predict_next(ctx, 8, None).unwrap();
            let _ = reranker.predict_next(ctx2, 8, None).unwrap();
            assert_eq!(scorer.onnx_call_count(), 1, "only ctx2 miss should run ONNX");

            // Trailing 24-char truncation shares the exact encoded token sequence key.
            let long: String = "一二三四五六七八九十".repeat(4);
            let tail: String = long
                .chars()
                .skip(long.chars().count() - RERANKER_CONTEXT_CHARS)
                .collect();
            scorer.reset_onnx_call_count();
            let long_preds = reranker.predict_next(long.as_str(), 8, None).unwrap();
            let tail_preds = reranker.predict_next(tail.as_str(), 8, None).unwrap();
            assert_eq!(scorer.onnx_call_count(), 1, "identical truncated token tail must hit");
            for (actual, expected) in long_preds.iter().zip(&tail_preds) {
                assert_eq!(actual.ch, expected.ch);
                assert_eq!(actual.logit.to_bits(), expected.logit.to_bits());
            }

            // Two separate CharLogitsCache handles do not share entries, and switching models clears stale entries.
            let cache_a = CharLogitsCache::new();
            let cache_b = CharLogitsCache::new();
            scorer.reset_onnx_call_count();
            let order_a = reranker
                .rerank_characters_with_cache(ctx, &cand_refs_a, &cache_a, None)
                .unwrap();
            assert_eq!(scorer.onnx_call_count(), 1);
            assert_eq!(cache_a.len(), 1);
            assert!(cache_b.is_empty());
            let order_b = reranker
                .rerank_characters_with_cache(ctx, &cand_refs_a, &cache_b, None)
                .unwrap();
            assert_eq!(scorer.onnx_call_count(), 2, "separate session caches must not share");
            assert_eq!(order_a, order_b);

            // Second model instance gets a distinct model_id and clears prior model's entry in cache_a.
            let reranker_v2 = open_test_reranker();
            assert_ne!(
                reranker.inner.scorer.model_id(),
                reranker_v2.inner.scorer.model_id()
            );
            reranker_v2.inner.scorer.reset_onnx_call_count();
            let order_v2 = reranker_v2
                .rerank_characters_with_cache(ctx, &cand_refs_a, &cache_a, None)
                .unwrap();
            assert_eq!(
                reranker_v2.inner.scorer.onnx_call_count(),
                1,
                "switched model must miss old model cache entry"
            );
            assert_eq!(cache_a.len(), 1);
            assert_eq!(order_v2, order_a);
        }

        #[test]
        #[ignore = "release benchmark measuring last-logits cache latency, hit rate, and memory"]
        fn benchmark_last_logits_cache_release() {
            use std::time::Instant;

            fn percentile_us(samples: &[u128], p: f64) -> f64 {
                let mut sorted = samples.to_vec();
                sorted.sort_unstable();
                let idx = ((sorted.len().saturating_sub(1)) as f64 * p).round() as usize;
                sorted[idx] as f64 / 1000.0
            }

            let reranker = open_test_reranker();
            let scorer = &reranker.inner.scorer;
            let cands_a: Vec<Candidate> = ["好", "坏", "热", "冷", "雨", "雪", "晴", "风"]
                .iter()
                .enumerate()
                .map(|(i, text)| make_candidate(i as u32 + 1, text, "a", -10_000, Vec::new()))
                .collect();
            let refs_a: Vec<(&Candidate, Option<(f64, i32)>)> =
                cands_a.iter().map(|c| (c, None)).collect();
            let cands_b: Vec<Candidate> = ["你", "我", "他", "她", "它", "们", "的", "了"]
                .iter()
                .enumerate()
                .map(|(i, text)| make_candidate(i as u32 + 1, text, "b", -10_000, Vec::new()))
                .collect();
            let refs_b: Vec<(&Candidate, Option<(f64, i32)>)> =
                cands_b.iter().map(|c| (c, None)).collect();

            // Warm up ONNX Runtime once before timing.
            let _ = reranker.predict_next(TextScoringContext::Host("预热上下文"), 8, None);

            // Realistic workload: sequence of (context, op) covering repeated refresh,
            // backspace/retype, predict-then-input, different candidate sets, and context toggles.
            let contexts = [
                "今天天气真",
                "小红对小明说",
                "这份方案下月",
                "今天天气真",
                "这条河里有很多",
            ];
            let mut workload: Vec<(&str, u8)> = Vec::new();
            for &ctx in &contexts {
                workload.push((ctx, 0)); // predict_next
                workload.push((ctx, 1)); // rerank_characters set A (after predict)
                workload.push((ctx, 1)); // repeated refresh set A
                workload.push((ctx, 2)); // different candidate set B
                workload.push((ctx, 1)); // backspace & retype set A
            }
            // Add context-toggle sequence (A -> B -> A -> B).
            for _ in 0..5 {
                workload.push(("今天天气真", 1));
                workload.push(("小红对小明说", 1));
            }

            let run_pass = |label: &str, mode: u8| {
                let mut latencies_ns = Vec::with_capacity(workload.len());
                scorer.reset_onnx_call_count();
                let cache_mru = CharLogitsCache::with_capacity(1);
                let cache_lru = CharLogitsCache::with_capacity(4);
                let (hits, misses, alloc_bytes) = {
                    for &(ctx, op) in &workload {
                        let start = Instant::now();
                        match (mode, op) {
                            (0, 0) => {
                                let _ = reranker.predict_next(TextScoringContext::Host(ctx), 32, None);
                            }
                            (0, 1) => {
                                let _ = reranker.rerank_characters(TextScoringContext::Host(ctx), &refs_a, None);
                            }
                            (0, _) => {
                                let _ = reranker.rerank_characters(TextScoringContext::Host(ctx), &refs_b, None);
                            }
                            (1, 0) => {
                                let _ = scorer.predict_next_characters(ctx.into(), 32, Some(&cache_mru.inner), None);
                            }
                            (1, 1) => {
                                let _ = reranker.rerank_characters_with_cache(ctx, &refs_a, &cache_mru, None);
                            }
                            (1, _) => {
                                let _ = reranker.rerank_characters_with_cache(ctx, &refs_b, &cache_mru, None);
                            }
                            (_, 0) => {
                                let _ = scorer.predict_next_characters(ctx.into(), 32, Some(&cache_lru.inner), None);
                            }
                            (_, 1) => {
                                let _ = reranker.rerank_characters_with_cache(ctx, &refs_a, &cache_lru, None);
                            }
                            (_, _) => {
                                let _ = reranker.rerank_characters_with_cache(ctx, &refs_b, &cache_lru, None);
                            }
                        }
                        latencies_ns.push(start.elapsed().as_nanos());
                    }
                    match mode {
                        0 => (0, workload.len() as u64, 0),
                        1 => {
                            let guard = cache_mru.inner.lock().unwrap();
                            (guard.stats().hits, guard.stats().misses, guard.allocated_bytes())
                        }
                        _ => {
                            let guard = cache_lru.inner.lock().unwrap();
                            (guard.stats().hits, guard.stats().misses, guard.allocated_bytes())
                        }
                    }
                };
                let onnx_calls = scorer.onnx_call_count();
                let hit_rate = if hits + misses > 0 {
                    hits as f64 / (hits + misses) as f64 * 100.0
                } else {
                    0.0
                };
                println!(
                    "{label}: ops={} onnx_calls={onnx_calls} hits={hits} misses={misses} hit_rate={hit_rate:.1}% p50={:.3}us p95={:.3}us p99={:.3}us cache_bytes={alloc_bytes}",
                    workload.len(),
                    percentile_us(&latencies_ns, 0.50),
                    percentile_us(&latencies_ns, 0.95),
                    percentile_us(&latencies_ns, 0.99),
                );
            };

            run_pass("uncached(Host)", 0);
            run_pass("cache(cap=1)", 1);
            run_pass("cache(cap=4)", 2);
        }

        #[test]
        #[ignore = "release micro-benchmark for tokenizer encoding counts and latency"]
        fn benchmark_tokenizer_encoding_release() {
            use std::hint::black_box;
            use std::time::Instant;

            let reranker = open_test_reranker();
            let scorer = &reranker.inner.scorer;
            let tok = scorer.tokenizer();
            let long_ctx = "今天天气真的非常好我们下午打算一起去图书馆看书学习然后再去吃饭".repeat(2);
            let long_cand = "人工智能和自然语言处理技术在中文输入法重排中的应用正在快速发展并且效果越来越好";
            let mixed_cand = "Hello世界123!使用Rust和ONNXRuntime进行推理🚀未知𐐷测试";
            let short_cands = [
                "你好",
                "今天",
                "天气",
                "真好",
                "不错",
                "谢谢",
                "再见",
                "晚上",
            ];
            let dup_cands = [
                "今天天气",
                "今天天气",
                "明天天气",
                "今天天气",
                "明天天气",
                "后天天气",
                "今天天气",
                "后天天气",
            ];
            let long_cands = [
                long_cand,
                "我们明天早上八点出发去机场记得带上身份证和登机牌不要迟到",
                "这套系统能够在本地低延迟环境下完成候选词排序和上下文预测",
                "请确认所有测试用例在优化前后输出的词元编号和得分完全一致",
            ];
            let mixed_cands = [
                mixed_cand,
                "GitHub Actions CI/CD 自动化测试v1.2.3!",
                "OpenAI GPT-4 与 YivacyIME 混合输入测试@2026",
                "特殊符号：<>[]{}()!@#$%^&*_+=-~`\\|;:'\",./?",
            ];

            let scenarios: [(&str, &str, &[&str]); 5] = [
                ("short", "我们下午", &short_cands),
                ("long", "这是一个用于测试长句编码性能的左侧上下文", &long_cands),
                ("duplicate", "今天天气", &dup_cands),
                ("truncated", long_ctx.as_str(), &short_cands),
                ("mixed", "Testing中英文混合123!", &mixed_cands),
            ];

            let iters = 2000usize;
            for (name, ctx, cands) in scenarios {
                for _ in 0..50 {
                    let out = scorer.prepare_batch(black_box(ctx), black_box(cands), true);
                    black_box(out);
                }
                tok.reset_encode_counts();
                let start = Instant::now();
                let mut checksum = 0usize;
                for _ in 0..iters {
                    let batch = scorer
                        .prepare_batch(black_box(ctx), black_box(cands), true)
                        .unwrap();
                    checksum += batch
                        .rows
                        .iter()
                        .map(|r| r.total_len() + r.candidate_start)
                        .sum::<usize>();
                    black_box(batch.input_data);
                }
                let elapsed = start.elapsed();
                let (ctx_enc, cand_enc) = tok.encode_counts();
                println!(
                    "BATCH {name}: iters={iters} ctx_enc={ctx_enc} cand_enc={cand_enc} total_enc={} avg_us={:.3} checksum={checksum}",
                    ctx_enc + cand_enc,
                    elapsed.as_secs_f64() * 1e6 / iters as f64,
                );
            }

            for (name, ctx) in [
                ("short_prefix", "今天天气"),
                ("trunc_prefix", long_ctx.as_str()),
                ("mixed_prefix", "Hello世界123!"),
            ] {
                let mut buf = [0i64; 1 + RERANKER_CONTEXT_CHARS];
                for _ in 0..50 {
                    let plen = tok
                        .encode_context_prefix_into(black_box(ctx), RERANKER_MAX_SEQUENCE_LENGTH, &mut buf)
                        .unwrap();
                    black_box(&buf[..plen]);
                }
                tok.reset_encode_counts();
                let start = Instant::now();
                let mut checksum = 0usize;
                for _ in 0..iters {
                    let plen = tok
                        .encode_context_prefix_into(black_box(ctx), RERANKER_MAX_SEQUENCE_LENGTH, &mut buf)
                        .unwrap();
                    checksum += plen;
                    black_box(&buf[..plen]);
                }
                let elapsed = start.elapsed();
                let (ctx_enc, _) = tok.encode_counts();
                println!(
                    "PREFIX {name}: iters={iters} ctx_enc={ctx_enc} avg_us={:.3} checksum={checksum}",
                    elapsed.as_secs_f64() * 1e6 / iters as f64,
                );
            }
        }

        #[test]
        fn tokenizer_batch_and_bpe_merges_match_reference_semantics() {
            let assets = reranker_test_assets();
            let tok = BpeTokenizer::from_bytes(&assets.tokenizer_bytes).unwrap();
            let reranker = open_test_reranker();
            let scorer = &reranker.inner.scorer;

            let long_ctx = "一二三四五六七八九十甲乙丙丁戊己庚辛壬癸子丑寅卯辰巳午未申酉戌亥";
            let cases: &[(&str, &[&str])] = &[
                ("", &["你好", "Hello世界123!", "未知𐐷🚀", "特殊<>[]{}!@#$%^&*"]),
                ("今天天气", &["真好", "真好", "不错", "Hello", "真好"]),
                (long_ctx, &["看书", "学习", "a", "中英文mixed!"]),
                ("Hello世界123!", &["\t\n ", "𐐷", "你好世界", "Hello"]),
            ];

            for &(ctx, cands) in cases {
                // Verify prepare_batch produces exact token IDs, candidate_start, EOS, and padding.
                for deduplicate in [false, true] {
                    let batch = scorer
                        .prepare_batch(ctx, cands, deduplicate)
                        .expect("batch should encode");
                    assert_eq!(batch.batch_size, cands.len());
                    let expected_rows: Vec<(Vec<i64>, usize)> = cands
                        .iter()
                        .map(|cand| {
                            tok.encode_with_context(ctx, cand, RERANKER_MAX_SEQUENCE_LENGTH)
                                .expect("candidate should fit")
                        })
                        .collect();
                    let expected_seq_len = expected_rows.iter().map(|(ids, _)| ids.len()).max().unwrap();
                    assert_eq!(batch.seq_len, expected_seq_len);
                    for (row_idx, ((expected_ids, expected_start), row)) in
                        expected_rows.iter().zip(&batch.rows).enumerate()
                    {
                        let offset = row_idx * batch.seq_len;
                        let actual_slice = &batch.input_data[offset..offset + batch.seq_len];
                        assert_eq!(row.candidate_start, *expected_start);
                        assert_eq!(&actual_slice[..expected_ids.len()], expected_ids.as_slice());
                        assert!(actual_slice[expected_ids.len()..].iter().all(|&id| id == tok.pad_id));
                    }
                }

                // Verify prefix helper matches encode_with_context(ctx, "", max_seq_len).
                let mut prefix_buf = [0i64; 1 + RERANKER_CONTEXT_CHARS];
                let prefix_len = tok
                    .encode_context_prefix_into(ctx, RERANKER_MAX_SEQUENCE_LENGTH, &mut prefix_buf)
                    .unwrap();
                let (expected_prefix, expected_prefix_len) = tok
                    .encode_with_context(ctx, "", RERANKER_MAX_SEQUENCE_LENGTH)
                    .unwrap();
                assert_eq!(prefix_len, expected_prefix_len);
                assert_eq!(&prefix_buf[..prefix_len], &expected_prefix[..expected_prefix_len]);
            }

            // Verify duplicate candidates encode only once in prepare_batch(deduplicate=true),
            // and left_context encodes at most once per batch.
            let dup_cands = ["今天天气", "今天天气", "明天天气", "今天天气", "后天天气"];
            scorer.tokenizer().reset_encode_counts();
            let _ = scorer.prepare_batch("我们下午", &dup_cands, true).unwrap();
            assert_eq!(scorer.tokenizer().encode_counts(), (1, 3));

            // Verify score_uncached_batch matches score_texts (with duplicates and Host context).
            let direct = scorer
                .score_uncached_batch(
                    "今天天气",
                    &dup_cands,
                    None,
                    #[cfg(feature = "evaluation-diagnostics")]
                    &mut Vec::new(),
                )
                .unwrap();
            let via_score_texts = scorer
                .score_texts(TextScoringContext::Host("今天天气"), &dup_cands, None)
                .unwrap();
            assert_eq!(direct.len(), via_score_texts.len());
            for (a, b) in direct.iter().zip(&via_score_texts) {
                assert_eq!(a.mean_nll.to_bits(), b.mean_nll.to_bits());
                assert_eq!(a.sum_nll.to_bits(), b.sum_nll.to_bits());
                assert_eq!(a.mean_nll_no_eos.to_bits(), b.mean_nll_no_eos.to_bits());
                assert_eq!(a.sum_nll_no_eos.to_bits(), b.sum_nll_no_eos.to_bits());
                assert_eq!(a.eos_nll.to_bits(), b.eos_nll.to_bits());
            }

            // Verify Host context does not populate shared LmScoreCache even with duplicate candidates.
            let host_ctx = "隐私测试上下文";
            let _ = scorer
                .score_texts(TextScoringContext::Host(host_ctx), &dup_cands, None)
                .unwrap();
            for &cand in &dup_cands {
                assert!(scorer.cache_for_test().get(host_ctx, cand).is_none());
            }

            // Verify non-empty BPE merges match exact rank-ordered merge semantics,
            // including CJK/ASCII boundaries, overlapping triples, unknown chars, and truncation.
            let bpe_json = serde_json::to_vec(&serde_json::json!({
                "model": {
                    "vocab": {
                        "<pad>": 0,
                        "<unk>": 1,
                        "<s>": 2,
                        "</s>": 3,
                        "a": 4,
                        "b": 5,
                        "c": 6,
                        "ab": 7,
                        "abc": 8,
                        "aa": 9,
                        "你": 10,
                        "好": 11,
                        "你好": 12,
                        "世": 13,
                        "界": 14,
                    },
                    "merges": [
                        ["a", "b"],
                        ["ab", "c"],
                        ["a", "a"],
                        ["你", "好"],
                    ],
                },
            }))
            .unwrap();
            let bpe = BpeTokenizer::from_bytes(&bpe_json).unwrap();
            assert_eq!(bpe.encode_raw("abc"), vec![8]); // a+b -> ab, ab+c -> abc
            assert_eq!(bpe.encode_raw("aaa"), vec![9, 4]); // left-to-right aa + a
            assert_eq!(bpe.encode_raw("你好abc世界!"), vec![12, 8, 13, 14, 1]);
            assert_eq!(bpe.encode_raw("a你b好"), vec![4, 10, 5, 11]); // isolated by CJK split
            assert_eq!(bpe.token_id("ab"), Some(7));
            assert_eq!(bpe.token_id("你"), Some(10));
            assert_eq!(bpe.token_id("a"), Some(4));
            assert_eq!(bpe.token_id("z"), None);
            assert_eq!(bpe.token_id(""), None);
            let (ids, start) = bpe.encode_with_context("你好abc", "你好", 6).unwrap();
            assert_eq!(ids, vec![2, 12, 8, 12, 3]);
            assert_eq!(start, 3);
            let mut pbuf = [0i64; 1 + RERANKER_CONTEXT_CHARS];
            let plen = bpe.encode_context_prefix_into("你好abc", 4, &mut pbuf).unwrap();
            assert_eq!(plen, 3);
            assert_eq!(&pbuf[..plen], &[2, 12, 8]);
        }
    };
    (reranker_disabled) => {
        use super::*;

        #[test]
        fn disabled_reranker_returns_unsupported_pack() {
            assert_eq!(NeuralReranker::open_from_bytes(&[], &[], &[], None).unwrap_err(), YivacyError::new(ErrorCode::UnsupportedPack));
            assert!(NeuralReranker.predict_next("今天天气", 4, None).is_none());
        }
    };
}
