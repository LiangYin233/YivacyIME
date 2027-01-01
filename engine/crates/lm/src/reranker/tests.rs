macro_rules! yivacy_tests {
    (reranker) => {
        use super::*;
        use std::path::{Path, PathBuf};
        use yivacy_types::{Candidate, CandidateAttribute, CandidateSource, ErrorCode};

        fn repo_root() -> PathBuf {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../..")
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
                onnx_bytes: std::fs::read(dir.join("yivacyime_lm_v6.int8.onnx")).unwrap(),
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
                reading: &[],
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

        fn encode_raw(tok: &BpeTokenizer, text: &str) -> Vec<i64> {
            let mut cache = tokenizer::ScopedTokenCache::with_token_capacity(text.chars().count());
            let (offset, len) = cache.encode_candidate_unique(tok, text);
            cache.tokens(offset, len).to_vec()
        }

        fn encode_with_context_ids(
            tok: &BpeTokenizer,
            context_ids: Option<&[i64]>,
            candidate: &str,
            max_seq_len: usize,
        ) -> Option<(Vec<i64>, usize)> {
            let candidate_ids = encode_raw(tok, candidate);
            let (context_len, candidate_start, has_eos) =
                tokenizer::context_layout(context_ids, candidate_ids.len(), max_seq_len)?;
            let context_slice = context_ids.unwrap_or(&[]);
            let mut ids =
                Vec::with_capacity(candidate_start + candidate_ids.len() + usize::from(has_eos));
            ids.push(tok.bos_id);
            ids.extend_from_slice(&context_slice[context_slice.len() - context_len..]);
            ids.extend_from_slice(&candidate_ids);
            if has_eos {
                ids.push(tok.eos_id);
            }
            Some((ids, candidate_start))
        }

        fn encode_with_context(
            tok: &BpeTokenizer,
            left_context: &str,
            candidate: &str,
            max_seq_len: usize,
        ) -> Option<(Vec<i64>, usize)> {
            let mut context_buf = [0i64; RERANKER_CONTEXT_CHARS];
            let mut scratch = tokenizer::BpeScratch::default();
            let context_ids = (!left_context.is_empty()).then(|| {
                let count = tok.encode_context_tail_into(
                    left_context,
                    RERANKER_CONTEXT_CHARS,
                    &mut context_buf,
                    &mut scratch,
                );
                &context_buf[..count]
            });
            encode_with_context_ids(tok, context_ids, candidate, max_seq_len)
        }

        #[test]
        fn tokenizer_encodes_golden_ids_context_windows_and_cjk_vocabulary() {
            let assets = reranker_test_assets();
            let tok = BpeTokenizer::from_bytes(&assets.tokenizer_bytes).unwrap();
            // The bundled character-level vocabulary ships without BPE merges, so
            // every segment maps one token per character.
            assert_eq!(encode_raw(&tok, "不好意思"), vec![7, 15, 115, 359]);
            assert_eq!(encode_raw(&tok, "Hello世界123!"), vec![7301, 7272, 7279, 7279, 7282, 310, 432, 7259, 7260, 7261, 7226]);
            assert_eq!(encode_raw(&tok, "人工智能的发展非常迅速"), vec![12, 79, 752, 34, 4, 62, 282, 376, 185, 1731, 617]);

            let (ids, start) = encode_with_context(&tok, "", "你好", 128)
                .expect("candidate should fit");
            let mut expected = vec![tok.bos_id];
            expected.extend(encode_raw(&tok, "你好"));
            expected.push(tok.eos_id);
            assert_eq!(ids, expected);
            assert_eq!(start, 1);

            let context = "我们下午去了图书馆然后";
            let candidate = "看书";
            let (ids, start) = encode_with_context(&tok, context, candidate, 128)
                .expect("candidate should fit");
            assert_eq!(ids[0], tok.bos_id);
            assert_eq!(ids.last().copied(), Some(tok.eos_id));
            let candidate_ids = encode_raw(&tok, candidate);
            assert_eq!(start, 1 + context.chars().count());
            assert_eq!(&ids[start..start + candidate_ids.len()], candidate_ids.as_slice());

            // A tight window keeps the candidate whole and only trims the context tail.
            let (tight, tight_start) = encode_with_context(&tok, context, candidate, 8)
                .expect("candidate should fit");
            assert_eq!(tight.len(), 8);
            assert_eq!(tight_start, 5);
            assert_eq!(&tight[tight_start..tight_start + candidate_ids.len()], candidate_ids.as_slice());

            // Empty left_context (`None`) allows `max_seq_len - 1` candidate tokens,
            // whereas non-empty context (`Some(...)`) reserves EOS (`max_seq_len - 2`)
            // even if `context_ids` is empty.
            assert_eq!(encode_with_context_ids(&tok, None, "你好", 3), encode_with_context(&tok, "", "你好", 3));
            assert!(encode_with_context_ids(&tok, None, "你好", 3).is_some());
            assert_eq!(encode_with_context_ids(&tok, Some(&[]), "你好", 3), None);
            let context_ids = encode_raw(&tok, "上文");
            assert_eq!(encode_with_context_ids(&tok, Some(&context_ids), "今天天气真好", 64), encode_with_context(&tok, "上文", "今天天气真好", 64));

            assert!(encode_with_context(&tok, "", "你好", 2).is_none());
            assert!(encode_with_context(&tok, "上文", "你好", 3).is_none());
            assert!(encode_with_context(&tok, "上文", "你", 3).is_some());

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
            let shipped = std::fs::read(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../assets/reranker/reranker.json")).unwrap();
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
        fn adaptive_batch_keeps_leaders_and_prefers_single_character_changes() {
            let texts = ["南方", "北方", "北", "北方人", "东方", "南风", "北风"];
            assert_eq!(refine_batch(&texts, 1, 2, 4), [0, 1, 4, 6]);
            assert_eq!(refine_batch(&texts, 1, 2, 5), [0, 1, 4, 6]);
            assert_eq!(refine_batch(&texts, 0, 2, 4), [0, 1, 4, 5]);
        }

        #[test]
        fn adaptive_order_matches_rescoring_its_noncontiguous_subset() {
            let model = open_test_reranker();
            let rows: Vec<_> = ["事实", "试试", "实施", "事事"]
                .into_iter()
                .enumerate()
                .map(|(i, text)| make_candidate(i as u32, text, "shishi", -100_000, Vec::new()))
                .collect();
            let pool: Vec<_> = rows.iter().map(input).collect();
            let context = TextScoringContext::Host("这是一个真实的");
            let fuzzy = FuzzyPinyinConfig::default();
            let (indices, order) = model.rerank_adaptive("shishi", context, &pool, fuzzy, 3, None).unwrap();
            assert_eq!(indices, [0, 1, 3]);
            let selected: Vec<_> = indices.iter().map(|&i| pool[i]).collect();
            let direct = model.rerank_order(
                "shishi", context, &selected, fuzzy, LinearEosPolicy::Include, None,
            ).unwrap();
            assert_eq!(order, direct);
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
                        yivacy_types::FuzzyPinyinConfig::default(),
                        LinearEosPolicy::Include,
                        None,
                    )
                    .expect("rerank should succeed");
                candidates[order[0]].text.clone()
            };
            assert_eq!(top(""), "试试");
            assert_eq!(top("这是一个真实的"), "事实");
            assert_eq!(top("这是一个真实的"), top("这是一个真实的"));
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
            scorer.cache_for_test().insert(context, text, dummy);
            assert_ne!(scorer.score_texts(TextScoringContext::Host(context), &[text], None), Some(vec![dummy]),);
            assert_eq!(scorer.cache_for_test().get(context, text), Some(dummy));
        }

        #[test]
        fn feature_alignment_handles_non_ascii_reading_without_panicking() {
            let candidate = make_candidate(1, "测试", "ceshi", -10_000, Vec::new());
            let reading = ["测试", "ā"];
            let inputs = [RerankCandidate {
                candidate: &candidate,
                segment_count: 1,
                single_char_tokens: 0,
                is_exact_word: false,
                reading: &reading,
            }];
            let rows = features::build_feature_rows(
                "ceshi",
                &inputs,
                &[ort_backend::LmTextScore::default()],
                yivacy_types::FuzzyPinyinConfig::default(),
                LinearEosPolicy::Include,
            );
            assert_eq!(rows.len(), 1);
            assert!(rows[0].iter().all(|v| v.is_finite()));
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
                    Some(("jintiantianqi", yivacy_types::FuzzyPinyinConfig::default())),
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
                        reading: &["yin", "xing"],
                        ..input(&candidate)
                    },
                    RerankCandidate {
                        reading: &["yin", "hang"],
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

            let default_fuzzy = yivacy_types::FuzzyPinyinConfig::default();
            assert_eq!(
                features::align_syllables(
                    "nvshilvxinggonglve",
                    &["nv", "shi", "lv", "xing", "gong", "lve"],
                    default_fuzzy,
                ),
                features::SyllableAlignment {
                    syllable_count: 6,
                    full_len: "nvshilvxinggonglve".len(),
                    seg_match: 1.0,
                    seg_full_ratio: 1.0,
                }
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
            let reading = ["jin", "tian", "tian", "qi", "zhen", "hao"];
            let rows = features::build_feature_rows(
                "jintiantianqizhenhao",
                &[
                    RerankCandidate {
                        segment_count: 4,
                        single_char_tokens: 2,
                        is_exact_word: false,
                        reading: &reading,
                        ..input(&cand_bad)
                    },
                    RerankCandidate {
                        segment_count: 3,
                        is_exact_word: false,
                        reading: &reading,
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

            // Explicit canonical readings align exact matches with full_pinyin_match/seg_match = 1.0.
            for (code, text, parts) in [
                (
                    "zhongguorenminyinhang",
                    "中国人民银行",
                    &["zhong", "guo", "ren", "min", "yin", "hang"][..],
                ),
                (
                    "zhoumoxiangqukanchangchengwenwuzhan",
                    "周末想去看长城文物展",
                    &["zhou", "mo", "xiang", "qu", "kan", "chang", "cheng", "wen", "wu", "zhan"][..],
                ),
            ] {
                let cand = make_candidate(1, text, code, -100_000, Vec::new());
                let poly_rows = features::build_feature_rows(
                    code,
                    &[RerankCandidate {
                        reading: parts,
                        ..input(&cand)
                    }],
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
            let alignment = features::align_syllables(
                "woxihuanzongguo",
                &["wo", "xi", "huan", "zhong", "guo"],
                fuzzy_zh_z,
            );
            assert_eq!(alignment.syllable_count, 5);
            assert_eq!(alignment.full_len, "woxihuanzongguo".len());
            assert_close(alignment.seg_match as f32, 1.0, 1e-6, "fuzzy seg_match");
            assert_close(
                alignment.seg_full_ratio as f32,
                1.0,
                1e-6,
                "fuzzy seg_full_ratio",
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
            assert!(cache.get("", "s0").is_none());
            for i in 0..(ort_backend::MAX_NLL_CACHE_ENTRIES + 2) {
                cache.insert("", &format!("s{i}"), score(i as f32, i as f32));
            }
            assert_eq!(cache.entry_count(), ort_backend::MAX_NLL_CACHE_ENTRIES);
            assert_eq!(cache.live_context_count(), 1);
            assert!(cache.get("", "s0").is_none());
            assert!(cache.get("", "s1").is_none());
            assert!(cache.get("", "s2").is_some());
            assert!(cache.get("", &format!("s{}", ort_backend::MAX_NLL_CACHE_ENTRIES + 1)).is_some());

            // A read refreshes recency, so `s3` outlives the never-read `s4`.
            assert!(cache.get("", "s3").is_some());
            cache.insert("", "x0", score(0.0, 0.0));
            cache.insert("", "x1", score(0.0, 0.0));
            assert!(cache.get("", "s3").is_some());
            assert!(cache.get("", "s4").is_none());

            // The same candidate under different left contexts must not share a cache entry.
            cache.insert("上文", "候选", score(1.0, 2.0));
            cache.insert("另一段", "候选", score(3.0, 4.0));
            assert_eq!(cache.get("上文", "候选"), Some(score(1.0, 2.0)));
            assert_eq!(cache.get("另一段", "候选"), Some(score(3.0, 4.0)));
            assert_eq!(cache.live_context_count(), 3);

            // Updating an existing key via `insert` refreshes its recency, and repeated
            // refreshes beyond 2 * MAX_NLL_CACHE_ENTRIES trigger compaction without losing LRU order.
            let mut compact_cache = ort_backend::LmScoreCache::default();
            for i in 0..ort_backend::MAX_NLL_CACHE_ENTRIES {
                compact_cache.insert("", &format!("k{i}"), score(i as f32, 0.0));
            }
            for round in 0..3 {
                for i in 0..ort_backend::MAX_NLL_CACHE_ENTRIES {
                    let val = (i + round * 10_000) as f32;
                    compact_cache.insert("", &format!("k{i}"), score(val, 1.0));
                }
            }
            // Refresh k0 via `insert` so k1 becomes the least-recently-used entry.
            compact_cache.insert("", "k0", score(99.0, 99.0));
            compact_cache.insert("", "new", score(1.0, 1.0));
            assert_eq!(compact_cache.get("", "k0"), Some(score(99.0, 99.0)));
            assert_eq!(compact_cache.get("", "k1"), None);
            assert_eq!(compact_cache.get("", "new"), Some(score(1.0, 1.0)));

            // Evicting every entry belonging to a context reclaims the context slot.
            let mut ctx_cache = ort_backend::LmScoreCache::default();
            for i in 0..ort_backend::MAX_NLL_CACHE_ENTRIES {
                ctx_cache.insert(&format!("ctx_{i}"), "词", score(i as f32, 0.0));
            }
            assert_eq!(ctx_cache.live_context_count(), ort_backend::MAX_NLL_CACHE_ENTRIES);
            for i in 0..ort_backend::MAX_NLL_CACHE_ENTRIES {
                ctx_cache.insert(&format!("new_ctx_{i}"), "新词", score(i as f32, 1.0));
            }
            assert_eq!(ctx_cache.live_context_count(), ort_backend::MAX_NLL_CACHE_ENTRIES);
            assert_eq!(ctx_cache.entry_count(), ort_backend::MAX_NLL_CACHE_ENTRIES);
            assert!(ctx_cache.get("ctx_0", "词").is_none());
            assert_eq!(ctx_cache.get("new_ctx_0", "新词"), Some(score(0.0, 1.0)));
        }

        #[test]
        fn score_texts_handles_empty_partial_hits_and_large_duplicate_batches() {
            let reranker = open_test_reranker();
            let scorer = &reranker.inner.scorer;

            assert_eq!(
                scorer.score_texts(TextScoringContext::Session("上下文"), &[], None),
                Some(Vec::new())
            );
            assert_eq!(
                scorer.score_texts(TextScoringContext::Host("上下文"), &[], None),
                Some(Vec::new())
            );

            // Large batch with duplicates and unique items.
            let ctx = "今天天气真不错我们下午去";
            let large_cands: Vec<&str> = vec![
                "图书馆", "公园里", "吃晚饭", "看电影", "打篮球", "买东西",
                "喝咖啡", "写代码", "开会议", "做实验", "去机场", "回家去",
                "学编程", "听音乐", "看小说", "打游戏", "去跑步", "做早饭",
                "图书馆", "去跑步", "买东西", "新候选一", "图书馆", "新候选二",
            ];
            let expected = scorer
                .score_uncached_batch(
                    TextScoringContext::Host(ctx),
                    &large_cands,
                    None,
                    &mut ort_backend::PrefixCache::default(),
                    #[cfg(feature = "evaluation-diagnostics")]
                    &mut Vec::new(),
                )
                .unwrap();

            let assert_scores_exact = |actual: &[ort_backend::LmTextScore], label: &str| {
                assert_eq!(actual.len(), expected.len(), "{label}: length mismatch");
                for (i, (a, b)) in actual.iter().zip(&expected).enumerate() {
                    assert_eq!(a.mean_nll.to_bits(), b.mean_nll.to_bits(), "{label}[{i}] mean_nll");
                    assert_eq!(a.sum_nll.to_bits(), b.sum_nll.to_bits(), "{label}[{i}] sum_nll");
                    assert_eq!(a.mean_nll_no_eos.to_bits(), b.mean_nll_no_eos.to_bits(), "{label}[{i}] mean_nll_no_eos");
                    assert_eq!(a.sum_nll_no_eos.to_bits(), b.sum_nll_no_eos.to_bits(), "{label}[{i}] sum_nll_no_eos");
                    assert_eq!(a.eos_nll.to_bits(), b.eos_nll.to_bits(), "{label}[{i}] eos_nll");
                }
            };

            // Seed a subset into the cache to test partial hits with duplicates across the map threshold.
            let seed = &large_cands[..4];
            scorer.reset_onnx_call_count();
            let _ = scorer.score_texts(TextScoringContext::Session(ctx), seed, None).unwrap();
            assert_eq!(scorer.onnx_call_count(), 1);

            // Partial hit (4 hits, 16 unique misses, 4 duplicate misses) -> 1 ONNX call, exact bits.
            let partial = scorer.score_texts(TextScoringContext::Session(ctx), &large_cands, None).unwrap();
            assert_eq!(scorer.onnx_call_count(), 2);
            assert_scores_exact(&partial, "session partial");

            // Full hit -> 0 additional ONNX calls, exact bits.
            let full_hit = scorer.score_texts(TextScoringContext::Session(ctx), &large_cands, None).unwrap();
            assert_eq!(scorer.onnx_call_count(), 2);
            assert_scores_exact(&full_hit, "session full hit");

            // Host bypass on a different context -> exact bits and zero cache pollution.
            let host_ctx = "宿主私密上下文测试";
            let host_out = scorer
                .score_texts(TextScoringContext::Host(host_ctx), &large_cands, None)
                .unwrap();
            assert_eq!(scorer.onnx_call_count(), 3);
            assert_eq!(host_out.len(), large_cands.len());
            for &cand in &large_cands {
                assert!(scorer.cache_for_test().get(host_ctx, cand).is_none());
            }

            // Large all-unique batch preserves exact scores without cache pollution.
            let unique_large = &large_cands[..18];
            let unique_out = scorer
                .score_texts(TextScoringContext::Host(host_ctx), unique_large, None)
                .unwrap();
            assert_eq!(scorer.onnx_call_count(), 4);
            assert_eq!(unique_out.len(), unique_large.len());
            for (i, (a, b)) in unique_out.iter().zip(&host_out[..18]).enumerate() {
                assert_eq!(a.mean_nll.to_bits(), b.mean_nll.to_bits(), "unique_large[{i}]");
            }
            for &cand in unique_large {
                assert!(scorer.cache_for_test().get(host_ctx, cand).is_none());
            }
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
        fn loading_rejects_a_changed_model_before_ort_parses_it() {
            let mut assets = reranker_test_assets();
            let middle = assets.onnx_bytes.len() / 2;
            assets.onnx_bytes[middle] ^= 1;
            let error = NeuralReranker::open_from_bytes(
                &assets.onnx_bytes, &assets.tokenizer_bytes, &assets.weights_bytes,
                assets.dylib_path.as_deref(),
            ).unwrap_err();
            assert_eq!(error.code(), ErrorCode::CorruptPack);
            assert_eq!(error.detail(), yivacy_types::ErrorDetail::Reranker(
                yivacy_types::RerankerError::InvalidModelInput,
            ));
        }

        #[test]
        fn loading_rejects_tokens_outside_the_model_vocabulary() {
            let assets = reranker_test_assets();
            let invalid = tokenizer_bytes(&[
                ("<pad>", 0), ("<unk>", 1), ("<s>", 2), ("</s>", 3), ("你", 7320),
            ]);
            let error = NeuralReranker::open_from_bytes(
                &assets.onnx_bytes, &invalid, &assets.weights_bytes, assets.dylib_path.as_deref(),
            ).unwrap_err();
            assert_eq!(error.code(), ErrorCode::UnsupportedPack);
        }

        #[test]
        fn worker_graph_supports_both_packed_scoring_and_prediction() {
            let assets = reranker_test_assets();
            let dylib = assets.dylib_path.as_deref();
            let base = NeuralReranker::open_shared_from_bytes(
                &assets.onnx_bytes, &assets.tokenizer_bytes, &assets.weights_bytes, dylib, Some(1),
            ).unwrap();
            let error = base.open_worker_session(b"invalid", dylib, Some(1)).unwrap_err();
            assert_eq!(error.code(), ErrorCode::CorruptPack);
            let worker = base.open_worker_session(&assets.onnx_bytes, dylib, Some(1)).unwrap();
            let host = TextScoringContext::Host("明天");
            let texts = ["天气", "天气很好", "天气不错"];
            let expected = base.score_texts(host, &texts, None).unwrap();
            let (local, _) = worker.for_host_refresh(None);
            local.score_texts(host, &texts[..1], None).unwrap();
            assert_eq!(local.score_texts(host, &texts, None).unwrap(), expected);
            assert_eq!(
                worker.predict_next(host, 5, None).unwrap(),
                base.predict_next(host, 5, None).unwrap(),
            );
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
            use ort_backend::LastLogitsCache;

            let prefix = |tokens: &[i64]| tokens.to_vec().into_boxed_slice();

            let mut lru = LastLogitsCache::default();
            for token in 1..=4 {
                lru.insert(prefix(&[2, token]), &[token as f32]);
            }
            // Touch the oldest entry so the next insertion evicts the second one.
            assert_eq!(lru.get(&[2, 1]), Some([1.0].as_slice()));
            lru.insert(prefix(&[2, 5]), &[5.0]);
            assert_eq!(lru.len(), 4);
            assert_eq!(lru.get(&[2, 2]), None);
            assert_eq!(lru.get(&[2, 1]), Some([1.0].as_slice()));
            assert_eq!(lru.get(&[2, 5]), Some([5.0].as_slice()));

            lru.clear();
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

            // Repeated refresh, predict-then-input, and different candidate sets share 1 ONNX call.
            scorer.reset_onnx_call_count();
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
            assert_eq!(scorer.last_logits_cache_for_test().len(), 1);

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
                .rerank_characters(ctx, &cand_refs_a, None, None)
                .expect("cached rerank");
            let order_host = reranker
                .rerank_characters(TextScoringContext::Host(ctx), &cand_refs_a, None, None)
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

            // Two separate CharLogitsCache handles do not share entries.
            let cache_a = CharLogitsCache::new();
            let cache_b = CharLogitsCache::new();
            scorer.reset_onnx_call_count();
            let order_a = reranker
                .rerank_characters(ctx, &cand_refs_a, Some(&cache_a), None)
                .unwrap();
            assert_eq!(scorer.onnx_call_count(), 1);
            assert_eq!(cache_a.len(), 1);
            assert!(cache_b.is_empty());
            let order_b = reranker
                .rerank_characters(ctx, &cand_refs_a, Some(&cache_b), None)
                .unwrap();
            assert_eq!(scorer.onnx_call_count(), 2, "separate session caches must not share");
            assert_eq!(order_a, order_b);
        }

        #[test]
        fn packed_batch_shares_prefixes_and_preserves_target_order_and_terminal_scores() {
            let reranker = open_test_reranker();
            let scorer = &reranker.inner.scorer;
            let max = "你".repeat(RERANKER_MAX_SEQUENCE_LENGTH - 1);
            let shorter = "你".repeat(RERANKER_MAX_SEQUENCE_LENGTH - 2);
            for (ctx, texts, distinct) in [
                // BOS, two context tokens and six distinct candidate prefixes.
                ("天气", &["你", "早", "你好", "早上", "你好啊", "你好吗", "你"][..], 9),
                ("", &[shorter.as_str(), max.as_str()], 127),
                // Truncating the context changes the prefix after BOS.
                ("上文", &[shorter.as_str(), "你"], 130),
            ] {
                let host = TextScoringContext::Host(ctx);
                let mut cache = ort_backend::PrefixCache::reusable();
                let scores = scorer.score_pass(host, texts, None, &mut cache).unwrap();
                assert_eq!(cache.len(), distinct);
                for (&text, score) in texts.iter().zip(scores) {
                    assert_eq!(score, scorer.score_texts(host, &[text], None).unwrap()[0]);
                }
            }
        }

        #[test]
        fn packed_attention_preserves_softmax_order_for_branching_prefixes() {
            // This batch crosses an int8 rounding threshold on row 2 if the
            // softmax runs in packed prefix order instead of sequence order.
            let reranker = open_test_reranker();
            let scorer = &reranker.inner.scorer;
            const ROWS: usize = 12;
            const WIDTH: usize = 24;
            let mut seed = 3_u32;
            let mut ids = [0_i64; ROWS * WIDTH];
            for id in &mut ids {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                *id = i64::from(5 + seed % 7_000);
            }
            ids[0] = 2;
            for i in 1..ROWS {
                ids.copy_within(..6, i * WIDTH);
            }
            let (packed, vocab) = scorer.with_logits(&ids, ROWS, WIDTH, None, |logits, vocab| {
                Some((logits.to_vec(), vocab))
            }).unwrap();
            for (i, input) in ids.chunks_exact(WIDTH).enumerate() {
                let start = i * WIDTH * vocab;
                scorer.with_logits(input, 1, WIDTH, None, |logits, _| {
                    let expected = &packed[start..start + logits.len()];
                    assert!(logits == expected, "packed logits changed at row {i}");
                    Some(())
                }).unwrap();
            }
        }

        #[test]
        fn host_prefixes_are_private_to_the_published_refresh() {
            let model = open_test_reranker();
            let scorer = &model.inner.scorer;
            let host = TextScoringContext::Host("我们");
            let texts = ["今天天气", "今天出门"];
            let (first, snapshot) = model.for_host_refresh(None);
            let reference = first.score_texts(host, &texts, None).unwrap();
            let (next, _) = model.for_host_refresh(Some(&snapshot));
            assert_eq!(next.score_texts(host, &texts, None).unwrap(), reference);
            assert_eq!(scorer.onnx_call_count(), 1);

            let cancelled = AtomicBool::new(true);
            assert!(next.score_texts(host, &["今天晴"], Some(&cancelled)).is_none());
            let branch = ["今天晴", "今天"];
            let actual = next.score_texts(host, &branch, None).unwrap();
            assert_eq!(scorer.onnx_call_count(), 2);
            let (sibling, _) = model.for_host_refresh(Some(&snapshot));
            assert_eq!(sibling.score_texts(host, &branch, None).unwrap(), actual);
            assert_eq!(scorer.onnx_call_count(), 3, "unpublished branch must be private");
            assert_eq!(model.score_texts(host, &branch, None).unwrap(), actual);
            assert_eq!(scorer.onnx_call_count(), 4);
            assert_eq!(scorer.normalizer_stats(), (0, 0));
            assert!(scorer.cache_for_test().get("我们", texts[0]).is_none());
            scorer.score_texts(TextScoringContext::Session("我们"), &texts, None).unwrap();
            assert_eq!(scorer.onnx_call_count(), 5, "no host state in the worker cache");

            let other = open_test_reranker();
            let (isolated, _) = other.for_host_refresh(Some(&snapshot));
            assert_eq!(isolated.score_texts(host, &texts, None).unwrap(), reference);
            assert_eq!(other.inner.scorer.onnx_call_count(), 1);
        }

        #[test]
        fn mixed_cached_and_new_prefixes_match_dense_logits_exactly() {
            let model = open_test_reranker();
            let scorer = &model.inner.scorer;
            let mut cache = ort_backend::PrefixCache::reusable();
            let context = "小明说我们准备去";
            for texts in [
                ["上海", "上海市博物馆", "上海市中心"],
                ["上海市", "上海市博物院", "上海市中心医院"],
                // The longest path is cached. Only the short branch needs
                // attention, with masked columns padding its softmax.
                ["上海市中心医院", "北京", "上海"],
                ["上海市中心医院", "上海市博物馆", "上海"],
            ] {
                let batch = scorer.prepare_batch(context, &texts, None).unwrap();
                let (dense, width) = scorer.with_logits(
                    &batch.input_data, texts.len(), batch.seq_len, None,
                    |dense, width| Some((dense.to_vec(), width)),
                ).unwrap();
                cache.score(
                    scorer, &batch.input_data, batch.seq_len, &batch.rows, None,
                    |packed| {
                        for (index, row) in batch.rows.iter().enumerate() {
                            let start = index * batch.seq_len;
                            let len = row.candidate_start + row.target_count() - 1;
                            for pos in start..start + len {
                                let values = &dense[pos * width..(pos + 1) * width];
                                assert_eq!(packed.logsumexp(pos), ort_backend::row_logsumexp(values));
                                for (token, &value) in values.iter().enumerate() {
                                    assert_eq!(packed.value(pos, token), Some(value));
                                }
                            }
                        }
                        Some(())
                    },
                ).unwrap();
            }
            assert_eq!(scorer.onnx_call_count(), 7);
        }

        #[test]
        fn cancelled_inference_does_not_publish_new_prefixes() {
            let model = open_test_reranker();
            let scorer = &model.inner.scorer;
            let mut cache = ort_backend::PrefixCache::reusable();
            let batch = scorer.prepare_batch("今天", &["开会", "开车"], None).unwrap();
            let cancelled = AtomicBool::new(false);
            let result = cache.score(
                scorer, &batch.input_data, batch.seq_len, &batch.rows, Some(&cancelled),
                |packed| {
                    packed.logsumexp(0)?;
                    cancelled.store(true, std::sync::atomic::Ordering::Release);
                    Some(())
                },
            );
            assert_eq!(scorer.onnx_call_count(), 1);
            assert!(result.is_none());
            assert_eq!(cache.len(), 0);
        }

        #[test]
        fn packed_attention_splits_long_batches_without_changing_scores() {
            let reranker = open_test_reranker();
            let scorer = &reranker.inner.scorer;
            let texts = ["甲", "乙", "丙", "丁", "戊", "己"]
                .map(|word| word.repeat(96));
            let candidates = texts.each_ref().map(String::as_str);
            let context = TextScoringContext::Host("之前");
            let mut cache = ort_backend::PrefixCache::reusable();
            let scores = scorer.score_pass(context, &candidates, None, &mut cache).unwrap();
            assert_eq!(scorer.onnx_call_count(), 2);
            assert_eq!(cache.len(), 384);
            let repeated = scorer.score_pass(context, &candidates, None, &mut cache).unwrap();
            assert_eq!(scores, repeated, "partially evicted paths changed scores");
            assert_eq!(cache.len(), 384);
            assert_eq!(scores.len(), candidates.len());
            for (text, score) in candidates.into_iter().zip(scores) {
                assert_eq!(score, scorer.score_texts(context, &[text], None).unwrap()[0]);
            }
        }

        #[test]
        fn session_prefix_normalizers_reuse_only_matching_tokens_and_bypass_host() {
            let reranker = open_test_reranker();
            let scorer = &reranker.inner.scorer;
            let context = "我们";
            let session = TextScoringContext::Session(context);
            let host = TextScoringContext::Host(context);
            scorer.score_texts(session, &["今天天气"], None).unwrap();
            let initial = scorer.normalizer_stats();
            assert!(initial.0 > 0);
            assert_eq!(initial.1, 0);
            let next = ["今天去", "今天来", "今天"];
            let reference = scorer.score_texts(host, &next, None).unwrap();
            assert_eq!(scorer.normalizer_stats(), initial);
            let actual = scorer.score_texts(session, &next, None).unwrap();
            assert_eq!(actual, reference);
            let reused = scorer.normalizer_stats();
            assert!(reused.1 >= 3);
            let other = TextScoringContext::Session("你们");
            scorer.score_texts(other, &next, None).unwrap();
            assert_eq!(scorer.normalizer_stats().1, reused.1);
            let before = scorer.normalizer_stats();
            let cancelled = std::sync::atomic::AtomicBool::new(true);
            assert!(scorer.score_texts(session, &["今天走"], Some(&cancelled)).is_none());
            assert_eq!(scorer.normalizer_stats(), before);
        }

        #[test]
        fn causal_batch_uses_only_positions_before_the_last_target() {
            let assets = reranker_test_assets();
            let tok = BpeTokenizer::from_bytes(&assets.tokenizer_bytes).unwrap();
            let reranker = open_test_reranker();
            let scorer = &reranker.inner.scorer;
            let max_candidate = "你".repeat(RERANKER_MAX_SEQUENCE_LENGTH - 1);
            for (context, texts) in [
                ("", &["你", "你好", "你好世界"][..]),
                ("我们昨天去了公园然后", &["今天", "今天天气很好", "今天天气真好"]),
                ("", &[max_candidate.as_str(), "学习"]),
            ] {
                let rows: Vec<_> = texts.iter().map(|text| {
                    encode_with_context(&tok, context, text, RERANKER_MAX_SEQUENCE_LENGTH).unwrap()
                }).collect();
                let width = rows.iter().map(|(ids, _)| ids.len()).max().unwrap();
                let infer = |input, width: usize| {
                    scorer.with_logits(input, rows.len(), width, None, |logits, vocab| {
                        let mut scores = Vec::new();
                        for (row, (ids, start)) in rows.iter().enumerate() {
                            for (pos, &target) in ids.iter().enumerate().skip(*start) {
                                let offset = (row * width + pos - 1) * vocab;
                                scores.push(ort_backend::token_nll(
                                    &logits[offset..offset + vocab], target as usize,
                                )?);
                            }
                        }
                        Some(scores)
                    }).unwrap()
                };
                let mut full = vec![tok.pad_id; width * rows.len()];
                for (dst, (ids, _)) in full.chunks_mut(width).zip(&rows) {
                    dst[..ids.len()].copy_from_slice(ids);
                }
                let batch = scorer.prepare_batch(context, texts, None).unwrap();
                assert_eq!(batch.seq_len, width - 1);
                assert_eq!(infer(&full, width), infer(&batch.input_data, batch.seq_len));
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
                // Keep the last target for scoring, but omit it from the causal input.
                let batch = scorer
                    .prepare_batch(ctx, cands, None)
                    .expect("batch should encode");
                assert_eq!(batch.rows.len(), cands.len());
                let expected_rows: Vec<(Vec<i64>, usize)> = cands
                    .iter()
                    .map(|cand| {
                        encode_with_context(&tok, ctx, cand, RERANKER_MAX_SEQUENCE_LENGTH)
                            .expect("candidate should fit")
                    })
                    .collect();
                let expected_seq_len = expected_rows.iter().map(|(ids, _)| ids.len() - 1).max().unwrap();
                assert_eq!(batch.seq_len, expected_seq_len);
                for (row_idx, ((expected_ids, expected_start), row)) in
                    expected_rows.iter().zip(&batch.rows).enumerate()
                {
                    let offset = row_idx * batch.seq_len;
                    let actual_slice = &batch.input_data[offset..offset + batch.seq_len];
                    assert_eq!(row.candidate_start, *expected_start);
                    let input_len = expected_ids.len() - 1;
                    assert_eq!(&actual_slice[..input_len], &expected_ids[..input_len]);
                    assert!(actual_slice[input_len..].iter().all(|&id| id == tok.pad_id));
                    assert_eq!(row.target_count(), expected_ids.len() - expected_start);
                }

                // Verify prefix helper matches encode_with_context(ctx, "", max_seq_len).
                let mut prefix_buf = [0i64; 1 + RERANKER_CONTEXT_CHARS];
                let prefix_len = tok.encode_context_prefix_into(ctx, RERANKER_MAX_SEQUENCE_LENGTH, &mut prefix_buf);
                let (expected_prefix, expected_prefix_len) =
                    encode_with_context(&tok, ctx, "", RERANKER_MAX_SEQUENCE_LENGTH).unwrap();
                assert_eq!(prefix_len, expected_prefix_len);
                assert_eq!(&prefix_buf[..prefix_len], &expected_prefix[..expected_prefix_len]);
            }

            // Verify score_uncached_batch matches score_texts (with duplicates and Host context).
            let dup_cands = ["今天天气", "今天天气", "明天天气", "今天天气", "后天天气"];
            let direct = scorer
                .score_uncached_batch(
                    TextScoringContext::Host("今天天气"),
                    &dup_cands,
                    None,
                    &mut ort_backend::PrefixCache::default(),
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
            assert_eq!(encode_raw(&bpe, "abc"), vec![8]); // a+b -> ab, ab+c -> abc
            assert_eq!(encode_raw(&bpe, "aaa"), vec![9, 4]); // left-to-right aa + a
            assert_eq!(encode_raw(&bpe, "你好abc世界!"), vec![12, 8, 13, 14, 1]);
            assert_eq!(encode_raw(&bpe, "a你b好"), vec![4, 10, 5, 11]); // isolated by CJK split
            assert_eq!(bpe.token_id("ab"), Some(7));
            assert_eq!(bpe.token_id("你"), Some(10));
            assert_eq!(bpe.token_id("a"), Some(4));
            assert_eq!(bpe.token_id("z"), None);
            assert_eq!(bpe.token_id(""), None);
            let (ids, start) = encode_with_context(&bpe, "你好abc", "你好", 6).unwrap();
            assert_eq!(ids, vec![2, 12, 8, 12, 3]);
            assert_eq!(start, 3);
            let mut pbuf = [0i64; 1 + RERANKER_CONTEXT_CHARS];
            let plen = bpe.encode_context_prefix_into("你好abc", 4, &mut pbuf);
            assert_eq!(plen, 3);
            assert_eq!(&pbuf[..plen], &[2, 12, 8]);
        }

        #[test]
        fn row_logsumexp_and_token_nll_match_f64_reference_across_ranges() {
            let ref_nll = |logits: &[f32], target_id: usize| -> f64 {
                let peak = logits
                    .iter()
                    .copied()
                    .map(f64::from)
                    .fold(f64::NEG_INFINITY, f64::max);
                let exp_sum: f64 = logits.iter().map(|&v| (f64::from(v) - peak).exp()).sum();
                peak + exp_sum.ln() - f64::from(logits[target_id])
            };

            let uniform = vec![0.25f32; 7_320];
            let mut peaked = vec![-12.0f32; 7_320];
            peaked[123] = 8.5;
            peaked[4_567] = 6.2;
            let mut wide = vec![-1_000.0f32; 7_320];
            for (idx, value) in wide.iter_mut().enumerate() {
                *value = -1_000.0 + (idx as f32 / 7_320.0) * 1_050.0;
            }
            let ramp: Vec<f32> = (0..7_317).map(|i| ((i as f32) * 0.017).sin() * 9.0).collect();

            for (label, row, target) in [
                ("uniform", &uniform[..], 0usize),
                ("peaked", &peaked[..], 123),
                ("peaked_tail", &peaked[..], 999),
                ("wide", &wide[..], 7_319),
                ("ramp", &ramp[..], 42),
            ] {
                let actual = ort_backend::token_nll(row, target).expect("finite logits succeed");
                let expected = ref_nll(row, target);
                assert!(
                    (actual - expected).abs() < 1e-5,
                    "{label}: actual={actual} expected={expected} diff={}",
                    (actual - expected).abs()
                );
            }

            assert!(ort_backend::row_logsumexp(&[]).is_none());
            assert!(ort_backend::row_logsumexp(&[1.0, f32::NAN]).is_none());
            assert!(ort_backend::row_logsumexp(&[1.0, f32::INFINITY]).is_none());
            assert!(ort_backend::row_logsumexp(&[1.0, f32::NEG_INFINITY]).is_none());
            assert!(ort_backend::token_nll(&[0.0], 1).is_none());
        }

        #[test]
        fn score_uncached_batch_prefix_sharing_matches_single_row_runs() {
            let reranker = open_test_reranker();
            let scorer = &reranker.inner.scorer;
            let ctx = "我们昨天去了公园然后";
            let cands = ["今天天气真好", "今天天气很好", "今天天气不错", "今天"];
            let batched = scorer
                .score_uncached_batch(
                    TextScoringContext::Host(ctx),
                    &cands,
                    None,
                    &mut ort_backend::PrefixCache::default(),
                    #[cfg(feature = "evaluation-diagnostics")]
                    &mut Vec::new(),
                )
                .expect("batched scoring succeeds");
            assert_eq!(batched.len(), cands.len());
            for (&cand, batch_score) in cands.iter().zip(&batched) {
                let single = scorer
                    .score_uncached_batch(
                        TextScoringContext::Host(ctx),
                        &[cand],
                        None,
                        &mut ort_backend::PrefixCache::default(),
                        #[cfg(feature = "evaluation-diagnostics")]
                        &mut Vec::new(),
                    )
                    .expect("single-row scoring succeeds")[0];
                assert_close(batch_score.mean_nll, single.mean_nll, 1e-4, "mean_nll");
                assert_close(batch_score.sum_nll, single.sum_nll, 1e-4, "sum_nll");
                assert_close(
                    batch_score.mean_nll_no_eos,
                    single.mean_nll_no_eos,
                    1e-4,
                    "mean_nll_no_eos",
                );
                assert_close(
                    batch_score.sum_nll_no_eos,
                    single.sum_nll_no_eos,
                    1e-4,
                    "sum_nll_no_eos",
                );
                assert_close(batch_score.eos_nll, single.eos_nll, 1e-4, "eos_nll");
            }
        }
    };
}
