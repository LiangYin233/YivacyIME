macro_rules! yivacy_tests {
    (beam) => {
        use super::edge_ranking::beam_rank_cache_key;
        use super::*;
        use crate::analysis::SegmentationAnalysis;
        use crate::scoring::{
            BeamModelSettings, BeamScoreCache, BeamScoringContext, HistorySnapshot,
            OctagramHistory, PathScoringContext, PreparedEntryCache,
        };
        use crate::refresh::CandidateInput;
        use crate::tests::{
            build_gram_bytes, candidate_input, make_dict, refresh_with, tok, TestLearnedLayer,
            TestSnapshot, TestUserContext,
        };
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        use yivacy_dict::DictionaryEntry;
        use yivacy_lm::encode_unicode;
        use yivacy_rules::EngineParameters;
        use yivacy_types::LearnedWord;

        #[test]
        fn path_reservations_follow_spelling_and_omission_budget() {
            use BeamPathReserve as Reserve;
            assert_eq!(Reserve::new(true, 0, 8, 10), Reserve::None);
            assert_eq!(Reserve::new(false, 1, 8, 10), Reserve::Correction(2));
            assert_eq!(Reserve::new(true, 1, 8, 10), Reserve::ExactWithOmission(6));
            assert_eq!(Reserve::new(true, 1, 8, 11), Reserve::Exact(6));
            assert_eq!(Reserve::new(true, 1, 2, 10), Reserve::Exact(1));
        }

        #[test]
        fn permanent_attribute_uses_the_decoded_reading_for_partial_input() {
            let mut model = TestUserContext::default();
            model.permanent.insert(("de".into(), "得".into()), true);
            let is_user = |reading| {
                candidate_has_permanent_user_entry(
                    Some(&model), "de", "得", &[tok("de", "得", &[reading])],
                )
            };
            assert!(!is_user("dei"));
            assert!(is_user("de"));
        }

        #[test]
        fn mixed_spelling_keeps_initial_when_full_syllable_cannot_finish_without_edits() {
            let params = Arc::new(EngineParameters::default());
            for with_correction in [false, true] {
                let mut rows = vec![
                    DictionaryEntry::from_syllables("我", ["wo"], 1_000),
                    DictionaryEntry::from_syllables("安排", ["an", "pai"], 1_000),
                    DictionaryEntry::from_syllables("晚", ["wan"], 1),
                ];
                if with_correction {
                    // After "wan", "pai" can only reach "pao" by substitution.
                    rows.push(DictionaryEntry::from_syllables("跑", ["pao"], 100));
                }
                let dict = MemoryDictionary::new(rows);
                let result = refresh_with(&dict, None, None, None, "wanpai", &params);
                let (first, meta) = &result.candidates[0];
                assert_eq!(first.text, "我安排");
                assert!(first.is_abbreviation() && !first.is_correction());
                assert_eq!(first.consumed_code_len, 6);
                assert_eq!(meta.token_path, [
                    tok("wo", "我", &["wo"]),
                    tok("anpai", "安排", &["an", "pai"]),
                ]);
                if with_correction {
                    assert!(result.candidates.iter().any(|(candidate, _)| {
                        candidate.text == "晚跑" && candidate.is_correction()
                    }));
                    // Both splits can finish "wanp" without edits. Prefer the full "wan".
                    let prefix = refresh_with(&dict, None, None, None, "wanp", &params);
                    assert_eq!(prefix.candidates[0].0.text, "晚跑");
                }
            }
        }

        #[test]
        fn correction_analysis_handles_weak_compounds_omissions_and_saturated_buckets() {
            let dictionary = make_dict(&[
                ("huanjie", "缓解", 50746, &["huan", "jie"]),
                ("xianlu", "线路", 15697, &["xian", "lu"]),
                ("zhuang", "壮", 1_500_000_000, &["zhuang"]),
            ]);
            let analysis = SegmentationAnalysis::new(&dictionary, "huanjiexianlu", 1);
            assert_eq!(analysis.spelling, crate::policy::Spelling::Weak);
            assert_eq!(analysis.max_sentence_correction_edits, 1);

            let dictionary = make_dict(&[
                ("yi", "一", 50000, &["yi"]),
                ("hui", "会", 50000, &["hui"]),
            ]);
            let mut analysis = SegmentationAnalysis::new(&dictionary, "ui", 1);
            let substitution = analysis
                .correction_edges
                .iter()
                .find(|edge| edge.code_str(&dictionary) == "yi")
                .unwrap()
                .clone();
            analysis.correction_edges.extend(std::iter::repeat_n(
                substitution,
                decoder_defaults::MAX_SEGMENT_EDGES,
            ));
            let edges = build_beam_edges(
                &dictionary,
                &analysis,
                2,
                1,
                &BeamScoringContext::default(),
                None,
            )
            .unwrap();
            assert!(edges[0]
                .iter()
                .any(|item| item.edge.code_str(&dictionary) == "hui"));

            let dictionary = make_dict(&[
                ("mi", "米", 50000, &["mi"]),
                ("mima", "密码", 50000, &["mi", "ma"]),
                ("zhongzhi", "重置", 50000, &["zhong", "zhi"]),
            ]);
            let analysis = SegmentationAnalysis::new(&dictionary, "imazhongzhi", 1);
            assert!(analysis
                .correction_edges
                .iter()
                .any(|edge| edge.start == 0 && edge.end == 3 && edge.code_str(&dictionary) == "mima"));
            assert!(!analysis.correction_edges.iter().any(|edge| edge.end == 1));
        }

        fn test_path(
            arena: &mut PathArena,
            tokens: &[&str],
            prev_word: &str,
            last_word: &str,
            score_q16: i64,
        ) -> PartialPath {
            let mut node = u32::MAX;
            let mut text_hash = 0xcbf29ce484222325_u64;
            let mut text_len = 0usize;
            let mut prefix_words = [0u32; 3];
            for (index, word) in tokens.iter().enumerate() {
                for byte in word.bytes() {
                    text_hash ^= u64::from(byte);
                    text_hash = text_hash.wrapping_mul(0x100000001b3);
                }
                text_len += word.len();
                let word_id = arena.intern_word(word);
                if index < prefix_words.len() {
                    prefix_words[index] = word_id;
                }
                node = arena.extend(
                    node,
                    word_id,
                    None,
                    EdgeTokenRef {
                        position: 0,
                        edge_index: 0,
                    },
                );
            }
            let last_word_id = arena.intern_word(last_word);
            let previous_word_id = arena.intern_word(prev_word);
            let mut octagram_history = OctagramHistory::default();
            for token in tokens {
                octagram_history.push_str(token);
            }
            PartialPath {
                node,
                text_hash,
                text_len,
                score_q16,
                octagram_score_q16: 0,
                edge_count: 1,
                flags: PathFlags::default(),
                last_word_id,
                previous_word_id,
                octagram_history,
                last_step_len: 0,
                prefix_words,
            }
        }

        #[test]
        fn path_order_matches_joined_text_across_word_boundaries() {
            let mut arena = PathArena::default();
            let paths = [
                &["中", "文a"][..], &["中文", "a"], &["中文"], &["中", "a文"], &["a", "中"], &[],
            ].map(|words| (test_path(&mut arena, words, "", "", 0), words.concat()));
            for (left, a) in &paths {
                for (right, b) in &paths {
                    assert_eq!(arena.cmp_full_text(left, right), a.cmp(b));
                    assert_eq!(arena.eq_full_text(left.node, right.node), a == b);
                }
            }
        }

        fn path_ctx<'a>(
            arena: &'a PathArena,
            path: &'a PartialPath,
            history: Option<&'a HistorySnapshot>,
        ) -> PathScoringContext<'a> {
            PathScoringContext {
                score_q16: path.score_q16,
                octagram_score_q16: path.octagram_score_q16,
                edge_count: path.edge_count,
                last_word: arena.word(path.last_word_id),
                history,
            }
        }

        #[test]
        fn beam_path_pruning_enforces_caps_dedup_and_last_word_diversity() {
            let mut arena = PathArena::default();
            let original = vec![
                test_path(&mut arena, &["买", "才能"], "买", "才能", 300),
                test_path(&mut arena, &["卖", "才能"], "卖", "才能", 200),
                test_path(&mut arena, &["买菜", "能"], "买菜", "能", 100),
            ];
            let mut scratch = PruneScratch::default();
            for (limit, width, expected) in [
                (0, 2, vec![300, 200]),
                (1, 2, vec![300, 100]),
                (1, 3, vec![300, 200, 100]),
            ] {
                scratch.last_word_limit = limit;
                let mut paths = original.clone();
                prune_paths(&mut arena, &mut paths, width, 1, BeamPathReserve::None, true, &mut scratch);
                assert_eq!(paths.iter().map(|path| path.score_q16).collect::<Vec<_>>(), expected);
            }

            let mut arena = PathArena::default();
            let mut paths = vec![
                test_path(&mut arena, &["同文"], "前", "词A", 1000),
                test_path(&mut arena, &["同文"], "前", "词A", 900),
                test_path(&mut arena, &["异文"], "前", "词A", 800),
                test_path(&mut arena, &["别文"], "前", "词B", 700),
            ];
            let mut scratch = PruneScratch::default();
            prune_paths(&mut arena, &mut paths, 4, 1, BeamPathReserve::None, false, &mut scratch);
            assert_eq!(paths.len(), 2);
            assert_eq!(arena.full_text(paths[0].node), "同文");
            assert_eq!(arena.full_text(paths[1].node), "别文");
        }

        #[test]
        fn beam_path_pruning_reserves_exact_and_omission_paths() {
            let mut arena = PathArena::default();
            let mut corr_a = test_path(&mut arena, &["纠1"], "前", "纠1", 4_000);
            corr_a.flags.correction_edits = 1;
            let mut corr_b = test_path(&mut arena, &["纠2"], "前", "纠2", 3_900);
            corr_b.flags.correction_edits = 1;
            let mut corr_c = test_path(&mut arena, &["纠3"], "前", "纠3", 3_800);
            corr_c.flags.correction_edits = 1;
            let mut corr_d = test_path(&mut arena, &["纠4"], "前", "纠4", 3_700);
            corr_d.flags.correction_edits = 1;
            let exact_a = test_path(&mut arena, &["精1"], "前", "精1", 200);
            let exact_b = test_path(&mut arena, &["精2"], "前", "精2", 100);

            let mut paths = vec![
                corr_a.clone(),
                corr_b.clone(),
                corr_c.clone(),
                corr_d.clone(),
                exact_a.clone(),
                exact_b,
            ];
            let mut scratch = PruneScratch::default();
            prune_paths(&mut arena, &mut paths, 4, 1, BeamPathReserve::Exact(2), false, &mut scratch);
            assert_eq!(paths.len(), 4);
            let texts: Vec<_> = paths.iter().map(|path| arena.full_text(path.node)).collect();
            assert_eq!(texts, vec!["纠1", "纠2", "精1", "精2"]);

            // When fewer exact paths exist than the reserve, deferred corrections fill remaining slots.
            let mut sparse = vec![corr_a, corr_b, corr_c, corr_d, exact_a];
            prune_paths(&mut arena, &mut sparse, 4, 1, BeamPathReserve::Exact(2), false, &mut scratch);
            assert_eq!(sparse.len(), 4);
            let sparse_texts: Vec<_> = sparse.iter().map(|path| arena.full_text(path.node)).collect();
            assert_eq!(sparse_texts, vec!["纠1", "纠2", "纠3", "精1"]);

            // Omission reserve keeps both the exact path and the length-changing omission.
            let mut arena = PathArena::default();
            let exact = test_path(&mut arena, &["精"], "前", "精", 50);
            let mut omission = test_path(&mut arena, &["省"], "前", "省", 10);
            omission.flags.correction_edits = 1;
            omission.flags.length_changing_correction = true;
            let mut paths = vec![exact.clone(), omission.clone()];
            for index in 0..9 {
                let token = format!("纠{index}");
                let mut correction = test_path(
                    &mut arena,
                    &[token.as_str()],
                    "前",
                    token.as_str(),
                    900 - index * 100,
                );
                correction.flags.correction_edits = 1;
                paths.push(correction);
            }
            let mut scratch = PruneScratch::default();
            prune_paths(
                &mut arena,
                &mut paths,
                8,
                1,
                BeamPathReserve::ExactWithOmission(5),
                false,
                &mut scratch,
            );
            assert_eq!(paths.len(), 8);
            assert!(paths.iter().any(|path| path.node == exact.node));
            assert!(paths.iter().any(|path| path.node == omission.node));
        }

        #[test]
        fn full_spelling_sentence_retains_exact_path_when_correction_scores_higher() {

            let mut dict_rows: Vec<(&str, String, i32, &[&str])> = vec![
                ("tangzhuang", "唐装".into(), 10, &["tang", "zhuang"]),
                ("yangzhuang", "洋装".into(), 1_000_000, &["yang", "zhuang"]),
                ("ma", "吗".into(), 10_000, &["ma"]),
            ];
            for i in 1..50 {
                dict_rows.push((
                    "yangzhuang",
                    format!("装{i:02}"),
                    1_000_000 - i * 1_000,
                    &["yang", "zhuang"],
                ));
            }
            let dict_refs: Vec<_> = dict_rows
                .iter()
                .map(|(code, text, weight, reading)| (*code, text.as_str(), *weight, *reading))
                .collect();
            let dict = make_dict(&dict_refs);
            let params = Arc::new(EngineParameters::default());
            let analysis = SegmentationAnalysis::new_incremental(
                &dict,
                "tangzhuangma",
                1,
                None,
                Arc::clone(&params),
                None,
            )
            .unwrap();
            assert!(analysis.spelling.is_full());

            let decoded = beam_candidates_with_analysis(
                &dict,
                &analysis,
                BeamSearchSettings::new(4, 16),
                &BeamModelSettings::for_dictionary(
                    &dict,
                    crate::defaults::ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
                    crate::defaults::ranking_defaults::BOUNDARY_PENALTY_UNITS,
                ),
                None,
                &[],
                None,
                None,
            )
            .unwrap();
            let exact = decoded
                .iter()
                .find(|item| item.candidate.text == "唐装吗")
                .expect("valid full-spelling sentence should survive beam pruning");
            assert_eq!(
                usize::from(exact.candidate.consumed_code_len),
                "tangzhuangma".len()
            );
            assert!(!exact
                .candidate
                .attributes
                .contains(&CandidateAttribute::Correction));

            // Even with a huge Octagram collocation bonus on the corrected path ("洋装" + "吗"),
            // valid full-spelling "唐装吗" remains the default top-1 candidate and any
            // supplemental correction keeps clean attributes.
            let mut yang_ma = encode_unicode("洋装");
            yang_ma.extend_from_slice(&encode_unicode("吗"));
            let model = OctagramModel::from_bytes(build_gram_bytes(&[(&yang_ma, 250_000)])).unwrap();
            let refreshed_gram = refresh_with(&dict, Some(&model), None, None, "tangzhuangma", &params);
            assert_eq!(refreshed_gram.candidates[0].0.text, "唐装吗");
            assert!(!refreshed_gram.candidates[0]
                .0
                .attributes
                .contains(&CandidateAttribute::Correction));
            for item in &refreshed_gram.candidates {
                if item
                    .0
                    .attributes
                    .contains(&CandidateAttribute::Correction)
                {
                    assert!(!item
                        .0
                        .attributes
                        .contains(&CandidateAttribute::Abbreviation));
                }
            }
        }

        #[test]
        fn octagram_bucket_limit_preserves_non_uniform_and_preferred_entries() {
            let dict = make_dict(&[
                ("yi", "一", 1_000, &["yi"]),
                ("yi", "以", 900, &["yi"]),
                ("yi", "意", 800, &["yi"]),
                ("yi", "议", 700, &["yi"]),
                ("yi", "已", 600, &["yi"]),
                ("yi", "艺", 500, &["yi"]),
                ("yi", "易", 400, &["yi"]),
                ("yishi", "一时", 1_000, &["yi", "shi"]),
                ("yishi", "意识", 900, &["yi", "shi"]),
                ("yishi", "仪式", 800, &["yi", "shi"]),
                ("yishi", "医师", 700, &["yi", "shi"]),
                ("yishi", "遗失", 600, &["yi", "shi"]),
                // Non-uniform unit length bucket ("xian") keeps top entries by static weight.
                ("xian", "先", 1_000, &[]),
                ("xian", "现", 900, &[]),
                ("xian", "线", 800, &[]),
                ("xian", "县", 700, &[]),
                ("xian", "鲜", 600, &[]),
                ("xian", "西安", 1_850, &[]),
            ]);
            let mut settings = BeamModelSettings::for_dictionary(
                &dict,
                crate::defaults::ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
                crate::defaults::ranking_defaults::BOUNDARY_PENALTY_UNITS,
            );
            settings.max_edge_entries = 2;
            settings.max_octagram_edge_entries = 4;
            let mut gram_key = encode_unicode("前");
            gram_key.extend_from_slice(&encode_unicode("一"));
            let model = OctagramModel::from_bytes(build_gram_bytes(&[(&gram_key, 50_000)])).unwrap();
            let edge = |start: usize,
                        end: usize,
                        code: &str,
                        reading: Option<&[String]>,
                        authoritative: bool,
                        syllable_len: u8| SegmentEdge {
                start,
                end,
                payload: crate::analysis::EdgePayload::Dictionary {
                    key_id: dict.resolve_edge_key_id(code, reading).unwrap(),
                    authoritative,
                    syllable_len,
                },
                kind: yivacy_types::SegmentKind::Exact,
                penalty_q16: 0,
                correction_edits: 0,
                is_abbreviation: false,
                is_fuzzy: false,
                penalize_embedded_ascii: false,
                reserve_embedded_ascii: false,
            };
            let texts = |bucket: &crate::scoring::PreparedBeamBucket| {
                bucket
                    .entries
                    .iter()
                    .map(|r| dict.entry_view(bucket.key_id, r.row_id).text())
                    .collect::<Vec<_>>()
            };

            let mut cache_gram = PreparedEntryCache::default();
            let yi_edge = edge(0, 2, "yi", Some(&["yi".into()]), true, 1);
            let yi_bucket =
                cache_gram.get_or_prepare_bucket(&dict, &yi_edge, &settings, Some(&model), None);
            assert_eq!(yi_bucket.entries.len(), 4);
            assert_eq!(texts(&yi_bucket), vec!["一", "以", "意", "议"]);

            let yishi_edge = edge(
                0,
                5,
                "yishi",
                Some(&["yi".into(), "shi".into()]),
                true,
                2,
            );
            let no_tail_pref_ctx = TestUserContext {
                active: true,
                ..Default::default()
            };
            let yishi_bucket = cache_gram.get_or_prepare_bucket(
                &dict,
                &yishi_edge,
                &settings,
                Some(&model),
                Some(&no_tail_pref_ctx),
            );
            assert_eq!(texts(&yishi_bucket), vec!["一时", "意识", "仪式", "医师"]);

            // Non-uniform bucket with octagram keeps top 4 by static score (including "西安").
            let xian_edge = edge(0, 4, "xian", None, false, 0);
            let xian_bucket =
                cache_gram.get_or_prepare_bucket(&dict, &xian_edge, &settings, Some(&model), None);
            assert_eq!(xian_bucket.entries.len(), 4);
            assert_eq!(texts(&xian_bucket)[0], "西安");

            // Non-uniform bucket without octagram/user context truncates to max_edge_entries by static score.
            let mut cache_plain = PreparedEntryCache::default();
            let xian_plain =
                cache_plain.get_or_prepare_bucket(&dict, &xian_edge, &settings, None, None);
            assert_eq!(xian_plain.entries.len(), 2);
            assert_eq!(texts(&xian_plain), vec!["西安", "先"]);

            // Tail entry beyond octagram_bucket_limit with user preference must be retained.
            let mut tail_pref_ctx = TestUserContext {
                active: true,
                ..Default::default()
            };
            tail_pref_ctx.permanent.insert(("yi".into(), "易".into()), true);
            tail_pref_ctx
                .phrase_bonuses
                .insert(("yishi".into(), "遗失".into()), 24_576);
            let mut tail_cache = PreparedEntryCache::default();
            let yi_with_pref = tail_cache.get_or_prepare_bucket(
                &dict,
                &yi_edge,
                &settings,
                Some(&model),
                Some(&tail_pref_ctx),
            );
            assert!(
                texts(&yi_with_pref).contains(&"易"),
                "permanent tail entry 易 must be retained even without a bonus"
            );
            let yishi_with_pref = tail_cache.get_or_prepare_bucket(
                &dict,
                &yishi_edge,
                &settings,
                Some(&model),
                Some(&tail_pref_ctx),
            );
            assert!(
                texts(&yishi_with_pref).contains(&"遗失"),
                "tail entry 遗失 with phrase_bonus_q16 > 0 must be retained in octagram bucket"
            );
        }

        #[test]
        fn rank_edge_entries_early_stops_on_constant_octagram_context() {
            let dict = make_dict(&[
                ("yi", "一", 1_000, &["yi"]),
                ("yi", "以", 900, &["yi"]),
                ("yi", "意", 800, &["yi"]),
                ("yi", "议", 700, &["yi"]),
                ("yi", "后", 600, &["yi"]),
                ("yi", "尾字", 500, &["yi"]),
                ("yi", "益", 400, &["yi"]),
                ("yi", "抑", 300, &["yi"]),
            ]);
            let mut settings = BeamModelSettings::for_dictionary(
                &dict,
                crate::defaults::ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
                crate::defaults::ranking_defaults::BOUNDARY_PENALTY_UNITS,
            );
            settings.max_edge_entries = 3;
            settings.max_octagram_edge_entries = 6;
            settings.octagram_start_edge_entries = 4;

            let mut ab_key = encode_unicode("前");
            ab_key.extend_from_slice(&encode_unicode("后"));
            let mut rear_key = encode_unicode("尾字");
            rear_key.push(b'$');
            let model = OctagramModel::from_bytes(build_gram_bytes(&[
                (&ab_key, 200_000),
                (&rear_key, 100_000),
            ]))
            .unwrap();

            let seg_edge = SegmentEdge {
                start: 0,
                end: 2,
                payload: crate::analysis::EdgePayload::Dictionary {
                    key_id: dict.resolve_edge_key_id("yi", Some(&["yi".into()])).unwrap(),
                    authoritative: true,
                    syllable_len: 1,
                },
                kind: yivacy_types::SegmentKind::Exact,
                penalty_q16: 0,
                correction_edits: 0,
                is_abbreviation: false,
                is_fuzzy: false,
                penalize_embedded_ascii: false,
                reserve_embedded_ascii: false,
            };
            let beam_edge = super::learned::BeamEdge {
                edge: seg_edge.clone(),
                learned_bucket: None,
                length_changing_correction: false,
            };
            let mut prepared_cache = PreparedEntryCache::default();
            let dict_bucket =
                prepared_cache.get_or_prepare_bucket(&dict, &seg_edge, &settings, Some(&model), None);
            assert_eq!(dict_bucket.entries.len(), 6);
            let prepared_edge = super::learned::PreparedBeamEdgeData {
                dictionary_entries: dict_bucket,
                learned_metadata: Vec::new(),
            };

            let scoring = BeamScoringContext {
                octagram: Some(&model),
                initial_context: &[],
                octagram_context: "",
                user_context_word: None,
                user_context: None,
            };
            let env = BeamDecodeEnv {
                dictionary: &dict,
                settings: &settings,
                scoring: &scoring,
                cancellation: None,
            };
            let mut octagram_contexts = OctagramContextCache::with_default_limit();
            let mut score_cache = BeamScoreCache::new(
                &mut octagram_contexts,
                env.settings.user_context_weight_percent(),
            );
            let mut rank_cache = BeamRankCache::default();
            let mut scratch = RankEdgeScratch::new();
            macro_rules! rank {
                ($path:expr, $ends_input:expr, $prepared_context:expr) => {
                    edge_ranking::rank_edge_entries_with_mode::<true>(
                        &EdgeRankRequest {
                            env,
                            path: $path,
                            edge: &beam_edge,
                            prepared: &prepared_edge,
                            ends_input: $ends_input,
                            prepared_context: $prepared_context,
                        },
                        &mut score_cache,
                        &mut rank_cache,
                        &mut scratch,
                    )
                    .unwrap()
                };
            }

            let mut arena = PathArena::default();
            let mut root_path = test_path(&mut arena, &[], "", "", 0);
            root_path.edge_count = 0;
            let miss_path = test_path(&mut arena, &["无匹配"], "", "无匹配", 1_000);
            let hit_path = test_path(&mut arena, &["前"], "", "前", 1_000);

            // 1. Root path without initial octagram context stops early at octagram_start_edge_entries (4).
            let root_ctx = path_ctx(&arena, &root_path, None);
            let root_status = rank!(&root_ctx, false, None);
            assert_eq!(root_status.scanned_rows, 4);
            assert_eq!(
                scratch
                    .ranked_entries()
                    .iter()
                    .map(|e| e.entry.text())
                    .collect::<Vec<_>>(),
                vec!["一", "以", "意", "议"]
            );

            // 2. Path with non-matching context and !ends_input stops early at max_edge_entries (3).
            let miss_path_ctx = path_ctx(&arena, &miss_path, None);
            let miss_ctx = model.prepare_context_history(&['无', '匹', '配']);
            let miss_status = rank!(&miss_path_ctx, false, Some(&miss_ctx));
            assert_eq!(miss_status.scanned_rows, 3);
            assert!(!miss_status.cache_hit);

            // 3. Matching context node scans all 6 prepared entries and promotes collocation "后".
            let hit_path_ctx = path_ctx(&arena, &hit_path, None);
            let hit_ctx = model.prepare_context_history(&['前']);
            let hit_status = rank!(&hit_path_ctx, false, Some(&hit_ctx));
            assert_eq!(hit_status.scanned_rows, 6);
            assert_eq!(scratch.ranked_entries()[0].entry.text(), "后");

            // 4. Terminal edge (ends_input == true) prunes dominated non-rear rows (议, 后)
            // while still scanning 尾字 (row 5) whose suffix rear bound can beat the threshold.
            let rear_status = rank!(&miss_path_ctx, true, Some(&miss_ctx));
            assert_eq!(rear_status.scanned_rows, 4);
            assert_eq!(rear_status.pruned_rows, 2);
            assert!(scratch
                .ranked_entries()
                .iter()
                .any(|e| e.entry.text() == "尾字"));
        }

        #[test]
        fn beam_edge_rank_cache_keys_on_history_and_prior_edge_count() {
            let dict = make_dict(&[
                ("yi", "一", 5_000, &["yi"]),
                ("yi", "乙", 100, &["yi"]),
            ]);
            let analysis = SegmentationAnalysis::new(&dict, "yi", 0);
            let seg_edge = analysis.edges[0].clone();
            let beam_edge = super::learned::BeamEdge {
                edge: seg_edge.clone(),
                learned_bucket: None,
                length_changing_correction: false,
            };
            let settings = BeamModelSettings::default_test();
            let mut prepared_cache = PreparedEntryCache::default();
            let mut ctx = TestUserContext {
                active: true,
                history_window: Some(1),
                ..Default::default()
            };
            ctx.history_scores.insert((vec!["前".into()], "一".into()), 2_000);
            let dict_bucket =
                prepared_cache.get_or_prepare_bucket(&dict, &seg_edge, &settings, None, Some(&ctx));
            let prepared_edge = super::learned::PreparedBeamEdgeData {
                dictionary_entries: dict_bucket,
                learned_metadata: Vec::new(),
            };
            let scoring = BeamScoringContext {
                octagram: None,
                initial_context: &[],
                octagram_context: "",
                user_context_word: None,
                user_context: Some(&ctx),
            };
            let env = BeamDecodeEnv {
                dictionary: &dict,
                settings: &settings,
                scoring: &scoring,
                cancellation: None,
            };
            let mut octagram_contexts = OctagramContextCache::with_default_limit();
            let mut score_cache = BeamScoreCache::new(
                &mut octagram_contexts,
                env.settings.user_context_weight_percent(),
            );
            let mut rank_cache = BeamRankCache::default();
            let mut scratch = RankEdgeScratch::new();

            let mut arena = PathArena::default();
            let normal_a = test_path(&mut arena, &["远A", "前"], "远A", "前", 1_000);
            let normal_b = test_path(&mut arena, &["远B", "前"], "远B", "前", 2_000);
            let hist_a = arena.history_snapshot_bounded(normal_a.node, None, &[], None);
            let hist_b = arena.history_snapshot_bounded(normal_b.node, None, &[], None);
            let ctx_a = path_ctx(&arena, &normal_a, Some(&hist_a));
            let ctx_b = path_ctx(&arena, &normal_b, Some(&hist_b));
            let req_a = EdgeRankRequest {
                env,
                path: &ctx_a,
                edge: &beam_edge,
                prepared: &prepared_edge,
                ends_input: true,
                prepared_context: None,
            };
            macro_rules! rank {
                ($path:expr) => {
                    edge_ranking::rank_edge_entries_with_mode::<true>(
                        &EdgeRankRequest {
                            path: $path,
                            ..req_a
                        },
                        &mut score_cache,
                        &mut rank_cache,
                        &mut scratch,
                    )
                    .unwrap()
                };
            }
            assert!(beam_rank_cache_key(&scoring, &ctx_a, &beam_edge, &prepared_edge, true, None).is_some());
            let first = rank!(&ctx_a);
            assert!(first.cache_eligible);
            assert!(!first.cache_hit);
            assert_eq!(scratch.ranked_entries()[0].entry.text(), "一");

            let second = rank!(&ctx_b);
            assert!(second.cache_eligible);
            assert!(second.cache_hit);

            // A different prior edge count must not reuse the cached ranking.
            let mut raised_edge_count = normal_a.clone();
            raised_edge_count.edge_count += 1;
            let ctx_raised = path_ctx(&arena, &raised_edge_count, Some(&hist_a));
            let raised = rank!(&ctx_raised);
            assert!(!raised.cache_hit);
        }

        #[test]
        fn beam_path_recombination_keeps_terminal_classification_metadata() {
            for (ends_with_partial, has_reservable_embedded_ascii) in
                [(true, false), (false, true)]
            {
                let mut arena = PathArena::default();
                let winner = test_path(&mut arena, &["前"], "", "前", 1_000);
                let winner_node = winner.node;
                let mut alternative = test_path(&mut arena, &["前"], "", "前", 900);
                alternative.flags.ends_with_partial = ends_with_partial;
                alternative.flags.has_reservable_embedded_ascii = has_reservable_embedded_ascii;
                let mut paths = vec![winner, alternative];
                let mut scratch = PruneScratch::default();
                prune_paths(
                    &mut arena,
                    &mut paths,
                    1,
                    1,
                    BeamPathReserve::None,
                    true,
                    &mut scratch,
                );
                assert!(
                    arena.recombined(winner_node).is_empty(),
                    "terminal flags must keep alternatives out of the same recombination group"
                );
            }
        }

        #[test]
        fn learned_corrections_keep_competing_ends_and_obey_the_sentence_budget() {
            let dict = make_dict(&[("ma", "吗", 1000, &["ma"])]);
            let user = TestUserContext {
                active: true,
                learned_words: Some(TestLearnedLayer::new(vec![(
                    vec!["ni".into(), "hao".into()],
                    LearnedWord {
                        code: "nihao".into(),
                        text: "尼豪".into(),
                        preference_q16: 20_000,
                    },
                )])),
                ..Default::default()
            };
            let params = Arc::new(EngineParameters::default());
            let run = |code, params: &Arc<EngineParameters>| {
                refresh_with(&dict, None, None, Some(&user), code, params)
            };
            for (code, text) in [
                ("nihao", "尼豪"),
                ("inhoa", "尼豪"),
                ("niihaoo", "尼豪"),
                ("inhoama", "尼豪吗"),
                ("niihaooma", "尼豪吗"),
                ("inhoainhoa", "尼豪尼豪"),
            ] {
                let result = run(code, &params);
                let first = &result.candidates[0].0;
                assert_eq!(first.text, text, "{code}");
                assert_eq!(first.is_correction(), code != "nihao");
                let mut cache = None;
                for end in 1..=code.len() {
                    let prefix = &code[..end];
                    let incremental = crate::refresh::refresh(
                        &dict,
                        None,
                        None,
                        Some(&user),
                        &CandidateInput {
                            previous_cache: cache.as_ref(),
                            ..candidate_input(prefix, &params)
                        },
                        None,
                    )
                    .unwrap()
                    .unwrap();
                    assert_eq!(incremental.candidates, run(prefix, &params).candidates, "{prefix}");
                    cache = Some(incremental.cache);
                }
                assert_eq!(usize::from(first.consumed_code_len), code.len());
            }
            let mut disabled = EngineParameters::default();
            disabled.pinyin.max_correction_edits = 0;
            assert!(!run("inhoa", &Arc::new(disabled)).candidates.iter()
                .any(|(c, _)| c.text == "尼豪"));
            assert!(!run("inhoainhoainhao", &params).candidates.iter()
                .any(|(c, _)| c.text == "尼豪尼豪尼豪"));
        }

        #[test]
        fn incremental_analysis_and_beam_decode_fuse_learned_words_and_honor_cancellation() {
            let dict = make_dict(&[
                ("ni", "你", 800, &["ni"]),
                ("hao", "好", 800, &["hao"]),
            ]);
            let cold = SegmentationAnalysis::new(&dict, "nihao", 0);
            let prefix = SegmentationAnalysis::new(&dict, "ni", 0);
            let inc = SegmentationAnalysis::new_incremental(
                &dict,
                "nihao",
                0,
                Some(&prefix),
                Arc::new(EngineParameters::default()),
                None,
            )
            .expect("analysis without cancellation should complete");
            assert_eq!(cold.edges.len(), inc.edges.len());

            let cancelled = AtomicBool::new(true);
            assert!(SegmentationAnalysis::new_incremental(
                &dict,
                "nihao",
                0,
                None,
                Arc::new(EngineParameters::default()),
                Some(&cancelled),
            )
            .is_none());

            let ctx = TestUserContext {
                active: true,
                learned_words: Some(TestLearnedLayer::new(vec![(
                    vec!["ni".into(), "hao".into()],
                    LearnedWord {
                        code: "nihao".into(),
                        text: "尼豪".into(),
                        preference_q16: 20_000,
                    },
                )])),
                ..Default::default()
            };
            let search = BeamSearchSettings::new(8, 8);
            let settings = BeamModelSettings::for_dictionary(&dict, 50, 1);
            let decoded = beam_candidates_with_analysis(
                &dict,
                &cold,
                search,
                &settings,
                None,
                &[tok("q", "前", &["qian"])],
                Some(&ctx),
                None,
            )
            .unwrap();
            assert!(decoded.iter().any(|d| d.candidate.text == "你好" && d.token_path.len() == 2));
            assert!(decoded.iter().any(|d| d.candidate.text == "尼豪"));
            assert!(beam_candidates_with_analysis(
                &dict,
                &cold,
                search,
                &settings,
                None,
                &[],
                None,
                Some(&cancelled)
            )
            .is_none());
        }

        #[test]
        #[should_panic(expected = "mismatched MemoryDictionary")]
        fn analysis_used_with_mismatched_dictionary_panics() {
            let dict_a = make_dict(&[("ni", "你", 800, &["ni"])]);
            let dict_b = make_dict(&[("ni", "你", 800, &["ni"])]);
            let analysis = SegmentationAnalysis::new(&dict_a, "ni", 0);
            let _ = beam_candidates_with_analysis(
                &dict_b,
                &analysis,
                BeamSearchSettings::new(4, 4),
                &BeamModelSettings::for_dictionary(
                    &dict_b,
                    crate::defaults::ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
                    crate::defaults::ranking_defaults::BOUNDARY_PENALTY_UNITS,
                ),
                None,
                &[],
                None,
                None,
            );
        }

        #[test]
        fn beam_candidates_record_uses_penalized_embedded_literal_only_for_penalized_ascii_edges() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("吧", ["ba"], 1_000),
                DictionaryEntry::from_syllables("萨", ["sa"], 1_000),
                DictionaryEntry::from_syllables("了", ["le"], 500),
                DictionaryEntry::from_syllables("我", ["wo"], 1_000),
                DictionaryEntry::from_syllables("想", ["xiang"], 1_000),
                DictionaryEntry::from_syllables("马", ["ma"], 1_000),
                DictionaryEntry::from_syllables("科", ["ke"], 1_000),
                DictionaryEntry::from_literal_code("sale", "sale", 50_000),
                DictionaryEntry::from_literal_code("blue", "blue", 10),
                DictionaryEntry::from_literal_code("make", "make", 10),
                DictionaryEntry::from_literal_code("麻科", "make", 50_000),
            ]);
            let settings = BeamSearchSettings::new(8, 16);
            let model_settings = BeamModelSettings::for_dictionary(
                &dict,
                crate::defaults::ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
                crate::defaults::ranking_defaults::BOUNDARY_PENALTY_UNITS,
            );
            let run = |code: &str| {
                beam_candidates_with_analysis(
                    &dict,
                    &SegmentationAnalysis::new(&dict, code, 0),
                    settings,
                    &model_settings,
                    None,
                    &[],
                    None,
                    None,
                )
                .unwrap()
            };
            let flagged = |decoded: &[RankedEntry], text: &str| {
                decoded
                    .iter()
                    .find(|d| d.candidate.text == text)
                    .unwrap()
                    .uses_penalized_embedded_literal
            };

            let basale = run("basale");
            assert!(flagged(&basale, "吧sale"));
            assert!(!flagged(&basale, "吧萨了"));
            assert!(!flagged(&run("sale"), "sale"));
            assert!(!flagged(&run("ba'sale"), "吧sale"));
            assert!(!flagged(&run("woxiangblue"), "我想blue"));
            let make_mixed = run("woxiangmake");
            assert!(!flagged(&make_mixed, "我想麻科"));
            assert!(flagged(&make_mixed, "我想make"));
        }

        #[test]
        fn learned_words_merge_with_dictionary_edges_and_survive_crowded_trie() {
            let dict = make_dict(&[("ni", "你", 1_000, &["ni"])]);
            let params = Arc::new(EngineParameters::default());
            let analysis = SegmentationAnalysis::new_incremental(
                &dict,
                "ni",
                0,
                None,
                Arc::clone(&params),
                None,
            )
            .unwrap();
            let user_context = TestUserContext {
                active: true,
                learned_words: Some(TestLearnedLayer::new(vec![(
                    vec!["ni".into()],
                    LearnedWord {
                        code: "ni".into(),
                        text: "拟".into(),
                        preference_q16: 12_000,
                    },
                )])),
                ..Default::default()
            };
            let scoring = BeamScoringContext {
                octagram: None,
                initial_context: &[],
                octagram_context: "",
                user_context_word: None,
                user_context: Some(&user_context),
            };
            let edges_by_start = build_beam_edges(&dict, &analysis, 2, 0, &scoring, None).unwrap();
            let ni_edges: Vec<_> = edges_by_start[0]
                .iter()
                .filter(|edge| edge.edge.code_str(&dict) == "ni" && edge.edge.end == 2)
                .collect();
            assert_eq!(ni_edges.len(), 1);
            assert!(ni_edges[0].edge.key_id().is_some());
            assert_eq!(
                ni_edges[0].learned_bucket.as_ref().map(|b| b.len()),
                Some(1)
            );

            // A high-preference learned phrase survives a crowded prefix trie.
            let dict = make_dict(&[("ni", "你", 1_000, &["ni"])]);
            let params = Arc::new(EngineParameters::default());
            let input = "ni".repeat(6);
            let analysis = SegmentationAnalysis::new_incremental(
                &dict,
                &input,
                0,
                None,
                Arc::clone(&params),
                None,
            )
            .unwrap();
            let mut words = Vec::new();
            let base_syllables = ["ni", "hao", "shi", "jie", "ma", "ne", "ba", "a", "de", "le"];
            for i in 0..300 {
                let s1 = base_syllables[i % 10];
                let s2 = base_syllables[(i / 10) % 10];
                let s3 = base_syllables[(i / 100) % 10];
                words.push((
                    vec!["ni".into(), s1.into(), s2.into(), s3.into(), "hao".into()],
                    LearnedWord {
                        code: format!("ni{s1}{s2}{s3}hao"),
                        text: format!("低优词{i}"),
                        preference_q16: 100 + i as i32,
                    },
                ));
            }
            words.push((
                vec!["ni".into(); 6],
                LearnedWord {
                    code: input.clone(),
                    text: "高优短语".into(),
                    preference_q16: 50_000,
                },
            ));
            let user_context = TestUserContext {
                active: true,
                learned_words: Some(TestLearnedLayer::new(words)),
                ..Default::default()
            };
            let scoring = BeamScoringContext {
                octagram: None,
                initial_context: &[],
                octagram_context: "",
                user_context_word: None,
                user_context: Some(&user_context),
            };
            let edges_by_start =
                build_beam_edges(&dict, &analysis, input.len(), 0, &scoring, None).unwrap();
            assert!(edges_by_start[0].iter().any(|edge| {
                edge.learned_bucket
                    .as_ref()
                    .is_some_and(|bucket| bucket.iter().any(|w| w.text == "高优短语"))
            }));
        }

        #[test]
        fn beam_path_pruning_enforces_beam_width_and_recombined_cap_with_reserve() {
            let mut arena = PathArena::default();
            let mut paths = Vec::new();
            for i in 0..8 {
                let text = format!("纠{i}");
                let mut path = test_path(&mut arena, &[&text], "前", &text, 5_000 - (i as i64) * 10);
                path.flags.correction_edits = 1;
                paths.push(path);
            }
            for i in 0..8 {
                let text = format!("精{i}");
                let path = test_path(&mut arena, &[&text], "前", &text, 4_000 - (i as i64) * 10);
                paths.push(path);
            }
            let mut scratch = PruneScratch::default();
            prune_paths(
                &mut arena,
                &mut paths,
                6,
                1,
                BeamPathReserve::Correction(2),
                true,
                &mut scratch,
            );
            assert_eq!(paths.len(), 6, "recombination with reserve must not exceed beam_width");
            assert_eq!(
                paths.iter().filter(|p| p.flags.correction_edits > 0).count(),
                6.min(8).min(paths.len()),
                "protected higher-scoring corrections keep up to their available slots"
            );

            // Repeated batch pruning on the same winner must cap total recombined arcs at 16.
            let mut batch_arena = PathArena::default();
            let winner = test_path(&mut batch_arena, &["头", "中", "国"], "中", "国", 10_000);
            let mut batch1 = vec![winner.clone()];
            for i in 0..10 {
                let prefix = format!("异{i}");
                batch1.push(test_path(
                    &mut batch_arena,
                    &[&prefix, "中", "国"],
                    "中",
                    "国",
                    9_900 - (i as i64) * 10,
                ));
            }
            prune_paths(
                &mut batch_arena,
                &mut batch1,
                4,
                1,
                BeamPathReserve::None,
                true,
                &mut scratch,
            );
            assert_eq!(batch_arena.recombined(winner.node).len(), 10);

            let mut batch2 = vec![batch1[0].clone()];
            for i in 10..20 {
                let prefix = format!("异{i}");
                batch2.push(test_path(
                    &mut batch_arena,
                    &[&prefix, "中", "国"],
                    "中",
                    "国",
                    9_800 - (i as i64) * 10,
                ));
            }
            prune_paths(
                &mut batch_arena,
                &mut batch2,
                4,
                1,
                BeamPathReserve::None,
                true,
                &mut scratch,
            );
            assert_eq!(
                batch_arena.recombined(winner.node).len(),
                16,
                "total recombined arcs across batches must remain capped at 16"
            );
        }

        #[test]
        fn k_best_keeps_high_scoring_endings_with_a_shared_prefix() {
            let dict = make_dict(&[
                ("wo", "我", 50000, &["wo"]),
                ("jintian", "今天", 50000, &["jin", "tian"]),
                ("xiang", "想", 50000, &["xiang"]),
                ("xiang", "向", 5000, &["xiang"]),
                ("shi", "是", 50000, &["shi"]),
                ("shi", "时", 49000, &["shi"]),
                ("shi", "事", 48000, &["shi"]),
                ("shi", "市", 47000, &["shi"]),
                ("shi", "试", 46000, &["shi"]),
            ]);
            let analysis = SegmentationAnalysis::new(&dict, "wojintianxiangshi", 0);
            let rows = beam_candidates_with_analysis(
                &dict, &analysis, BeamSearchSettings::new(16, 5),
                &BeamModelSettings::for_dictionary(&dict, 0, 16), None, &[], None, None,
            ).unwrap();
            assert_eq!(rows.len(), 5);
            assert!(rows.iter().any(|row| row.candidate.text == "我今天想试"));
        }

        #[test]
        fn markov_recombination_kbest_recovers_pruned_prefix_ambiguities() {
            let dict = make_dict(&[
                ("ta", "他", 50_000, &["ta"]),
                ("ta", "她", 49_500, &["ta"]),
                ("ta", "它", 49_000, &["ta"]),
                ("zai", "在", 50_000, &["zai"]),
                ("kan", "看", 50_000, &["kan"]),
                ("shu", "书", 50_000, &["shu"]),
            ]);
            let analysis = SegmentationAnalysis::new(&dict, "tazaikanshu", 0);
            // paths_per_context = 1 collapses 他在看书 / 她在看书 / 它在看书 at intermediate positions,
            // so only Markov recombination K-best can recover 她在看书 and 它在看书 at the end.
            let settings = BeamSearchSettings::new(4, 8).with_paths_per_context(1);
            let model_settings = BeamModelSettings::for_dictionary(&dict, 0, 16);
            let decoded = beam_candidates_with_analysis(
                &dict,
                &analysis,
                settings,
                &model_settings,
                None,
                &[],
                None,
                None,
            )
            .unwrap();
            let texts: Vec<_> = decoded.iter().map(|d| d.candidate.text.as_str()).collect();
            assert!(texts.contains(&"他在看书"), "{texts:?}");
            assert!(texts.contains(&"她在看书"), "{texts:?}");
            assert!(texts.contains(&"它在看书"), "{texts:?}");
            for row in &decoded {
                assert_eq!(row.beam_fork, row.candidate.text != "他在看书", "{texts:?}");
            }

            // Bounded 1-word user context (e.g. UserOverlay) keeps Markov recombination enabled,
            // whereas unbounded or multi-word windows conservatively disable it.
            let mut bounded_ctx = TestUserContext {
                active: true,
                history_window: Some(1),
                ..Default::default()
            };
            bounded_ctx.phrase_bonuses.insert(("zai".into(), "在".into()), 1_000);
            let decoded_bounded = beam_candidates_with_analysis(
                &dict,
                &analysis,
                settings,
                &model_settings,
                None,
                &[],
                Some(&bounded_ctx),
                None,
            )
            .unwrap();
            let bounded_texts: Vec<_> = decoded_bounded
                .iter()
                .map(|d| d.candidate.text.as_str())
                .collect();
            assert!(bounded_texts.contains(&"它在看书"), "{bounded_texts:?}");

            for window in [None, Some(2)] {
                let unbounded_ctx = TestUserContext {
                    active: true,
                    history_window: window,
                    ..Default::default()
                };
                let decoded_unbounded = beam_candidates_with_analysis(
                    &dict,
                    &analysis,
                    settings,
                    &model_settings,
                    None,
                    &[],
                    Some(&unbounded_ctx),
                    None,
                )
                .unwrap();
                assert_eq!(
                    decoded_unbounded.len(),
                    1,
                    "window={window:?} must disable recombination and keep 1 path"
                );
            }
        }

        #[test]
        fn octagram_context_reranks_without_triggering_user_context_scores() {
            let mut ab_key = encode_unicode("今天");
            ab_key.extend_from_slice(&encode_unicode("天气"));
            let model = OctagramModel::from_bytes(build_gram_bytes(&[(&ab_key, 200_000)])).unwrap();

            let dict = make_dict(&[
                ("tianqi", "添气", 10_000, &["tian", "qi"]),
                ("tianqi", "天气", 1_000, &["tian", "qi"]),
            ]);
            let params = Arc::new(EngineParameters::default());

            // Give "添气" a huge user bigram bonus if "今天" were treated as user history.
            let mut user = TestUserContext {
                active: true,
                ..Default::default()
            };
            user.bigrams.insert(("今天".into(), "添气".into()), 200_000);
            let sink = TestSnapshot(Arc::new(user));

            let baseline = refresh_with(
                &dict,
                Some(&model),
                None,
                Some(sink.snapshot()),
                "tianqi",
                &params,
            );
            assert_eq!(baseline.candidates[0].0.text, "添气");

            let reranked = crate::refresh::refresh(
                &dict,
                Some(&model),
                None,
                Some(sink.snapshot()),
                &CandidateInput {
                    octagram_context: "今天",
                    ..candidate_input("tianqi", &params)
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(reranked.candidates[0].0.text, "天气");
            assert!(reranked.candidates[0]
                .0
                .attributes
                .contains(&CandidateAttribute::Gram));
        }

        #[test]
        fn incremental_beam_prefix_cache_matches_fresh_refresh_across_keystrokes() {
            let dict = make_dict(&[
                ("wo", "我", 80_000, &["wo"]),
                ("men", "们", 80_000, &["men"]),
                ("women", "我们", 90_000, &["wo", "men"]),
                ("xia", "下", 40_000, &["xia"]),
                ("wu", "午", 40_000, &["wu"]),
                ("xiawu", "下午", 85_000, &["xia", "wu"]),
                ("qu", "去", 75_000, &["qu"]),
                ("qu", "区", 76_000, &["qu"]),
                ("tu", "图", 30_000, &["tu"]),
                ("shu", "书", 30_000, &["shu"]),
                ("guan", "馆", 30_000, &["guan"]),
                ("tushuguan", "图书馆", 95_000, &["tu", "shu", "guan"]),
                ("jin", "今", 50_000, &["jin"]),
                ("tian", "天", 50_000, &["tian"]),
                ("jintian", "今天", 92_000, &["jin", "tian"]),
            ]);
            let mut xiawu_qu = encode_unicode("下午");
            xiawu_qu.extend_from_slice(&encode_unicode("去"));
            let mut qu_tu = encode_unicode("去图");
            qu_tu.extend_from_slice(&encode_unicode("书"));
            let model = OctagramModel::from_bytes(build_gram_bytes(&[
                (&xiawu_qu, 200_000),
                (&qu_tu, 180_000),
            ]))
            .unwrap();
            let params = Arc::new(EngineParameters::default());
            let learned = TestSnapshot(Arc::new(TestUserContext {
                active: true,
                learned_words: Some(TestLearnedLayer::new(vec![(
                    vec!["wo".into(), "men".into()],
                    LearnedWord {
                        code: "women".into(),
                        text: "我门".into(),
                        preference_q16: 60_000,
                    },
                )])),
                ..Default::default()
            }));

            for use_gram in [false, true] {
                for sink in [None, Some(learned.snapshot())] {
                    let octagram = use_gram.then_some(&model);
                    let run = |code: &str, previous_cache: Option<&crate::refresh::RefreshCache>| {
                        crate::refresh::refresh(
                            &dict,
                            octagram,
                            None,
                            sink,
                            &CandidateInput {
                                previous_cache,
                                ..candidate_input(code, &params)
                            },
                            None,
                        )
                        .unwrap()
                        .unwrap()
                    };
                    let mut previous_cache = None;
                    let full_input = "womenxiawuqutushuguan";
                    for end in 1..=full_input.len() {
                        let prefix = &full_input[..end];
                        let inc = run(prefix, previous_cache.as_ref());
                        let fresh = run(prefix, None);
                        assert_eq!(
                            inc.candidates, fresh.candidates,
                            "mismatch on prefix={prefix} use_gram={use_gram} learned={}",
                            sink.is_some()
                        );
                        previous_cache = Some(inc.cache);
                    }

                    // Backspace transition must match fresh decode too.
                    let back = "womenxiawuqutushugua";
                    let backspaced = run(back, previous_cache.as_ref());
                    let fresh_back = run(back, None);
                    assert_eq!(backspaced.candidates, fresh_back.candidates);
                }
            }
        }

        #[test]
        fn learned_word_on_ambiguous_seam_is_not_marked_abbreviation() {
            let dict = make_dict(&[
                ("xi", "西", 1_000, &["xi"]),
                ("an", "安", 1_000, &["an"]),
                ("xian", "先", 500, &["xian"]),
            ]);
            let analysis = SegmentationAnalysis::new(&dict, "xian", 0);
            let ctx = TestUserContext {
                learned_words: Some(TestLearnedLayer::new(vec![(
                    vec!["xi".into(), "an".into()],
                    LearnedWord {
                        code: "xian".into(),
                        text: "西安".into(),
                        preference_q16: 16_384,
                    },
                )])),
                active: true,
                ..Default::default()
            };
            let settings = BeamModelSettings::for_dictionary(&dict, 20, 32);
            let decoded = beam_candidates_with_analysis(
                &dict,
                &analysis,
                BeamSearchSettings::new(16, 16),
                &settings,
                None,
                &[],
                Some(&ctx),
                None,
            )
            .unwrap();
            let xian = decoded
                .iter()
                .find(|entry| entry.candidate.text == "西安")
                .expect("learned 西安 should be decoded");
            assert!(
                !xian.candidate.is_abbreviation(),
                "ambiguous seam learned word must not be marked Abbreviation: {:?}",
                xian.candidate
            );
        }

        #[test]
        fn beam_prefix_cache_invalidates_when_user_context_word_changes() {
            let dict = make_dict(&[
                ("kai", "开", 1_000, &["kai"]),
                ("xin", "新", 1_000, &["xin"]),
                ("kaixin", "开新", 5_000, &["kai", "xin"]),
                ("kaixin", "开心", 1_000, &["kai", "xin"]),
            ]);
            let params = Arc::new(EngineParameters::default());
            let mut ctx = TestUserContext {
                active: true,
                history_window: Some(1),
                ..Default::default()
            };
            ctx.bigrams.insert(("你好".into(), "开心".into()), 80_000);
            let sink = TestSnapshot(Arc::new(ctx));

            let first = refresh_with(
                &dict,
                None,
                None,
                Some(sink.snapshot()),
                "kaixin",
                &params,
            );
            assert_eq!(first.candidates[0].0.text, "开新");

            let second = crate::refresh::refresh(
                &dict,
                None,
                None,
                Some(sink.snapshot()),
                &CandidateInput {
                    user_context_word: Some("你好"),
                    previous_cache: Some(&first.cache),
                    ..candidate_input("kaixin", &params)
                },
                None,
            )
            .unwrap()
            .unwrap();
            assert_eq!(second.candidates[0].0.text, "开心");
        }

        #[test]
        fn octagram_history_and_miss_boundary_penalty_guards() {
            let mut history = OctagramHistory::from_initial(&[], "一二");
            for word in ["三", "四", "五", "六"] {
                history = history.extended(word);
            }
            assert_eq!(history.as_slice(), &['二', '三', '四', '五', '六']);
            let empty = OctagramHistory::default();
            assert!(empty.as_slice().is_empty());

            // A miss uses a milder boundary baseline than a collocation hit.
            let settings = BeamModelSettings::for_dictionary(
                &make_dict(&[("ta", "他", 1_000, &["ta"])]),
                crate::defaults::ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
                crate::defaults::ranking_defaults::OCTAGRAM_BOUNDARY_PENALTY_UNITS,
            );
            let hit = crate::scoring::raw_boundary_penalty_q16(true, 1, false, &settings);
            let miss = crate::scoring::octagram_miss_boundary_penalty_q16(1, false);
            let ascii_miss = crate::scoring::octagram_miss_boundary_penalty_q16(1, true);
            assert_eq!(hit, 56 * 1_024);
            assert_eq!(miss, 28 * 1_024);
            assert_eq!(ascii_miss, 32 * 1_024);
            assert!(miss < hit);
        }

        #[test]
        fn prune_paths_reserves_a_low_scoring_prefix_and_segmentation_variant() {
            let mut arena = PathArena::default();
            let mut split = test_path(&mut arena, &["这个", "菜", "能用"], "菜", "能用", 100);
            split.edge_count = 2;
            split.last_step_len = 8;
            let mut paths = vec![split];
            for index in 0..40 {
                let suffix = format!("用{index}");
                paths.push(test_path(
                    &mut arena,
                    &["这个", "才能", "用", suffix.as_str()],
                    "这个",
                    "才能",
                    1_000 - i64::from(index),
                ));
            }
            let mut scratch = PruneScratch::default();
            scratch.long_sentence_diversity = true;
            prune_paths(
                &mut arena,
                &mut paths,
                40,
                100,
                BeamPathReserve::None,
                false,
                &mut scratch,
            );
            assert_eq!(paths.len(), 40);
            assert!(paths.iter().any(|path| arena.full_text(path.node) == "这个菜能用"));
        }

        #[test]
        fn cache_lease_restores_taken_cache_commits_replacement_and_skips_unacquired_cache() {
            use std::sync::Mutex;

            let shared = Arc::new(Mutex::new(vec![1u8, 2, 3]));
            let lease = CacheLease::<Vec<u8>>::acquire(Some(Arc::clone(&shared)));
            assert!(shared.lock().expect("cache lock").is_empty());
            drop(lease);
            assert_eq!(*shared.lock().expect("cache lock"), vec![1, 2, 3]);

            // A committed replacement is returned; an unacquired cache is left untouched.
            let shared = Arc::new(Mutex::new(vec![1u8]));
            let mut lease = CacheLease::<Vec<u8>>::acquire(Some(Arc::clone(&shared)));
            lease.value_mut().push(4);
            let restored = lease.into_shared();
            assert!(Arc::ptr_eq(&shared, &restored));
            assert_eq!(*shared.lock().expect("cache lock"), vec![1, 4]);

            let guard = shared.lock().expect("cache lock");
            let lease = CacheLease::<Vec<u8>>::acquire(Some(Arc::clone(&shared)));
            drop(guard);
            drop(lease);
            assert_eq!(*shared.lock().expect("cache lock"), vec![1, 4]);
        }

        struct DeOctagramEdgeFixture {
            dict: MemoryDictionary,
            model: OctagramModel,
            settings: BeamModelSettings,
            beam_edge: super::learned::BeamEdge<'static>,
            prepared_edge: super::learned::PreparedBeamEdgeData,
        }

        fn de_octagram_edge_fixture(
            rows: &[(&str, &str, i32, &[&str])],
            grams: &[(&[u8], u32)],
            max_edge_entries: usize,
            octagram_entry_limit: usize,
        ) -> DeOctagramEdgeFixture {
            let dict = make_dict(rows);
            let model = OctagramModel::from_bytes(build_gram_bytes(grams)).unwrap();
            let mut settings = BeamModelSettings::for_dictionary(
                &dict,
                crate::defaults::ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
                crate::defaults::ranking_defaults::OCTAGRAM_BOUNDARY_PENALTY_UNITS,
            );
            settings.max_edge_entries = max_edge_entries;
            settings.max_octagram_edge_entries = octagram_entry_limit;
            let seg_edge = SegmentEdge {
                start: 0,
                end: 2,
                payload: crate::analysis::EdgePayload::Dictionary {
                    key_id: dict.resolve_edge_key_id("de", Some(&["de".into()])).unwrap(),
                    authoritative: true,
                    syllable_len: 1,
                },
                kind: yivacy_types::SegmentKind::Exact,
                penalty_q16: 0,
                correction_edits: 0,
                is_abbreviation: false,
                is_fuzzy: false,
                penalize_embedded_ascii: false,
                reserve_embedded_ascii: false,
            };
            let beam_edge = super::learned::BeamEdge {
                edge: seg_edge.clone(),
                learned_bucket: None,
                length_changing_correction: false,
            };
            let mut prepared_cache = PreparedEntryCache::default();
            let dict_bucket = prepared_cache.get_or_prepare_bucket(
                &dict,
                &seg_edge,
                &settings,
                Some(&model),
                None,
            );
            let prepared_edge = super::learned::PreparedBeamEdgeData {
                dictionary_entries: dict_bucket,
                learned_metadata: Vec::new(),
            };
            DeOctagramEdgeFixture {
                dict,
                model,
                settings,
                beam_edge,
                prepared_edge,
            }
        }

        #[test]
        fn static_rank_cache_reuses_across_octagram_suffixes_with_exact_scores_and_order() {
            let mut key_a = encode_unicode("甲");
            key_a.extend_from_slice(&encode_unicode("德"));
            let mut key_b = encode_unicode("乙");
            key_b.extend_from_slice(&encode_unicode("等"));
            let mut rear_key = encode_unicode("等");
            rear_key.push(b'$');
            let fixture = de_octagram_edge_fixture(
                &[
                    ("de", "的", 10_000, &["de"]),
                    ("de", "得", 9_900, &["de"]),
                    ("de", "地", 9_800, &["de"]),
                    ("de", "德", 9_700, &["de"]),
                    ("de", "登", 9_600, &["de"]),
                    ("de", "等", 9_500, &["de"]),
                ],
                &[
                    (&key_a, 180_000),
                    (&key_b, 200_000),
                    (&rear_key, 260_000),
                ],
                3,
                6,
            );
            let scoring = BeamScoringContext {
                octagram: Some(&fixture.model),
                initial_context: &[],
                octagram_context: "",
                user_context_word: None,
                user_context: None,
            };
            let env = BeamDecodeEnv {
                dictionary: &fixture.dict,
                settings: &fixture.settings,
                scoring: &scoring,
                cancellation: None,
            };
            let rank_req = |path, ends_input, prepared_context| EdgeRankRequest {
                env,
                path,
                edge: &fixture.beam_edge,
                prepared: &fixture.prepared_edge,
                ends_input,
                prepared_context,
            };
            let mut octagram_contexts = OctagramContextCache::with_default_limit();
            let mut score_cache = BeamScoreCache::new(
                &mut octagram_contexts,
                env.settings.user_context_weight_percent(),
            );
            let mut rank_cache = BeamRankCache::default();
            let mut scratch = RankEdgeScratch::new();
            let mut arena = PathArena::default();
            let path_a = test_path(&mut arena, &["甲"], "", "甲", 10_000);
            let path_b = test_path(&mut arena, &["乙"], "", "乙", 10_000);
            let path_miss = test_path(&mut arena, &["无"], "", "无", 10_000);
            let ctx_a = fixture.model.prepare_context_history(&['甲']);
            let ctx_b = fixture.model.prepare_context_history(&['乙']);
            let ctx_miss = fixture.model.prepare_context_history(&['无']);
            let path_ctx_a = path_ctx(&arena, &path_a, None);
            let path_ctx_b = path_ctx(&arena, &path_b, None);
            let path_ctx_miss = path_ctx(&arena, &path_miss, None);

            // Plain dictionary buckets are read directly from PreparedBeamBucketData without static_buckets.
            let first = edge_ranking::rank_edge_entries_with_mode::<true>(
                &rank_req(&path_ctx_a, false, Some(&ctx_a)),
                &mut score_cache,
                &mut rank_cache,
                &mut scratch,
            )
            .unwrap();
            assert!(!first.cache_hit);
            assert!(!first.static_cache_lookup);
            assert!(!first.static_cache_hit);
            assert!(first.dynamic_score_evals > 0);
            assert_eq!(scratch.ranked_entries()[0].entry.text(), "德");
            let expected_a: Vec<_> = scratch
                .ranked_entries()
                .iter()
                .map(|item| (item.entry.text(), item.scores))
                .collect();

            // Distinct octagram suffix misses full cache (suffix stays in key) and skips static overlay cache.
            let second = edge_ranking::rank_edge_entries_with_mode::<true>(
                &rank_req(&path_ctx_b, false, Some(&ctx_b)),
                &mut score_cache,
                &mut rank_cache,
                &mut scratch,
            )
            .unwrap();
            assert!(!second.cache_hit);
            assert!(!second.static_cache_lookup);
            assert!(!second.static_cache_hit);
            assert!(second.dynamic_score_evals > 0);
            assert_eq!(scratch.ranked_entries()[0].entry.text(), "等");

            // Repeating the first suffix hits the full cache and reproduces exact scores and order.
            let repeat_a = edge_ranking::rank_edge_entries_with_mode::<true>(
                &rank_req(&path_ctx_a, false, Some(&ctx_a)),
                &mut score_cache,
                &mut rank_cache,
                &mut scratch,
            )
            .unwrap();
            assert!(repeat_a.cache_hit);
            assert!(!repeat_a.static_cache_lookup);
            assert_eq!(repeat_a.dynamic_score_evals, 0);
            let actual_a: Vec<_> = scratch
                .ranked_entries()
                .iter()
                .map(|item| (item.entry.text(), item.scores))
                .collect();
            assert_eq!(actual_a, expected_a);

            // Unmatched context with ends_input=true evaluates cached rear scores with 0 dynamic evals.
            let rear_only = edge_ranking::rank_edge_entries_with_mode::<true>(
                &rank_req(&path_ctx_miss, true, Some(&ctx_miss)),
                &mut score_cache,
                &mut rank_cache,
                &mut scratch,
            )
            .unwrap();
            assert!(!rear_only.cache_hit);
            assert!(!rear_only.static_cache_lookup);
            assert_eq!(rear_only.dynamic_score_evals, 0);
            assert_eq!(scratch.ranked_entries()[0].entry.text(), "等");
        }

        #[test]
        fn exact_pruning_matches_full_scan_for_ties_function_words_ascii_and_extremes() {
            // Mix: function word '的' intentionally ranked low, tied weights, ASCII entry,
            // CJK '两' (low byte 0x24), and a rear-scored terminal word.
            let mut rows: Vec<(&str, String, i32, &[&str])> = Vec::new();
            let de_reading: &[&str] = &["de"];
            for i in 0..8 {
                rows.push(("de", format!("字{i:02}"), 50_000, de_reading));
            }
            rows.push(("de", "ab".into(), 49_000, de_reading));
            for i in 8..18 {
                rows.push(("de", format!("候{i:02}"), 40_000 - i * 100, de_reading));
            }
            // Place '的' past max_edge_entries so naive early-stop would drop it.
            rows.push(("de", "的".into(), 30_000, de_reading));
            rows.push(("de", "两".into(), 29_000, de_reading));
            rows.push(("de", "尾词".into(), 28_000, de_reading));
            let row_refs: Vec<_> = rows
                .iter()
                .map(|(code, text, weight, reading)| (*code, text.as_str(), *weight, *reading))
                .collect();

            let mut key_liang = encode_unicode("前");
            key_liang.extend_from_slice(&encode_unicode("两"));
            let mut key_huge = encode_unicode("巨");
            key_huge.extend_from_slice(&encode_unicode("词"));
            let mut rear_key = encode_unicode("尾词");
            rear_key.push(b'$');
            let fixture = de_octagram_edge_fixture(
                &row_refs,
                &[
                    (&key_liang, 260_000),
                    (&key_huge, 500_000),
                    (&rear_key, 240_000),
                ],
                6,
                32,
            );

            let mut arena = PathArena::default();
            let paths = [
                ("无匹配", 10_000i64, 1u16),
                ("前", 10_000i64, 1u16),
                ("前", i64::from(i32::MAX), 1u16),
                ("前", i64::from(i32::MIN) + 500_000, 1u16),
                ("无匹配", 0i64, 0u16),
            ];
            for use_gram in [false, true] {
                let scoring = BeamScoringContext {
                    octagram: use_gram.then_some(&fixture.model),
                    initial_context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    user_context: None,
                };
                let env = BeamDecodeEnv {
                    dictionary: &fixture.dict,
                    settings: &fixture.settings,
                    scoring: &scoring,
                    cancellation: None,
                };
                for (last_word, score, edge_count) in paths {
                    let mut path = test_path(&mut arena, &[last_word], "", last_word, score);
                    path.edge_count = edge_count;
                    let pctx = path_ctx(&arena, &path, None);
                    let prep_ctx = scoring.prepared_octagram_context(
                        edge_count,
                        path.octagram_history.as_slice(),
                        None,
                    );
                    for ends_input in [false, true] {
                        let req = EdgeRankRequest {
                            env,
                            path: &pctx,
                            edge: &fixture.beam_edge,
                            prepared: &fixture.prepared_edge,
                            ends_input,
                            prepared_context: prep_ctx.as_ref(),
                        };
                        let mut pruned_oct = OctagramContextCache::with_default_limit();
                        let mut pruned_sc = BeamScoreCache::new(
                &mut pruned_oct,
                env.settings.user_context_weight_percent(),
            );
                        let mut pruned_rc = BeamRankCache::default();
                        let mut pruned_scratch = RankEdgeScratch::new();
                        let pruned_status = edge_ranking::rank_edge_entries_with_mode::<true>(
                            &req,
                            &mut pruned_sc,
                            &mut pruned_rc,
                            &mut pruned_scratch,
                        )
                        .unwrap();

                        let mut full_oct = OctagramContextCache::with_default_limit();
                        let mut full_sc = BeamScoreCache::new(
                &mut full_oct,
                env.settings.user_context_weight_percent(),
            );
                        let mut full_rc = BeamRankCache::default();
                        let mut full_scratch = RankEdgeScratch::new();
                        let full_status = edge_ranking::rank_edge_entries_with_mode::<false>(
                            &req,
                            &mut full_sc,
                            &mut full_rc,
                            &mut full_scratch,
                        )
                        .unwrap();

                        assert_eq!(full_status.pruned_rows, 0);
                        let pruned_res: Vec<_> = pruned_scratch
                            .ranked_entries()
                            .iter()
                            .map(|e| (e.entry.text(), e.entry.code(), e.scores))
                            .collect();
                        let full_res: Vec<_> = full_scratch
                            .ranked_entries()
                            .iter()
                            .map(|e| (e.entry.text(), e.entry.code(), e.scores))
                            .collect();
                        assert_eq!(
                            pruned_res, full_res,
                            "mismatch use_gram={use_gram} last={last_word} score={score} edge_count={edge_count} ends_input={ends_input}"
                        );
                        assert_eq!(
                            pruned_status.scanned_rows + pruned_status.pruned_rows,
                            full_status.scanned_rows
                        );
                    }
                }
            }
        }

        #[test]
        fn beam_decode_pruning_matches_full_scan_on_long_ambiguous_sentence() {
            let mut rows: Vec<(&str, String, i32, &[&str])> = Vec::new();
            let syllables: &[(&str, &str, &[&str])] = &[
                ("wo", "我", &["wo"]),
                ("men", "们", &["men"]),
                ("jin", "今", &["jin"]),
                ("tian", "天", &["tian"]),
                ("xia", "下", &["xia"]),
                ("wu", "午", &["wu"]),
                ("qu", "去", &["qu"]),
                ("tu", "图", &["tu"]),
                ("shu", "书", &["shu"]),
                ("guan", "馆", &["guan"]),
                ("kan", "看", &["kan"]),
                ("shu", "树", &["shu"]),
            ];
            for &(code, base, reading) in syllables {
                for i in 0..20 {
                    let text = if i == 0 {
                        base.to_owned()
                    } else {
                        format!("{base}{i}")
                    };
                    rows.push((code, text, 50_000 - i * 250, reading));
                }
            }
            // Add ties and multi-syllable ambiguities.
            rows.push(("women", "我们".into(), 95_000, &["wo", "men"]));
            rows.push(("women", "我门".into(), 95_000, &["wo", "men"]));
            rows.push(("jintian", "今天".into(), 90_000, &["jin", "tian"]));
            rows.push(("xiawu", "下午".into(), 88_000, &["xia", "wu"]));
            rows.push(("tushuguan", "图书馆".into(), 98_000, &["tu", "shu", "guan"]));
            rows.push(("kanshu", "看书".into(), 86_000, &["kan", "shu"]));
            rows.push(("kanshu", "砍树".into(), 86_000, &["kan", "shu"]));
            rows.push(("xian", "先".into(), 60_000, &["xian"]));
            rows.push(("xi", "西".into(), 60_000, &["xi"]));
            rows.push(("an", "安".into(), 60_000, &["an"]));
            rows.push(("xian", "西安".into(), 62_000, &["xi", "an"]));

            let row_refs: Vec<_> = rows
                .iter()
                .map(|(code, text, weight, reading)| (*code, text.as_str(), *weight, *reading))
                .collect();
            let dict = make_dict(&row_refs);

            let mut k1 = encode_unicode("我们");
            k1.extend_from_slice(&encode_unicode("今天"));
            let mut k2 = encode_unicode("下午");
            k2.extend_from_slice(&encode_unicode("去"));
            let mut k3 = encode_unicode("图书馆");
            k3.extend_from_slice(&encode_unicode("看书"));
            let mut r1 = encode_unicode("看书");
            r1.push(b'$');
            let model = OctagramModel::from_bytes(build_gram_bytes(&[
                (&k1, 180_000),
                (&k2, 190_000),
                (&k3, 210_000),
                (&r1, 150_000),
            ]))
            .unwrap();

            let settings = BeamModelSettings::for_dictionary(
                &dict,
                crate::defaults::ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
                crate::defaults::ranking_defaults::OCTAGRAM_BOUNDARY_PENALTY_UNITS,
            );
            let inputs = [
                "womenjintianxiawuqutushuguankanshu",
                "womenxianqutushuguankanshu",
                "wo",
            ];
            for input in inputs {
                let analysis = SegmentationAnalysis::new(&dict, input, 1);
                let search = BeamSearchSettings::new(16, 16);
                for octagram in [None, Some(&model)] {
                    let pruned = beam_candidates_with_analysis(
                        &dict, &analysis, search, &settings, octagram, &[], None, None,
                    )
                    .unwrap();
                    let full = beam_candidates_full_scan(
                        &dict, &analysis, search, &settings, octagram, &[], None, None,
                    )
                    .unwrap();
                    assert_eq!(
                        pruned,
                        full,
                        "beam decode mismatch on input={input} has_gram={}",
                        octagram.is_some()
                    );
                }
            }
        }

        #[test]
        fn incremental_differential_append_backspace_midedit_fuzzy_correction_and_invalidation() {
            let dict_a = make_dict(&[
                ("wo", "我", 90_000, &["wo"]),
                ("men", "们", 88_000, &["men"]),
                ("women", "我们", 95_000, &["wo", "men"]),
                ("jin", "今", 80_000, &["jin"]),
                ("tian", "天", 82_000, &["tian"]),
                ("jintian", "今天", 94_000, &["jin", "tian"]),
                ("xia", "下", 75_000, &["xia"]),
                ("wu", "午", 75_000, &["wu"]),
                ("xiawu", "下午", 90_000, &["xia", "wu"]),
                ("qu", "去", 88_000, &["qu"]),
                ("tu", "图", 70_000, &["tu"]),
                ("shu", "书", 72_000, &["shu"]),
                ("guan", "馆", 72_000, &["guan"]),
                ("tushuguan", "图书馆", 96_000, &["tu", "shu", "guan"]),
                ("kan", "看", 84_000, &["kan"]),
                ("kanshu", "看书", 90_000, &["kan", "shu"]),
                ("xue", "学", 82_000, &["xue"]),
                ("xi", "西", 80_000, &["xi"]),
                ("xi", "习", 84_000, &["xi"]),
                ("xuexi", "学习", 92_000, &["xue", "xi"]),
                ("an", "安", 78_000, &["an"]),
                ("xian", "先", 82_000, &["xian"]),
                ("xian", "西安", 85_000, &["xi", "an"]),
                ("fan", "方", 80_000, &["fan"]),
                ("gan", "案", 70_000, &["gan"]),
                ("fangan", "方案", 91_000, &["fang", "an"]),
                ("fangan", "反感", 86_000, &["fan", "gan"]),
                ("fang", "放", 78_000, &["fang"]),
                ("ping", "平", 80_000, &["ping"]),
                ("pingan", "平安", 90_000, &["ping", "an"]),
                ("zhi", "知", 76_000, &["zhi"]),
                ("shi", "识", 76_000, &["shi"]),
                ("zhishi", "知识", 91_000, &["zhi", "shi"]),
                ("zishi", "姿势", 82_000, &["zi", "shi"]),
                ("ni", "你", 88_000, &["ni"]),
                ("hao", "好", 88_000, &["hao"]),
                ("nihao", "你好", 96_000, &["ni", "hao"]),
                ("ai", "爱", 86_000, &["ai"]),
                ("rust", "rust", 50_000, &[]),
                ("api", "API", 48_000, &[]),
            ]);
            let dict_b = make_dict(&[
                ("women", "我门", 95_000, &["wo", "men"]),
                ("nihao", "泥嚎", 96_000, &["ni", "hao"]),
                ("xian", "县", 85_000, &["xian"]),
            ]);

            let mut default_params = EngineParameters::default();
            default_params.pinyin.max_correction_edits = 2;
            let corr_params = Arc::new(default_params);

            let mut fuzzy_params = EngineParameters::default();
            fuzzy_params.pinyin.max_correction_edits = 1;
            fuzzy_params.pinyin.fuzzy.zh_z = true;
            fuzzy_params.pinyin.fuzzy.an_ang = true;
            let fuzzy_params = Arc::new(fuzzy_params);

            let base_params = Arc::new(EngineParameters::default());

            let run_step = |dict: &MemoryDictionary,
                            code: &str,
                            params: &Arc<EngineParameters>,
                            ctx: &[LearningToken],
                            user_word: Option<&str>,
                            sink: Option<&dyn ContextScoreSnapshot>,
                            prev: Option<&crate::refresh::RefreshCache>| {
                crate::refresh::refresh(
                    dict,
                    None,
                    None,
                    sink,
                    &CandidateInput {
                        context: ctx,
                        user_context_word: user_word,
                        previous_cache: prev,
                        ..candidate_input(code, params)
                    },
                    None,
                )
                .unwrap()
                .unwrap()
            };

            let assert_parity = |label: &str,
                                 inc: &[(yivacy_types::Candidate, yivacy_types::CandidateMetadata)],
                                 fresh: &[(yivacy_types::Candidate, yivacy_types::CandidateMetadata)]| {
                assert_eq!(inc.len(), fresh.len(), "{label}: candidate count mismatch");
                for (idx, ((ic, im), (fc, fm))) in inc.iter().zip(fresh.iter()).enumerate() {
                    assert_eq!(ic, fc, "{label}: candidate[{idx}] mismatch");
                    assert_eq!(im, fm, "{label}: metadata[{idx}] mismatch");
                }
                let default_inc = inc.iter().find(|(c, _)| !c.is_correction()).map(|(c, _)| (&c.text, c.consumed_code_len, c.score_q16));
                let default_fresh = fresh.iter().find(|(c, _)| !c.is_correction()).map(|(c, _)| (&c.text, c.consumed_code_len, c.score_q16));
                assert_eq!(default_inc, default_fresh, "{label}: default commit mismatch");
            };

            let check_sequence = |name: &str,
                                  dict: &MemoryDictionary,
                                  params: &Arc<EngineParameters>,
                                  sink: Option<&dyn ContextScoreSnapshot>,
                                  steps: &[&str]| {
                let mut prev: Option<crate::refresh::RefreshCache> = None;
                for (step_idx, &code) in steps.iter().enumerate() {
                    let inc = run_step(dict, code, params, &[], None, sink, prev.as_ref());
                    let fresh = run_step(dict, code, params, &[], None, sink, None);
                    assert_parity(&format!("{name}[{step_idx}:{code}]"), &inc.candidates, &fresh.candidates);
                    prev = Some(inc.cache);
                }
            };

            // 1. Long sentence append (crossing len 10, 20, 30), continuous backspace, retype different branch.
            let long = "womenjintianxiawuqutushuguankanshu";
            let mut steps: Vec<String> = (1..=long.len()).map(|i| long[..i].to_owned()).collect();
            for i in (1..long.len()).rev() {
                steps.push(long[..i].to_owned());
            }
            for suffix in ["xuexi", "xuexizhishi", "xuexirust"] {
                let base = "womenjintianxiawuqu";
                for i in 1..=suffix.len() {
                    steps.push(format!("{base}{}", &suffix[..i]));
                }
                for i in (1..suffix.len()).rev() {
                    steps.push(format!("{base}{}", &suffix[..i]));
                }
            }
            // Mid-edits (insert/delete/replace in middle).
            steps.extend([
                "womenjintianxiawuqutushuguankanshu".to_owned(),
                "women'jintianxiawuqutushuguankanshu".to_owned(),
                "womenxianxiawuqutushuguankanshu".to_owned(),
                "womenfanganpinganxuexi".to_owned(),
                "wmjt".to_owned(),
                "wmxa".to_owned(),
                "wmenjintan".to_owned(),
                "womenrustapi".to_owned(),
                "zishifanganxian".to_owned(),
            ]);
            let step_refs: Vec<&str> = steps.iter().map(String::as_str).collect();

            for (name, params) in [
                ("base", &base_params),
                ("corr2", &corr_params),
                ("fuzzy_corr1", &fuzzy_params),
            ] {
                check_sequence(name, &dict_a, params, None, &step_refs);
            }

            // 2. With user learning & multiple history windows.
            for window in [Some(0), Some(1), Some(2), None] {
                let mut ctx = TestUserContext {
                    active: true,
                    history_window: window,
                    learned_words: Some(TestLearnedLayer::new(vec![
                        (
                            vec!["wo".into(), "men".into()],
                            LearnedWord {
                                code: "women".into(),
                                text: "我门".into(),
                                preference_q16: 50_000,
                            },
                        ),
                        (
                            vec!["xi".into(), "an".into()],
                            LearnedWord {
                                code: "xian".into(),
                                text: "西安".into(),
                                preference_q16: 40_000,
                            },
                        ),
                    ])),
                    ..Default::default()
                };
                ctx.bigrams.insert(("我们".into(), "今天".into()), 25_000);
                let sink = TestSnapshot(Arc::new(ctx));
                check_sequence(
                    &format!("learned_w{window:?}"),
                    &dict_a,
                    &corr_params,
                    Some(sink.snapshot()),
                    &[
                        "w",
                        "wo",
                        "wom",
                        "wome",
                        "women",
                        "womenj",
                        "womenji",
                        "womenjin",
                        "womenjintian",
                        "womenjin",
                        "women",
                        "womenx",
                        "womenxian",
                        "womenxian",
                        "women",
                        "womenfangan",
                    ],
                );
            }

            // 3. Explicit invalidation across dictionary, config, and context changes.
            let initial = run_step(&dict_a, "women", &base_params, &[], None, None, None);
            let after_dict = run_step(&dict_b, "women", &base_params, &[], None, None, Some(&initial.cache));
            let fresh_dict = run_step(&dict_b, "women", &base_params, &[], None, None, None);
            assert_parity("dict_change", &after_dict.candidates, &fresh_dict.candidates);

            let after_cfg = run_step(&dict_a, "zishi", &fuzzy_params, &[], None, None, Some(&initial.cache));
            let fresh_cfg = run_step(&dict_a, "zishi", &fuzzy_params, &[], None, None, None);
            assert_parity("config_change", &after_cfg.candidates, &fresh_cfg.candidates);

            let ctx_tok = vec![LearningToken {
                code: "ni".into(),
                text: "你".into(),
                reading: vec!["ni".into()],
            }];
            let after_ctx = run_step(&dict_a, "nihao", &base_params, &ctx_tok, Some("你"), None, Some(&initial.cache));
            let fresh_ctx = run_step(&dict_a, "nihao", &base_params, &ctx_tok, Some("你"), None, None);
            assert_parity("context_change", &after_ctx.candidates, &fresh_ctx.candidates);

            // 4. Verify bounded snapshot history and exact snapshot hit on backspace.
            #[cfg(feature = "benchmark-timings")]
            {
                let mut prev: Option<crate::refresh::RefreshCache> = None;
                let long = "womenjintianxiawuqutushuguankanshu";
                for i in 1..=long.len() {
                    let out = run_step(&dict_a, &long[..i], &base_params, &[], None, None, prev.as_ref());
                    assert!(
                        out.timings.beam.snapshot_count
                            <= crate::defaults::cache_defaults::MAX_PREFIX_SNAPSHOTS as u64,
                        "snapshot count exceeded cap at len {i}"
                    );
                    prev = Some(out.cache);
                }
                let back = run_step(
                    &dict_a,
                    &long[..long.len() - 1],
                    &base_params,
                    &[],
                    None,
                    None,
                    prev.as_ref(),
                );
                assert_eq!(back.timings.beam.exact_snapshot_hit, 1, "expected exact hit on backspace");
                assert_eq!(back.timings.beam.expanded_positions, 0);
            }
        }

        #[test]
        fn octagram_weak_hit_never_scores_below_miss_on_non_ascii_or_ascii_boundary() {
            // raw_score = stored / 10_000 - 12.0; net_q16 = (raw_score + 12.0) * 2560 = stored * 0.256.
            // stored = 60_000 -> net_q16 = 15_360 (weak hit: below non-ASCII gap 28_672 and ASCII gap 24_576).
            // stored = 140_000 -> net_q16 = 35_840 (strong hit: above both gaps).
            let mut weak_cjk = encode_unicode("前");
            weak_cjk.extend_from_slice(&encode_unicode("弱"));
            let mut strong_cjk = encode_unicode("前");
            strong_cjk.extend_from_slice(&encode_unicode("强"));
            let mut weak_ascii = encode_unicode("ab");
            weak_ascii.extend_from_slice(&encode_unicode("弱"));
            let mut strong_ascii = encode_unicode("ab");
            strong_ascii.extend_from_slice(&encode_unicode("强"));
            let fixture = de_octagram_edge_fixture(
                &[
                    ("de", "无", 10_000, &["de"]),
                    ("de", "弱", 10_000, &["de"]),
                    ("de", "强", 10_000, &["de"]),
                ],
                &[
                    (&weak_cjk, 60_000),
                    (&strong_cjk, 140_000),
                    (&weak_ascii, 60_000),
                    (&strong_ascii, 140_000),
                ],
                3,
                3,
            );
            let scoring = BeamScoringContext {
                octagram: Some(&fixture.model),
                initial_context: &[],
                octagram_context: "",
                user_context_word: None,
                user_context: None,
            };
            let env = BeamDecodeEnv {
                dictionary: &fixture.dict,
                settings: &fixture.settings,
                scoring: &scoring,
                cancellation: None,
            };
            let mut arena = PathArena::default();
            for (prior_word, chars) in [("前", ['前', '\0']), ("ab", ['a', 'b'])] {
                let slice_len = if prior_word == "前" { 1 } else { 2 };
                let mut path = test_path(&mut arena, &[prior_word], "", prior_word, 100_000);
                path.edge_count = 1;
                let pctx = path_ctx(&arena, &path, None);
                let prep_ctx = scoring.prepared_octagram_context(1, &chars[..slice_len], None);
                let req = EdgeRankRequest {
                    env,
                    path: &pctx,
                    edge: &fixture.beam_edge,
                    prepared: &fixture.prepared_edge,
                    ends_input: false,
                    prepared_context: prep_ctx.as_ref(),
                };
                let mut pruned_oct = OctagramContextCache::with_default_limit();
                let mut pruned_sc = BeamScoreCache::new(
                &mut pruned_oct,
                env.settings.user_context_weight_percent(),
            );
                let mut pruned_rc = BeamRankCache::default();
                let mut pruned_scratch = RankEdgeScratch::new();
                edge_ranking::rank_edge_entries_with_mode::<true>(
                    &req,
                    &mut pruned_sc,
                    &mut pruned_rc,
                    &mut pruned_scratch,
                )
                .unwrap();

                let mut full_oct = OctagramContextCache::with_default_limit();
                let mut full_sc = BeamScoreCache::new(
                &mut full_oct,
                env.settings.user_context_weight_percent(),
            );
                let mut full_rc = BeamRankCache::default();
                let mut full_scratch = RankEdgeScratch::new();
                edge_ranking::rank_edge_entries_with_mode::<false>(
                    &req,
                    &mut full_sc,
                    &mut full_rc,
                    &mut full_scratch,
                )
                .unwrap();

                let score_of = |scratch: &RankEdgeScratch<'_>, text: &str| {
                    scratch
                        .ranked_entries()
                        .iter()
                        .find(|item| item.entry.text() == text)
                        .unwrap()
                        .scores
                        .0
                };
                let miss = score_of(&pruned_scratch, "无");
                let weak = score_of(&pruned_scratch, "弱");
                let strong = score_of(&pruned_scratch, "强");
                assert_eq!(weak, miss, "prior={prior_word}: weak hit must not fall below miss");
                assert!(strong > weak, "prior={prior_word}: strong hit must beat weak hit");
                assert_eq!(score_of(&full_scratch, "弱"), weak);
                assert_eq!(score_of(&full_scratch, "强"), strong);
            }
        }

        #[test]
        fn user_context_pruning_matches_full_scan_and_prunes_rows() {
            let mut rows: Vec<(&str, String, i32, &[&str])> = Vec::new();
            let de_reading: &[&str] = &["de"];
            for i in 0..32 {
                rows.push(("de", format!("字{i:02}"), 50_000 - i * 1_000, de_reading));
            }
            rows.push(("de", "boost".into(), 10_000, de_reading));
            rows.push(("de", "phr".into(), 5_000, de_reading));
            let row_refs: Vec<_> = rows
                .iter()
                .map(|(code, text, weight, reading)| (*code, text.as_str(), *weight, *reading))
                .collect();

            let mut key_gram = encode_unicode("前");
            key_gram.extend_from_slice(&encode_unicode("字00"));
            let mut rear_key = encode_unicode("字01");
            rear_key.push(b'$');
            let fixture = de_octagram_edge_fixture(
                &row_refs,
                &[(&key_gram, 180_000), (&rear_key, 190_000)],
                6,
                40,
            );
            let mut user = TestUserContext {
                active: true,
                history_window: Some(1),
                ..Default::default()
            };
            user.bigrams.insert(("前".into(), "boost".into()), 90_000);
            user.bigrams.insert(("零".into(), "other".into()), 0);
            user.phrase_bonuses.insert(("de".into(), "phr".into()), 60_000);
            let mut prepared_cache = PreparedEntryCache::default();
            let user_dict_bucket = prepared_cache.get_or_prepare_bucket(
                &fixture.dict,
                &fixture.beam_edge.edge,
                &fixture.settings,
                Some(&fixture.model),
                Some(&user),
            );
            assert_eq!(user_dict_bucket.max_phrase_bonus_q16, 60_000);
            let prepared_edge = super::learned::PreparedBeamEdgeData {
                dictionary_entries: user_dict_bucket,
                learned_metadata: Vec::new(),
            };
            let mut arena = PathArena::default();

            for use_gram in [false, true] {
                let mut settings = BeamModelSettings::for_dictionary(
                    &fixture.dict,
                    crate::defaults::ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
                    if use_gram {
                        crate::defaults::ranking_defaults::OCTAGRAM_BOUNDARY_PENALTY_UNITS
                    } else {
                        crate::defaults::ranking_defaults::BOUNDARY_PENALTY_UNITS
                    },
                );
                settings.max_edge_entries = fixture.settings.max_edge_entries;
                settings.max_octagram_edge_entries = fixture.settings.max_octagram_edge_entries;
                let scoring = BeamScoringContext {
                    octagram: use_gram.then_some(&fixture.model),
                    initial_context: &[],
                    octagram_context: "",
                    user_context_word: None,
                    user_context: Some(&user),
                };
                let env = BeamDecodeEnv {
                    dictionary: &fixture.dict,
                    settings: &settings,
                    scoring: &scoring,
                    cancellation: None,
                };
                let mut total_pruned = 0usize;
                for (last_word, is_correction) in [("无", false), ("前", false), ("前", true)] {
                    let history = HistorySnapshot::new(vec![last_word.to_owned()]);
                    let mut path = test_path(&mut arena, &[last_word], "", last_word, 10_000);
                    path.edge_count = 1;
                    let pctx = path_ctx(&arena, &path, Some(&history));
                    let prep_ctx = scoring.prepared_octagram_context(
                        1,
                        path.octagram_history.as_slice(),
                        None,
                    );
                    let mut corr_edge = fixture.beam_edge.edge.clone();
                    if is_correction {
                        corr_edge.correction_edits = 1;
                    }
                    let beam_edge = super::learned::BeamEdge {
                        edge: corr_edge,
                        learned_bucket: None,
                        length_changing_correction: false,
                    };
                    let req = EdgeRankRequest {
                        env,
                        path: &pctx,
                        edge: &beam_edge,
                        prepared: &prepared_edge,
                        ends_input: is_correction,
                        prepared_context: prep_ctx.as_ref(),
                    };
                    let mut pruned_oct = OctagramContextCache::with_default_limit();
                    let mut pruned_sc = BeamScoreCache::new(
                &mut pruned_oct,
                env.settings.user_context_weight_percent(),
            );
                    let mut pruned_rc = BeamRankCache::default();
                    let mut pruned_scratch = RankEdgeScratch::new();
                    let pruned_status = edge_ranking::rank_edge_entries_with_mode::<true>(
                        &req,
                        &mut pruned_sc,
                        &mut pruned_rc,
                        &mut pruned_scratch,
                    )
                    .unwrap();

                    let mut full_oct = OctagramContextCache::with_default_limit();
                    let mut full_sc = BeamScoreCache::new(
                &mut full_oct,
                env.settings.user_context_weight_percent(),
            );
                    let mut full_rc = BeamRankCache::default();
                    let mut full_scratch = RankEdgeScratch::new();
                    let full_status = edge_ranking::rank_edge_entries_with_mode::<false>(
                        &req,
                        &mut full_sc,
                        &mut full_rc,
                        &mut full_scratch,
                    )
                    .unwrap();

                    let pruned_res: Vec<_> = pruned_scratch
                        .ranked_entries()
                        .iter()
                        .map(|e| (e.entry.text(), e.scores))
                        .collect();
                    let full_res: Vec<_> = full_scratch
                        .ranked_entries()
                        .iter()
                        .map(|e| (e.entry.text(), e.scores))
                        .collect();
                    assert_eq!(
                        pruned_res, full_res,
                        "use_gram={use_gram} last={last_word} corr={is_correction}"
                    );
                    assert_eq!(full_status.pruned_rows, 0);
                    total_pruned += pruned_status.pruned_rows;
                }
                assert!(
                    total_pruned > 0,
                    "expected user_context pruning to skip rows when use_gram={use_gram}"
                );
            }

            // End-to-end beam_candidates_with_analysis vs beam_candidates_full_scan with user_context.
            let mut e2e_rows: Vec<(&str, String, i32, &[&str])> = Vec::new();
            for (code, base, reading) in [
                ("wo", "我", &["wo"][..]),
                ("men", "们", &["men"][..]),
                ("de", "的", &["de"][..]),
                ("shi", "是", &["shi"][..]),
            ] {
                for i in 0..22 {
                    let text = if i == 0 {
                        base.to_owned()
                    } else {
                        format!("{base}{i:02}")
                    };
                    e2e_rows.push((code, text, 50_000 - i * 1_000, reading));
                }
            }
            e2e_rows.push(("women", "我们".into(), 90_000, &["wo", "men"]));
            e2e_rows.push(("de", "低频".into(), 5_000, &["de"]));
            e2e_rows.push(("shi", "偏词".into(), 6_000, &["shi"]));
            let e2e_refs: Vec<_> = e2e_rows
                .iter()
                .map(|(code, text, weight, reading)| (*code, text.as_str(), *weight, *reading))
                .collect();
            let e2e_dict = make_dict(&e2e_refs);
            let mut e2e_gram = encode_unicode("我们");
            e2e_gram.extend_from_slice(&encode_unicode("的"));
            let mut e2e_rear = encode_unicode("是");
            e2e_rear.push(b'$');
            let e2e_model = OctagramModel::from_bytes(build_gram_bytes(&[
                (&e2e_gram, 180_000),
                (&e2e_rear, 160_000),
            ]))
            .unwrap();
            let mut e2e_user = TestUserContext {
                active: true,
                history_window: Some(1),
                ..Default::default()
            };
            e2e_user.bigrams.insert(("我们".into(), "低频".into()), 85_000);
            e2e_user.phrase_bonuses.insert(("shi".into(), "偏词".into()), 70_000);
            let analysis = SegmentationAnalysis::new(&e2e_dict, "womendeshi", 1);
            let search = BeamSearchSettings::new(8, 8);
            for octagram in [None, Some(&e2e_model)] {
                let settings = BeamModelSettings::for_dictionary(
                    &e2e_dict,
                    crate::defaults::ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
                    if octagram.is_some() {
                        crate::defaults::ranking_defaults::OCTAGRAM_BOUNDARY_PENALTY_UNITS
                    } else {
                        crate::defaults::ranking_defaults::BOUNDARY_PENALTY_UNITS
                    },
                );
                let pruned = beam_candidates_with_analysis(
                    &e2e_dict,
                    &analysis,
                    search,
                    &settings,
                    octagram,
                    &[],
                    Some(&e2e_user),
                    None,
                )
                .unwrap();
                let full = beam_candidates_full_scan(
                    &e2e_dict,
                    &analysis,
                    search,
                    &settings,
                    octagram,
                    &[],
                    Some(&e2e_user),
                    None,
                )
                .unwrap();
                assert_eq!(
                    pruned,
                    full,
                    "e2e user_context beam decode mismatch has_gram={}",
                    octagram.is_some()
                );
            }
        }

        #[test]
        fn prune_paths_keeps_distinct_five_char_histories_for_two_plus_two_words() {
            let mut arena = PathArena::default();
            // 2+2 = 4 chars < 5: different 5th-from-end chars must NOT collide under recombination.
            let p_a = test_path(&mut arena, &["甲", "我们", "今天"], "我们", "今天", 1_000);
            let p_b = test_path(&mut arena, &["乙", "我们", "今天"], "我们", "今天", 999);
            let mut paths = vec![p_a, p_b];
            let mut scratch = PruneScratch::default();
            scratch.octagram_history_diversity = true;
            prune_paths(
                &mut arena,
                &mut paths,
                8,
                2,
                BeamPathReserve::None,
                true,
                &mut scratch,
            );
            assert_eq!(paths.len(), 2, "2+2 words with distinct 5-char histories must stay distinct");

            // 3+2 = 5 chars: identical trailing two words determine the full 5-char history and recombine.
            let q_a = test_path(&mut arena, &["甲", "图书馆", "今天"], "图书馆", "今天", 1_000);
            let q_b = test_path(&mut arena, &["乙", "图书馆", "今天"], "图书馆", "今天", 999);
            let mut q_paths = vec![q_a, q_b];
            prune_paths(
                &mut arena,
                &mut q_paths,
                8,
                2,
                BeamPathReserve::None,
                true,
                &mut scratch,
            );
            assert_eq!(q_paths.len(), 1, "3+2 words share the full 5-char history and must recombine");
        }

        #[test]
        fn negative_phrase_bounds_preserved_and_entry_upper_bound_dominates_weak_hit() {
            let mut rows: Vec<(&str, String, i32, &[&str])> = Vec::new();
            let de_reading: &[&str] = &["de"];
            for i in 0..20 {
                rows.push(("de", format!("字{i:02}"), 50_000 - i * 1_000, de_reading));
            }
            rows.push(("de", "neg".into(), 49_500, de_reading));
            let row_refs: Vec<_> = rows
                .iter()
                .map(|(code, text, weight, reading)| (*code, text.as_str(), *weight, *reading))
                .collect();
            let mut unused_gram = encode_unicode("闲");
            unused_gram.extend_from_slice(&encode_unicode("词"));
            let fixture = de_octagram_edge_fixture(&row_refs, &[(&unused_gram, 100_000)], 6, 40);
            let mut user = TestUserContext {
                active: true,
                history_window: Some(1),
                ..Default::default()
            };
            user.phrase_bonuses.insert(("de".into(), "neg".into()), -5_000);
            assert_eq!(user.code_phrase_bonus_bounds_q16("de"), Some((-5_000, 0)));

            let settings = BeamModelSettings::for_dictionary(
                &fixture.dict,
                crate::defaults::ranking_defaults::USER_CONTEXT_WEIGHT_PERCENT,
                crate::defaults::ranking_defaults::BOUNDARY_PENALTY_UNITS,
            );
            let mut prepared_cache = PreparedEntryCache::default();
            let user_dict_bucket = prepared_cache.get_or_prepare_bucket(
                &fixture.dict,
                &fixture.beam_edge.edge,
                &settings,
                None,
                Some(&user),
            );
            let neg_row = user_dict_bucket
                .entries
                .iter()
                .find(|entry| {
                    fixture
                        .dict
                        .entry_view(user_dict_bucket.key_id, entry.row_id)
                        .text()
                        == "neg"
                })
                .expect("negative phrase row must be present");
            assert_eq!(
                neg_row.metadata.phrase_bonus_q16(),
                -5_000,
                "negative phrase bonus must not be overwritten with zero"
            );

            let prepared_edge = super::learned::PreparedBeamEdgeData {
                dictionary_entries: user_dict_bucket,
                learned_metadata: Vec::new(),
            };
            let scoring = BeamScoringContext {
                octagram: None,
                initial_context: &[],
                octagram_context: "",
                user_context_word: None,
                user_context: Some(&user),
            };
            let env = BeamDecodeEnv {
                dictionary: &fixture.dict,
                settings: &settings,
                scoring: &scoring,
                cancellation: None,
            };
            let mut arena = PathArena::default();
            let history = HistorySnapshot::new(vec!["无".to_owned()]);
            let mut path = test_path(&mut arena, &["无"], "", "无", 10_000);
            path.edge_count = 1;
            let pctx = path_ctx(&arena, &path, Some(&history));
            let req = EdgeRankRequest {
                env,
                path: &pctx,
                edge: &fixture.beam_edge,
                prepared: &prepared_edge,
                ends_input: false,
                prepared_context: None,
            };
            let mut pruned_oct = OctagramContextCache::with_default_limit();
            let mut pruned_sc = BeamScoreCache::new(
                &mut pruned_oct,
                env.settings.user_context_weight_percent(),
            );
            let mut pruned_rc = BeamRankCache::default();
            let mut pruned_scratch = RankEdgeScratch::new();
            edge_ranking::rank_edge_entries_with_mode::<true>(
                &req,
                &mut pruned_sc,
                &mut pruned_rc,
                &mut pruned_scratch,
            )
            .unwrap();

            let mut full_oct = OctagramContextCache::with_default_limit();
            let mut full_sc = BeamScoreCache::new(
                &mut full_oct,
                env.settings.user_context_weight_percent(),
            );
            let mut full_rc = BeamRankCache::default();
            let mut full_scratch = RankEdgeScratch::new();
            edge_ranking::rank_edge_entries_with_mode::<false>(
                &req,
                &mut full_sc,
                &mut full_rc,
                &mut full_scratch,
            )
            .unwrap();
            let pruned_res: Vec<_> = pruned_scratch
                .ranked_entries()
                .iter()
                .map(|e| (e.entry.text(), e.scores))
                .collect();
            let full_res: Vec<_> = full_scratch
                .ranked_entries()
                .iter()
                .map(|e| (e.entry.text(), e.scores))
                .collect();
            assert_eq!(pruned_res, full_res);
            let neg_score = pruned_res
                .iter()
                .find(|(text, _)| *text == "neg")
                .expect("neg stays in top candidates")
                .1
                .0;
            let top_score = pruned_res[0].1.0;
            assert!(
                neg_score < top_score,
                "negative phrase bonus must reduce neg score below top entry ({neg_score} vs {top_score})"
            );

            // When bonus_q16 > miss_boundary, weak hit relief still cannot exceed entry_upper_bound.
            let upper = edge_ranking::entry_upper_bound(0, 20_000, 5_000, 0, true, 50_000, 10_000);
            let raw_boundary = 50_000i32.min(10_000 + 5_000);
            let relief = 20_000i32.min(raw_boundary);
            let actual_delta = i64::from(5_000 - (raw_boundary - relief));
            assert_eq!(actual_delta, 5_000);
            assert!(
                upper >= actual_delta,
                "entry_upper_bound={upper} must dominate weak-hit actual_delta={actual_delta}"
            );
        }
    };
}
