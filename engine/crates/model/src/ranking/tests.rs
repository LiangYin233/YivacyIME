macro_rules! yivacy_tests {
    (ranking) => {
        use super::merge::{gather_entries, rank_final_candidates};
        use super::policy::{is_exact_ascii_word, promote_exact_ascii_words_by, CandidateRole};
        use super::*;
        use crate::analysis::SegmentationAnalysis;
        use crate::entry::candidate_order;
        use crate::scoring::resolve_initial_octagram_words;
        use crate::tests::{build_gram_bytes, make_dict, refresh_with, tok};
        use yivacy_lm::{encode_unicode, OctagramModel};

        #[cfg(feature = "evaluation-diagnostics")]
        #[test]
        fn diagnostics_locate_a_blocked_match_between_merge_and_quota() {
            use yivacy_lm::diagnostics;
            use yivacy_rules::CandidateOverrideKind;

            let dict = make_dict(&[("ni", "你", 900, &["ni"]), ("ni", "泥", 300, &["ni"])]);
            let mut user = crate::tests::TestUserContext {
                active: true,
                ..Default::default()
            };
            user.overrides.insert(
                ("ni".into(), "你".into()),
                CandidateOverrideKind::Blocked,
            );
            diagnostics::enable(true);
            diagnostics::begin("blocked", "ni", "你");
            let output = refresh_with(&dict, None, None, Some(&user), "ni", &Default::default());
            let candidates: Vec<_> = output.candidates.into_iter().map(|(c, _)| c).collect();
            let trace = diagnostics::snapshot(&candidates).unwrap();
            diagnostics::enable(false);

            assert_eq!(trace["post_merge"], true);
            assert_eq!(trace["post_filter"], false);
            assert_eq!(trace["drop_reason"], "blocked_override");
            assert_eq!(trace["post_quota_count"], trace["arranged_count"]);
            assert_eq!(trace["post_trim_count"], candidates.len());
            assert!(candidates.iter().all(|c| c.text != "你"));
        }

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
                let tokens = [tok("de", "得", &[reading])];
                candidate_has_learning_preference(&candidate, Some(&tokens), Some(&model))
            };
            assert!(!preferred("dei"));
            assert!(preferred("de"));
        }

        #[test]
        fn full_spelling_precedes_a_higher_scored_abbreviation() {
            let dict = make_dict(&[
                ("huichao", "回潮", 100, &["hui", "chao"]),
                ("huichihao", "会吃好", 90_000, &["hui", "chi", "hao"]),
            ]);
            let ranked = refresh_with(&dict, None, None, None, "huichao", &Default::default());
            assert_eq!(ranked.candidates[0].0.text, "回潮");
            assert!(ranked.candidates.iter().any(|entry| {
                entry.0.text == "会吃好" && entry.0.is_abbreviation()
            }));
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

            promote_exact_ascii_words_by(&mut arranged, 5, 2, |candidate, role| {
                is_exact_ascii_word(candidate, role, 4)
            });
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
            promote_exact_ascii_words_by(&mut single_syl, 5, 1, |candidate, role| {
                is_exact_ascii_word(candidate, role, 2)
            });
            let single_front: Vec<_> = single_syl[..5]
                .iter()
                .map(|(c, _)| c.text.as_str())
                .collect();
            assert_eq!(single_front, vec!["字0", "字1", "字2", "字3", "AI"]);
        }

        #[test]
        fn rank_final_candidates_dedups_limits_corrections_and_gates_weak_ones() {
            let candidate = |text: &str,
                             code: &str,
                             consumed_code_len: u16,
                             score_q16: i32,
                             attributes: Vec<CandidateAttribute>,
                             source: CandidateSource| Candidate {
                id: 0,
                text: text.into(),
                consumed_code_len,
                code: code.into(),
                source,
                score_q16,
                attributes,
                annotation: None,
            };
            let dict_candidate = |text: &str,
                                  code: &str,
                                  span: u16,
                                  score_q16: i32,
                                  attributes: Vec<CandidateAttribute>| {
                candidate(
                    text,
                    code,
                    span,
                    score_q16,
                    attributes,
                    CandidateSource::Dictionary,
                )
            };
            let correction = || vec![CandidateAttribute::Correction];
            let mut candidates = vec![
                dict_candidate("你好", "nihao", 5, 500, vec![]),
                candidate(
                    "你好",
                    "nihao",
                    5,
                    900,
                    vec![CandidateAttribute::User],
                    CandidateSource::Generated,
                ),
                dict_candidate("泥好", "njhao", 5, 850, correction()),
                dict_candidate("尼好", "njhao", 5, 820, correction()),
                dict_candidate("倪好", "njhao", 5, 790, correction()),
                dict_candidate("呢好", "njhao", 5, 760, correction()),
                dict_candidate("腻好", "njhao", 5, 750, correction()),
                dict_candidate("拟好", "nihao", 5, 700, vec![]),
            ];
            candidates.extend((0..20).map(|index| {
                dict_candidate(
                    &format!("补{index}好"),
                    "njhao",
                    5,
                    800 - index,
                    correction(),
                )
            }));
            for (text, score_q16) in [("泥", 870), ("倪", 730)] {
                candidates.push(dict_candidate(text, "njhao", 5, score_q16, correction()));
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
                crate::defaults::decoder_defaults::MAX_CORRECTION_CANDIDATES
            );
            assert!(ranked.iter().any(|c| c.text == "泥好"));
            assert!(!ranked.iter().any(|c| c.text == "腻好"));
            assert!(ranked.iter().any(|c| c.text == "泥"));
            assert!(ranked.iter().any(|c| c.text == "倪"));
            assert!(candidate_order(&ranked[0], &ranked[1]).is_le());

            // An exact full-spelling candidate gates weak corrections below its score even when
            // the correction's raw score is higher; typo-only queries keep the correction first.
            let ranked_exact = rank_final_candidates(
                vec![
                    dict_candidate("平替", "pingti", 6, -105_000, vec![]),
                    dict_candidate("平日", "pingri", 6, -90_000, correction()),
                ],
                "pingti",
            );
            assert_eq!(ranked_exact[0].text, "平替");
            assert_eq!(ranked_exact[1].text, "平日");
            assert!(ranked_exact[1].score_q16 < ranked_exact[0].score_q16);

            let ranked_typo = rank_final_candidates(
                vec![
                    dict_candidate("明天", "mingtian", 8, -50_000, correction()),
                    dict_candidate(
                        "米天",
                        "migntian",
                        8,
                        -120_000,
                        vec![CandidateAttribute::Abbreviation],
                    ),
                ],
                "migntian",
            );
            assert_eq!(ranked_typo[0].text, "明天");
            assert_eq!(ranked_typo[0].score_q16, -50_000);

            // The ordinary_best normalization maps a separated exact candidate's code back to
            // the input code so it gates weak corrections too.
            let ranked_separated = rank_final_candidates(
                vec![
                    dict_candidate("西安", "xian", 5, 100_000, vec![]),
                    dict_candidate("希安", "xi'an", 5, 200, vec![]),
                    dict_candidate("西安错", "xi'na", 5, 400, correction()),
                ],
                "xi'an",
            );
            let xian = ranked_separated
                .iter()
                .find(|c| c.text == "西安")
                .unwrap();
            assert_eq!(xian.code, "xi'an");
            assert!(
                !ranked_separated.iter().any(|c| c.text == "西安错"),
                "exact single-token candidate must participate in ordinary_best and gate weak correction: {ranked_separated:?}"
            );
        }

        #[test]
        fn ranker_prefix_bounds_and_root_context_track_initial_octagram_context() {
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
                Query::new("re"),
            );
            let bounds = ranker
                .prefix_score_bounds("re")
                .expect("initial Octagram context must keep prefix_score_bounds active");
            assert!(bounds.context_adjustment_upper_q16 > 0);

            // The trailing Octagram context word comes from the composition, the preceding
            // one from the last committed token; history carries committed text only.
            let dict = make_dict(&[("chi", "吃", 5_000, &["chi"])]);
            let analysis = SegmentationAnalysis::new(&dict, "ch", 0);
            let model_settings = BeamModelSettings::for_dictionary(&dict, 100, 32);
            let committed = [tok("chi", "吃", &["chi"])];
            let scoring = BeamScoringContext {
                octagram: None,
                initial_context: &committed,
                octagram_context: "喜欢",
                user_context_word: None,
                user_context: None,
            };
            let ranker =
                CandidateRanker::new(&dict, &analysis, &model_settings, scoring, None, Query::new("ch"));

            let (previous, last) = resolve_initial_octagram_words(
                ranker.scoring.initial_context,
                ranker.scoring.octagram_context,
            );
            assert_eq!(previous, "喜欢");
            assert_eq!(last, "吃");
            assert!(ranker.root_history.is_none());

            let user = crate::tests::TestUserContext::default();
            let scoring_with_user = BeamScoringContext {
                user_context: Some(&user),
                ..scoring
            };
            let ranker_with_user = CandidateRanker::new(
                &dict,
                &analysis,
                &model_settings,
                scoring_with_user,
                None,
                Query::new("ch"),
            );
            assert_eq!(
                ranker_with_user.root_history.as_ref().unwrap().tokens,
                ["吃".to_owned()].into()
            );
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
                refresh_with(&dict, None, None, None, code, &Default::default())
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
        fn zero_interleaving_keeps_exact_candidates_first() {
            let exact = display::SINGLE_SYLLABLE_LEADING_EXACT + 1;
            let mut word = merge_candidate("生活", "sh", 100);
            word.attributes.push(CandidateAttribute::Abbreviation);
            let entries = [RankedEntry::recalled(word, None, CandidateMatchKind::Abbreviation)];
            let mut tagged = vec![(0, CandidateRole::SingleChar); exact];
            tagged.push((0, CandidateRole::ExactWord));
            let original = tagged.clone();
            policy::interleave_abbreviations(&mut tagged, &entries, exact, 0);
            assert_eq!(tagged, original);
            policy::interleave_abbreviations(&mut tagged, &entries, exact, 1);
            assert_eq!(tagged[exact - 1].1, CandidateRole::ExactWord);
        }

        #[test]
        fn merge_preserves_winner_fields_and_only_backfills_matching_reading() {
            let merge = |regular: Vec<RankedEntry>, code: &str, dict: Option<&MemoryDictionary>| {
                let (entries, heads) =
                    merge_regular_and_corrections_indexed(regular, &Query::new(code), 0, None, dict);
                gather_entries(entries, heads)
            };
            for (code, consumed, expected) in [
                ("jvzi", 5, "jv'zi"), ("ju'zi", 5, "jv'zi"), ("juzi", 5, "jv'zi"), ("juzi", 4, "juzi"),
            ] {
                let mut candidate = merge_candidate("橘子", code, 100);
                candidate.consumed_code_len = consumed;
                let entry = RankedEntry::recalled(candidate, None, CandidateMatchKind::FullSpelling);
                assert_eq!(merge(vec![entry], "jv'zi", None)[0].candidate.code, expected);
            }
            let mut incumbent = RankedEntry::recalled(
                merge_candidate("甲乙", "jia", 500),
                Some(7),
                CandidateMatchKind::FullSpelling,
            );
            incumbent.token_path = vec![tok("jia", "甲乙", &["jia"])];
            incumbent.is_prefix_completion = true;
            let incoming = RankedEntry::decoded(
                merge_candidate("甲乙", "yi", 100),
                CandidateMatchKind::Abbreviation,
                vec![tok("yi", "甲乙", &["yi"])],
                true,
                true,
            );
            let merged = merge(vec![incoming.clone(), incumbent.clone()], "jia", None);
            assert_eq!(merged.len(), 1);
            let entry = &merged[0];
            assert_eq!(entry.candidate.score_q16, 500);
            assert_eq!(entry.key_id, Some(7));
            assert_eq!(entry.match_kind, CandidateMatchKind::FullSpelling);
            assert_eq!(entry.token_path[0].code, "jia");
            assert!(!entry.uses_penalized_embedded_literal);
            assert!(!entry.has_reservable_embedded_ascii);
            assert!(entry.is_prefix_completion);

            let better_incoming = RankedEntry::decoded(
                merge_candidate("甲乙", "yi", 900),
                CandidateMatchKind::Abbreviation,
                vec![tok("yi", "甲乙", &["yi"])],
                true,
                true,
            );
            let merged = merge(vec![incumbent, better_incoming], "jia", None);
            assert_eq!(merged.len(), 1);
            let entry = &merged[0];
            assert_eq!(entry.candidate.score_q16, 900);
            assert_eq!(entry.key_id, None);
            assert_eq!(entry.match_kind, CandidateMatchKind::Abbreviation);
            assert_eq!(entry.token_path[0].code, "yi");
            assert!(entry.uses_penalized_embedded_literal);
            assert!(entry.has_reservable_embedded_ascii);
            assert!(entry.is_prefix_completion);

            // A pathless winner only backfills a reading that matches the dictionary key.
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
                    tok("fupin", "幅频", &["fu", "pin"]),
                    tok("xiangying", "响应", &["xiang", "ying"]),
                ],
                true,
                true,
            );
            let merged = merge(vec![matching, winner.clone()], "fupinxiangying", Some(&dict));
            assert_eq!(merged.len(), 1);
            let entry = &merged[0];
            assert_eq!(entry.candidate.score_q16, 500);
            assert_eq!(entry.match_kind, CandidateMatchKind::FullSpelling);
            assert_eq!(entry.key_id, Some(key_id));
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
                    tok("fupin", "幅频", &["fu", "pin"]),
                    tok("xiangying", "响应", &["xiang", "yin"]),
                ],
                true,
                true,
            );
            let merged = merge(vec![mismatched, winner], "fupinxiangying", Some(&dict));
            assert_eq!(merged.len(), 1);
            assert!(merged[0].token_path.is_empty());
        }

        #[test]
        fn display_spans_preserve_valid_split_and_longer_ordinary_rows() {
            let dict = make_dict(&[
                ("banbenhao", "版本号", 10_000, &["ban", "ben", "hao"] as &[&str]),
                ("wushu", "无数", 10_000, &["wu", "shu"]),
                ("huodong", "活动", 10_000, &["huo", "dong"]),
                ("o", "哦", 500, &["o"]),
                ("dong", "东", 500, &["dong"]),
                ("shuo", "说", 5_000, &["shuo"]),
                ("wo", "我", 5_000, &["wo"]),
            ]);
            let spans = |code, text| {
                refresh_with(&dict, None, None, None, code, &Default::default()).candidates.into_iter()
                    .filter_map(|(c, _)| (c.text == text).then_some(c.consumed_code_len))
                    .collect::<Vec<_>>()
            };
            assert_eq!(spans("bbhao", "版本号"), [5]);
            assert_eq!(spans("wshuodong", "无数"), [2]);
            assert_eq!(spans("ws'huodong", "无数"), [3]);

            use super::finalize::display_span_winners;
            let analysis = SegmentationAnalysis::new(&dict, "wshuodong", 0);
            let mut short = merge_candidate("无数", "wushu", 100);
            short.consumed_code_len = 2;
            let mut long = merge_candidate("无数", "wushu", 200);
            long.consumed_code_len = 4;
            let mut full = merge_candidate("无数", "wushu", 0);
            full.consumed_code_len = 9;
            let winners = |rows: &[Candidate]| {
                display_span_winners(rows.iter(), &analysis, &dict).collect::<Vec<_>>()
            };
            assert_eq!(winners(&[short.clone(), full.clone()]), [false, true]);
            full.attributes.push(CandidateAttribute::Correction);
            assert_eq!(winners(&[full.clone(), long, short.clone()]), [false, false, true]);
            full.score_q16 = 300;
            assert_eq!(winners(&[short, full]), [false, true]);

            let analysis = SegmentationAnalysis::new(&dict, "shur", 0);
            let rows = [1, 3, 2].map(|span| Candidate {
                consumed_code_len: span,
                ..merge_candidate("书", "shu", 100)
            });
            assert_eq!(
                display_span_winners(rows.iter(), &analysis, &dict).collect::<Vec<_>>(),
                [false, true, false]
            );

            // Pinned partial priority rules: ordinary full > pinned partial > unpinned partial / full correction.
            let dict = make_dict(&[
                ("cha", "差", 5_000, &["cha"] as &[&str]),
                ("chai", "差", 5_000, &["chai"]),
                ("shi", "是", 5_000, &["shi"]),
            ]);
            let analysis = SegmentationAnalysis::new(&dict, "chaishi", 0);
            let mut cha_pinned = merge_candidate("差", "cha", 100);
            cha_pinned.consumed_code_len = 3;
            cha_pinned.attributes.push(CandidateAttribute::Pinned);
            let mut chai_unpinned = merge_candidate("差", "chai", 500);
            chai_unpinned.consumed_code_len = 4;
            assert_eq!(
                display_span_winners(
                    [chai_unpinned.clone(), cha_pinned.clone()].iter(),
                    &analysis,
                    &dict,
                )
                .collect::<Vec<_>>(),
                [false, true]
            );

            let mut full_correction = merge_candidate("差", "chaishi", 999);
            full_correction.consumed_code_len = 7;
            full_correction.attributes.push(CandidateAttribute::Correction);
            assert_eq!(
                display_span_winners(
                    [full_correction, chai_unpinned.clone(), cha_pinned.clone()].iter(),
                    &analysis,
                    &dict,
                )
                .collect::<Vec<_>>(),
                [false, false, true]
            );

            let mut chai_pinned = chai_unpinned.clone();
            chai_pinned.attributes.push(CandidateAttribute::Pinned);
            assert_eq!(
                display_span_winners(
                    [cha_pinned.clone(), chai_pinned].iter(),
                    &analysis,
                    &dict,
                )
                .collect::<Vec<_>>(),
                [false, true]
            );

            // Same-span collision (e.g. after OpenCC projection) keeps the pinned entry.
            let mut same_span_unpinned = merge_candidate("差", "chai", 900);
            same_span_unpinned.consumed_code_len = 3;
            assert_eq!(
                display_span_winners(
                    [same_span_unpinned, cha_pinned.clone()].iter(),
                    &analysis,
                    &dict,
                )
                .collect::<Vec<_>>(),
                [false, true]
            );

            // Ordinary full match beats a pinned partial.
            let chai_analysis = SegmentationAnalysis::new(&dict, "chai", 0);
            assert_eq!(
                display_span_winners([cha_pinned, chai_unpinned].iter(), &chai_analysis, &dict)
                    .collect::<Vec<_>>(),
                [false, true]
            );
        }

        #[test]
        fn short_sentence_quota_reserves_last_slot_for_alternate_shape() {
            let dict = make_dict(&[
                ("qing", "请", 2_000, &["qing"] as &[&str]),
                ("qingyue", "清乐", 500, &["qing", "yue"]),
                ("qingyue", "清月", 490, &["qing", "yue"]),
                ("qingyue", "清越", 480, &["qing", "yue"]),
                ("zai", "在", 5_000, &["zai"]),
                ("zai", "再", 4_900, &["zai"]),
                ("yuezai", "约在", 520, &["yue", "zai"]),
            ]);
            let texts: Vec<String> = refresh_with(
                &dict,
                None,
                None,
                None,
                "qingyuezai",
                &Default::default(),
            )
            .candidates
            .into_iter()
            .filter(|(c, _)| c.consumed_code_len == 10)
            .map(|(c, _)| c.text)
            .collect();
            assert_eq!(texts, ["清乐在", "清乐再", "清月在", "清月再", "请约在"]);
        }

        #[test]
        fn indexed_merge_and_policy_preserve_ties_distinct_spans_stems_and_mixed_dedup() {
            // Same text with different consumed_code_len both survive and break ties by shorter span.
            let mut short_span = merge_candidate("同文", "ni", 500);
            short_span.consumed_code_len = 2;
            let mut long_span = merge_candidate("同文", "ni", 500);
            long_span.consumed_code_len = 4;
            let mut dup_long_gram = merge_candidate("同文", "ni", 400);
            dup_long_gram.consumed_code_len = 4;
            dup_long_gram.attributes = vec![CandidateAttribute::Gram];
            let mut dup_long_ann = merge_candidate("同文", "ni", 500);
            dup_long_ann.consumed_code_len = 4;
            dup_long_ann.annotation = Some("注".to_owned());

            let (merged_entries, merged_heads) = merge_regular_and_corrections_indexed(
                vec![
                    RankedEntry::recalled(long_span, Some(1), CandidateMatchKind::FullSpelling),
                    RankedEntry::recalled(short_span, Some(2), CandidateMatchKind::FullSpelling),
                    RankedEntry::recalled(dup_long_gram, Some(3), CandidateMatchKind::Abbreviation),
                    RankedEntry::recalled(dup_long_ann, Some(4), CandidateMatchKind::FullSpelling),
                ],
                &Query::new("niha"),
                0,
                None,
                None,
            );
            let merged = gather_entries(merged_entries, merged_heads);
            assert_eq!(merged.len(), 2);
            assert_eq!(merged[0].candidate.consumed_code_len, 2);
            assert_eq!(merged[1].candidate.consumed_code_len, 4);
            assert_eq!(merged[1].candidate.annotation.as_deref(), Some("注"));
            assert!(!merged[1].candidate.has_attribute(CandidateAttribute::Gram));

            // Equal-score abbreviation overwrites candidate.code; lookup code stays recoverable from key_id.
            let abbr_entry = RankedEntry::recalled(
                Candidate {
                    id: 0,
                    text: "你好".to_owned(),
                    consumed_code_len: 2,
                    code: "nihao".to_owned(),
                    source: CandidateSource::Dictionary,
                    score_q16: 300,
                    attributes: vec![CandidateAttribute::Abbreviation],
                    annotation: None,
                },
                Some(9),
                CandidateMatchKind::Abbreviation,
            );
            let (abbr_entries, abbr_heads) = merge_regular_and_corrections_indexed(
                vec![abbr_entry],
                &Query::new("nh"),
                0,
                None,
                None,
            );
            let abbr_merged = gather_entries(abbr_entries, abbr_heads);
            assert_eq!(abbr_merged[0].candidate.code, "nh");
            assert_eq!(abbr_merged[0].key_id, Some(9));

            // Long-sentence stem dedup keeps at most MAX_SENTENCES_PER_STEM and mixed dedup caps case/tail variants.
            let dict = make_dict(&[
                ("ni", "你", 5_000, &["ni"]),
                ("hao", "好", 5_000, &["hao"]),
            ]);
            let analysis = SegmentationAnalysis::new(&dict, "nihaoapp", 0);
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
                Query::new("nihaoapp"),
            );
            let make_sentence = |text: &str, score_q16: i32| {
                RankedEntry::decoded(
                    Candidate {
                        id: 0,
                        text: text.to_owned(),
                        consumed_code_len: 8,
                        code: "nihaoapp".to_owned(),
                        source: CandidateSource::Dictionary,
                        score_q16,
                        attributes: Vec::new(),
                        annotation: None,
                    },
                    CandidateMatchKind::FullSpelling,
                    vec![tok("ni", "你", &["ni"]), tok("haoapp", "好", &["hao", "app"])],
                    false,
                    false,
                )
            };
            let quota_inputs = vec![
                make_sentence("你好APP", 1000),
                make_sentence("你好App", 999),
                make_sentence("你好app", 998),
                make_sentence("我们出发吧", 900),
                make_sentence("我们出发啦", 899),
                make_sentence("我们出发呢", 898),
            ];
            let heads: Vec<u32> = (0..quota_inputs.len() as u32).collect();
            let (tagged, _) = ranker.apply_bucket_quotas_indexed(&quota_inputs, &heads, None, false);
            let roles: Vec<CandidateRole> = tagged.iter().map(|&(_, role)| role).collect();
            let retained = gather_entries(quota_inputs, tagged.into_iter().map(|(idx, _)| idx));
            let texts: Vec<&str> = retained
                .iter()
                .map(|entry| entry.candidate.text.as_str())
                .collect();
            assert_eq!(texts, ["你好APP", "你好App", "我们出发吧", "我们出发啦"]);
            assert!(roles.iter().all(|&role| role == CandidateRole::ComposedSentence));

            // Tail-less mixed-case variants still cap at MAX_MIXED_CASE_VARIANTS without cloning folded on None tail.
            let tailless = vec![
                make_sentence("你好APP尾", 997),
                make_sentence("你好app尾", 996),
                make_sentence("你好App尾", 995),
            ];
            let (tagged, _) =
                ranker.apply_bucket_quotas_indexed(&tailless, &[0, 1, 2], None, false);
            let retained = gather_entries(tailless, tagged.into_iter().map(|(idx, _)| idx));
            assert!(
                retained
                    .iter()
                    .map(|entry| entry.candidate.text.as_str())
                    .eq(["你好APP尾", "你好app尾"])
            );

            // Distinct mixed stems sharing an ASCII tail cap at MAX_MIXED_TAIL_STEM_VARIANTS
            // and enforce MIXED_TAIL_HOMOPHONE_MARGIN_Q16.
            let mixed_tails = vec![
                make_sentence("打开App", 1000),
                make_sentence("打卡App", 999),
                make_sentence("打咖App", 998),
                make_sentence("打开Api", 1000),
                make_sentence("低分Api", 1000 - 30_000),
            ];
            let (tagged, _) =
                ranker.apply_bucket_quotas_indexed(&mixed_tails, &[0, 1, 2, 3, 4], None, false);
            let retained = gather_entries(mixed_tails, tagged.into_iter().map(|(idx, _)| idx));
            let texts: Vec<&str> = retained
                .iter()
                .map(|entry| entry.candidate.text.as_str())
                .collect();
            assert_eq!(texts, ["打开App", "打卡App", "打开Api"]);
        }

        #[cfg(feature = "evaluation-diagnostics")]
        #[test]
        fn diagnostics_record_shape_reserve_drop_and_actual_arrange_rule() {
            let dict = make_dict(&[
                ("qing", "请", 2_000, &["qing"]),
                ("yue", "约", 2_000, &["yue"]),
                ("zai", "在", 2_000, &["zai"]),
            ]);
            let model_settings = BeamModelSettings::for_dictionary(&dict, 100, 32);
            let scoring = BeamScoringContext {
                octagram: None,
                initial_context: &[],
                octagram_context: "",
                user_context_word: None,
                user_context: None,
            };

            // Deferred sentence replaced by an alternate shape records drop_reason = "shape_reserve".
            let analysis = SegmentationAnalysis::new(&dict, "qingyuezai", 0);
            let ranker = CandidateRanker::new(
                &dict,
                &analysis,
                &model_settings,
                scoring,
                None,
                Query::new("qingyuezai"),
            );
            let make_sent = |text: &str, path: Vec<yivacy_types::LearningToken>, score: i32| {
                RankedEntry::decoded(
                    Candidate {
                        id: 0,
                        text: text.into(),
                        consumed_code_len: 10,
                        code: "qingyuezai".into(),
                        source: CandidateSource::Dictionary,
                        score_q16: score,
                        attributes: Vec::new(),
                        annotation: None,
                    },
                    CandidateMatchKind::FullSpelling,
                    path,
                    false,
                    false,
                )
            };
            let shape_2_1 = || {
                vec![
                    tok("qingyue", "清乐", &["qing", "yue"]),
                    tok("zai", "在", &["zai"]),
                ]
            };
            let shape_1_2 = || {
                vec![
                    tok("qing", "请", &["qing"]),
                    tok("yuezai", "约在", &["yue", "zai"]),
                ]
            };
            let entries = vec![
                make_sent("清乐在", shape_2_1(), 500),
                make_sent("清乐再", shape_2_1(), 499),
                make_sent("清月在", shape_2_1(), 498),
                make_sent("清月再", shape_2_1(), 497),
                make_sent("清越在", shape_2_1(), 496),
                make_sent("请约在", shape_1_2(), 494),
            ];
            yivacy_lm::diagnostics::enable(true);
            yivacy_lm::diagnostics::begin("shape-reserve", "qingyuezai", "清越在");
            let (tagged, _) =
                ranker.apply_bucket_quotas_indexed(&entries, &[0, 1, 2, 3, 4, 5], None, false);
            let trace = yivacy_lm::diagnostics::snapshot(&[]).expect("active trace");
            yivacy_lm::diagnostics::enable(false);
            let texts: Vec<&str> = tagged
                .iter()
                .map(|&(idx, _)| entries[idx as usize].candidate.text.as_str())
                .collect();
            assert_eq!(texts, ["清乐在", "清乐再", "清月在", "清月再", "请约在"]);
            assert_eq!(trace["drop_reason"], "shape_reserve");

            // arrange_candidate_sections_indexed records the real branch and only emits display_tier on it.
            let check_rule = |code: &str, text: &str, expected_rule: &str, expect_tier: bool| {
                let analysis = SegmentationAnalysis::new(&dict, code, 0);
                let ranker = CandidateRanker::new(
                    &dict,
                    &analysis,
                    &model_settings,
                    scoring,
                    None,
                    Query::new(code),
                );
                let candidate = RankedEntry::recalled(
                    Candidate {
                        id: 0,
                        text: text.into(),
                        consumed_code_len: code.len() as u16,
                        code: code.into(),
                        source: CandidateSource::Dictionary,
                        score_q16: 100,
                        attributes: Vec::new(),
                        annotation: None,
                    },
                    None,
                    CandidateMatchKind::FullSpelling,
                );
                let role = ranker.classify_candidate(&candidate);
                yivacy_lm::diagnostics::enable(true);
                yivacy_lm::diagnostics::begin("arrange-rule", code, text);
                yivacy_lm::diagnostics::update(|trace| {
                    trace["display_tier"] = 99.into();
                });
                let _ = ranker.arrange_candidate_sections_indexed(vec![candidate], vec![(0, role)]);
                let trace = yivacy_lm::diagnostics::snapshot(&[]).expect("active trace");
                yivacy_lm::diagnostics::enable(false);
                assert_eq!(trace["arrange_rule"], expected_rule);
                assert_eq!(!trace["display_tier"].is_null(), expect_tier);
            };
            check_rule("qing", "请", "single_canonical_syllable", false);
            check_rule("q", "请", "single_initial", false);
            check_rule("qingyue", "请约", "display_tier", true);
        }
    };
    (rerank) => {
        use crate::policy::Query;
        use crate::tests::tok;
        use crate::{
            refresh::CandidateInput,
            tests::{
                candidate_input, refresh_with, refresh_with_context, TestSnapshot, TestUserContext,
            },
        };
        use super::*;
        use std::path::{Path, PathBuf};
        use std::sync::Arc;
        use yivacy_dict::{DictionaryEntry, MemoryDictionary};
        use yivacy_lm::NeuralReranker;
        use yivacy_rules::EngineParameters;
        use yivacy_types::{Candidate, CandidateAttribute, CandidateSource};

        #[test]
        fn mixed_paths_preserve_batch_order_leaders_and_correction() {
            let mut selected = vec![0, 1, 2, 4, 5, 6, 7, 15];
            include_mixed_paths(&mut selected, [1, 3, 8, 9, 10, 11].into_iter(), 8, |&i| i == 15);
            assert_eq!(selected, [0, 1, 2, 3, 8, 9, 10, 15]);
            let mut small = vec![0, 1];
            include_mixed_paths(&mut small, 2..8, 2, |_| false);
            assert_eq!(small, [0, 1]);
        }

        #[test]
        fn rerank_policy_reserves_correction_slots_and_scores_lexical_batches() {
            assert_eq!(
                variant_slots(0..20, 8, |&index| index == 17),
                [0, 1, 2, 3, 4, 5, 6, 17]
            );
            assert_eq!(
                variant_slots(0..20, 6, |&index| index == 2),
                [0, 1, 2, 3, 4, 5]
            );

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
        }

        #[test]
        fn bucket_quotas_and_post_rerank_trim_apply() {
            use crate::analysis::SegmentationAnalysis;
            use crate::entry::{CandidateMatchKind, RankedEntry};
            use crate::ranking::CandidateRanker;
            use crate::scoring::{BeamModelSettings, BeamScoringContext};
            use crate::tests::{make_dict, TestUserContext};
            use yivacy_types::{Candidate, CandidateAttribute, CandidateSource};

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
                Query::new("tice"),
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
                    tok("ti", "题", &["ti"]),
                    tok("ce", "册", &["ce"]),
                ],
                false,
                false,
            );

            let quota_inputs = vec![exact, composed];
            let (tagged, _) = ranker.apply_bucket_quotas_indexed(&quota_inputs, &[0, 1], None, false);
            let roles: Vec<CandidateRole> = tagged.iter().map(|&(_, role)| role).collect();
            let retained = crate::ranking::merge::gather_entries(
                quota_inputs,
                tagged.into_iter().map(|(idx, _)| idx),
            );
            assert!(
                retained
                    .iter()
                    .zip(&roles)
                    .any(|(entry, role)| entry.candidate.text == "题册"
                        && *role == CandidateRole::ComposedSentence),
                "a sentence 97,543 Q16 below the best exact word must survive the relaxed margin"
            );

            // Post-rerank trimming limits only reranked sentences and protects top ranks.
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
                Query::new("nihaoma"),
            );
            let make_entry = |text: String, onnx: bool| {
                let attributes = onnx.then_some(CandidateAttribute::Onnx).into_iter().collect();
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
                        tok("ni", "你", &["ni"]),
                        tok("hao", "好", &["hao"]),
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
            // Only the first two same-stem sentences survive; single-pass trim
            // reserves slots for the pre-rerank protected count without re-scanning.
            let protected = ["今天天气", "今天天晴", "今天天阴"].map(String::from);
            ranked.extend(protected.iter().cloned().map(|text| make_entry(text, true)));
            ranked.extend((15..18).map(|index| {
                make_entry(
                    format!("你{}吗{}", character(index), character(index + 32)),
                    false,
                )
            }));
            ranker.trim_final_sentences(&mut ranked, display::SentenceLimit { slots: 12, ..display::LONG_SENTENCES }, &protected);

            let reranked_count = ranked
                .iter()
                .filter(|entry| entry.candidate.has_attribute(CandidateAttribute::Onnx))
                .count();
            assert_eq!(ranked.len(), 11);
            assert_eq!(reranked_count, 11);
            for text in &protected[..2] {
                assert!(
                    ranked.iter().any(|entry| &entry.candidate.text == text),
                    "protected sentence {text} must survive beyond the ordinary quota"
                );
            }
            assert!(!ranked.iter().any(|entry| entry.candidate.text == protected[2]));

            // Direct matches keep their positions even after the fifth composed sentence.
            let ranker = ranker.with_exact_matches(&[], ["你好吗", "你好嘛"].into_iter().collect());
            let mut short: Vec<_> = [
                "你号码", "你好吗", "拟好吗", "泥好吗", "倪好吗", "你豪吗", "你浩吗", "你好嘛", "你好马",
            ]
            .into_iter()
            .enumerate()
            .map(|(index, text)| make_entry(text.into(), index < 7))
            .collect();
            ranker.trim_final_sentences(
                &mut short,
                display::SHORT_SENTENCES,
                &[],
            );
            assert_eq!(
                short.iter().map(|entry| entry.candidate.text.as_str()).collect::<Vec<_>>(),
                ["你号码", "你好吗", "拟好吗", "泥好吗", "倪好吗", "你豪吗", "你好嘛"]
            );
        }

        #[test]
        fn final_sentence_quota_enforces_hard_cap_across_all_paths() {
            use crate::analysis::SegmentationAnalysis;
            use crate::entry::{CandidateMatchKind, RankedEntry};
            use crate::ranking::CandidateRanker;
            use crate::scoring::{BeamModelSettings, BeamScoringContext};
            use crate::tests::{make_dict, TestUserContext};
            use crate::defaults::decoder_defaults::MAX_CORRECTION_CANDIDATES;
            use crate::defaults::display::{LONG_SENTENCES, SHORT_SENTENCES};
            use yivacy_types::{Candidate, CandidateAttribute, CandidateSource};

            let dict = make_dict(&[
                ("ni", "你", 5_000, &["ni"]),
                ("hao", "好", 5_000, &["hao"]),
                ("ma", "吗", 5_000, &["ma"]),
                ("wo", "我", 5_000, &["wo"]),
                ("men", "们", 5_000, &["men"]),
                ("lai", "来", 5_000, &["lai"]),
            ]);
            let long_code = "nihaomawomenlai";
            let long_analysis = SegmentationAnalysis::new(&dict, long_code, 0);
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
                &long_analysis,
                &model_settings,
                scoring,
                None,
                Query::new(long_code),
            );
            let six_syllable_tokens = || {
                vec![
                    tok("ni", "你", &["ni"]),
                    tok("hao", "好", &["hao"]),
                    tok("ma", "吗", &["ma"]),
                    tok("wo", "我", &["wo"]),
                    tok("men", "们", &["men"]),
                    tok("lai", "来", &["lai"]),
                ]
            };
            let five_syllable_tokens = || {
                vec![
                    tok("ni", "你", &["ni"]),
                    tok("hao", "好", &["hao"]),
                    tok("ma", "吗", &["ma"]),
                    tok("wo", "我", &["wo"]),
                    tok("men", "们", &["men"]),
                ]
            };
            let make_sentence =
                |text: String, code: &str, tokens: Vec<yivacy_types::LearningToken>, attrs: Vec<CandidateAttribute>, score_q16: i32| {
                    RankedEntry::decoded(
                        Candidate {
                            id: 0,
                            text,
                            consumed_code_len: code.chars().count() as u16,
                            code: code.into(),
                            source: CandidateSource::Dictionary,
                            score_q16,
                            attributes: attrs,
                            annotation: None,
                        },
                        CandidateMatchKind::FullSpelling,
                        tokens,
                        false,
                        false,
                    )
                };
            let cjk = |index: u32| char::from_u32(0x4e00 + index).expect("valid CJK scalar");

            // 1. 32 long sentences: all ONNX, 8 ONNX + 24 unreranked, and all unreranked stay <= 4.
            for onnx_count in [32usize, 8, 0] {
                let mut entries: Vec<_> = (0..32u32)
                    .map(|i| {
                        let attrs = if (i as usize) < onnx_count {
                            vec![CandidateAttribute::Onnx]
                        } else {
                            Vec::new()
                        };
                        make_sentence(
                            format!("{}好吗{}来", cjk(i), cjk(i + 40)),
                            long_code,
                            six_syllable_tokens(),
                            attrs,
                            10_000 - i as i32,
                        )
                    })
                    .collect();
                ranker.trim_final_sentences(&mut entries, display::LONG_SENTENCES, &[]);
                assert_eq!(entries.len(), LONG_SENTENCES.slots, "onnx_count={onnx_count}");
            }

            // 2. 4 ordinary + 4 full correction sentences share the cap of 4 even with user_context.
            let mut mixed_corr: Vec<_> = (0..4u32)
                .map(|i| {
                    make_sentence(
                        format!("{}普句{}来", cjk(i), cjk(i + 60)),
                        long_code,
                        six_syllable_tokens(),
                        Vec::new(),
                        20_000 - i as i32,
                    )
                })
                .chain((0..4u32).map(|i| {
                    make_sentence(
                        format!("{}纠句{}来", cjk(i), cjk(i + 80)),
                        long_code,
                        six_syllable_tokens(),
                        vec![CandidateAttribute::Correction],
                        19_000 - i as i32,
                    )
                }))
                .collect();
            let mut heads: Vec<u32> = (0..mixed_corr.len() as u32).collect();
            ranker
                .retain_unblocked_indexed(&mut mixed_corr, &mut heads, None)
                .expect("not cancelled");
            assert!(
                mixed_corr[4..].iter().all(|entry| entry.token_path.len() == 6),
                "retain_unblocked_indexed must preserve correction token_path for quota checks"
            );
            let (tagged, limit) = ranker.apply_bucket_quotas_indexed(&mixed_corr, &heads, None, false);
            assert_eq!(limit, display::LONG_SENTENCES);
            let mut retained = crate::ranking::merge::gather_entries(
                mixed_corr,
                tagged.into_iter().map(|(idx, _)| idx),
            );
            ranker.trim_final_sentences(&mut retained, limit, &[]);
            assert_eq!(retained.len(), LONG_SENTENCES.slots);
            assert!(retained.iter().all(|e| !e.candidate.is_correction()));

            // 3. All full correction long sentences -> limit 4 (not short default 5).
            let mut all_corr_long: Vec<_> = (0..8u32)
                .map(|i| {
                    make_sentence(
                        format!("{}错长{}来", cjk(i), cjk(i + 100)),
                        long_code,
                        six_syllable_tokens(),
                        vec![CandidateAttribute::Correction],
                        10_000 - i as i32,
                    )
                })
                .collect();
            let mut heads: Vec<u32> = (0..all_corr_long.len() as u32).collect();
            ranker
                .retain_unblocked_indexed(&mut all_corr_long, &mut heads, None)
                .expect("not cancelled");
            let (tagged, limit) =
                ranker.apply_bucket_quotas_indexed(&all_corr_long, &heads, None, false);
            assert_eq!(limit, display::LONG_SENTENCES);
            assert!(tagged.len() <= LONG_SENTENCES.slots);

            // 4. All full correction short sentences (5 syllables) -> limit 5.
            let short_code = "nihaomawomen";
            let short_analysis = SegmentationAnalysis::new(&dict, short_code, 0);
            let short_ranker = CandidateRanker::new(
                &dict,
                &short_analysis,
                &model_settings,
                scoring,
                None,
                Query::new(short_code),
            );
            let mut all_corr_short: Vec<_> = (0..8u32)
                .map(|i| {
                    make_sentence(
                        format!("{}错短{}们", cjk(i), cjk(i + 120)),
                        short_code,
                        five_syllable_tokens(),
                        vec![CandidateAttribute::Correction],
                        10_000 - i as i32,
                    )
                })
                .collect();
            let mut heads: Vec<u32> = (0..all_corr_short.len() as u32).collect();
            short_ranker
                .retain_unblocked_indexed(&mut all_corr_short, &mut heads, None)
                .expect("not cancelled");
            let (tagged, limit) =
                short_ranker.apply_bucket_quotas_indexed(&all_corr_short, &heads, None, false);
            assert_eq!(limit, display::SHORT_SENTENCES);
            assert!(tagged.len() <= SHORT_SENTENCES.slots);

            // 5. 3 protected + 10 ordinary long sentences -> total strictly 4.
            let protected: Vec<String> = (0..3u32)
                .map(|i| format!("{}保句{}来", cjk(i), cjk(i + 140)))
                .collect();
            let mut entries: Vec<_> = (0..10u32)
                .map(|i| {
                    make_sentence(
                        format!("{}通句{}来", cjk(i), cjk(i + 160)),
                        long_code,
                        six_syllable_tokens(),
                        vec![CandidateAttribute::Onnx],
                        10_000 - i as i32,
                    )
                })
                .chain(protected.iter().enumerate().map(|(i, text)| {
                    make_sentence(
                        text.clone(),
                        long_code,
                        six_syllable_tokens(),
                        vec![CandidateAttribute::Onnx],
                        5_000 - i as i32,
                    )
                }))
                .collect();
            ranker.trim_final_sentences(&mut entries, display::LONG_SENTENCES, &protected);
            assert_eq!(entries.len(), LONG_SENTENCES.slots);
            for text in &protected {
                assert!(entries.iter().any(|entry| &entry.candidate.text == text));
            }

            // 6. Mixed ASCII sentences cannot exceed the final sentence quota.
            let mut ascii_entries: Vec<_> = (0..4u32)
                .map(|i| {
                    make_sentence(
                        format!("{}混句{}来", cjk(i), cjk(i + 180)),
                        long_code,
                        six_syllable_tokens(),
                        vec![CandidateAttribute::Onnx],
                        10_000 - i as i32,
                    )
                })
                .chain((0..3u32).map(|i| {
                    make_sentence(
                        format!("A{}混句来", cjk(i + 200)),
                        long_code,
                        six_syllable_tokens(),
                        vec![CandidateAttribute::Onnx],
                        9_000 - i as i32,
                    )
                }))
                .collect();
            ranker.trim_final_sentences(&mut ascii_entries, display::LONG_SENTENCES, &[]);
            assert_eq!(ascii_entries.len(), LONG_SENTENCES.slots);

            // 7. Ordinary + correction sentences sharing a 4-char stem stay <= 2 combined.
            let mut shared_stem = vec![
                make_sentence(
                    "今天天气真".into(),
                    long_code,
                    six_syllable_tokens(),
                    Vec::new(),
                    10_000,
                ),
                make_sentence(
                    "今天天气好".into(),
                    long_code,
                    six_syllable_tokens(),
                    vec![CandidateAttribute::Correction],
                    9_999,
                ),
                make_sentence(
                    "今天天气差".into(),
                    long_code,
                    six_syllable_tokens(),
                    vec![CandidateAttribute::Correction],
                    9_998,
                ),
            ];
            ranker.trim_final_sentences(&mut shared_stem, display::LONG_SENTENCES, &[]);
            assert_eq!(shared_stem.len(), 2);

            // 8. Partial matches and single chars do not consume sentence quota.
            let mut mixed_roles: Vec<_> = (0..4u32)
                .map(|i| {
                    make_sentence(
                        format!("{}长句{}来", cjk(i), cjk(i + 220)),
                        long_code,
                        six_syllable_tokens(),
                        Vec::new(),
                        10_000 - i as i32,
                    )
                })
                .collect();
            mixed_roles.push(RankedEntry::recalled(
                Candidate {
                    id: 0,
                    text: "你好".into(),
                    consumed_code_len: 5,
                    code: "nihao".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 500,
                    attributes: Vec::new(),
                    annotation: None,
                },
                None,
                CandidateMatchKind::FullSpelling,
            ));
            mixed_roles.push(RankedEntry::recalled(
                Candidate {
                    id: 0,
                    text: "你".into(),
                    consumed_code_len: 2,
                    code: "ni".into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 100,
                    attributes: Vec::new(),
                    annotation: None,
                },
                None,
                CandidateMatchKind::FullSpelling,
            ));
            ranker.trim_final_sentences(&mut mixed_roles, display::LONG_SENTENCES, &[]);
            assert_eq!(mixed_roles.len(), LONG_SENTENCES.slots + 2);

            // 9. Sentence quota rejection of full corrections does not affect non-sentence correction words.
            let mut atomic_quota: Vec<_> = (0..4u32)
                .map(|i| {
                    make_sentence(
                        format!("{}占满{}来", cjk(i), cjk(i + 240)),
                        long_code,
                        six_syllable_tokens(),
                        Vec::new(),
                        20_000 - i as i32,
                    )
                })
                .chain((0..MAX_CORRECTION_CANDIDATES as u32).map(|i| {
                    make_sentence(
                        format!("{}被拒{}来", cjk(i), cjk(i + 260)),
                        long_code,
                        six_syllable_tokens(),
                        vec![CandidateAttribute::Correction],
                        19_000 - i as i32,
                    )
                }))
                .collect();
            atomic_quota.push(RankedEntry::recalled(
                Candidate {
                    id: 0,
                    text: "单纠词".into(),
                    consumed_code_len: long_code.len() as u16,
                    code: long_code.into(),
                    source: CandidateSource::Dictionary,
                    score_q16: 18_000,
                    attributes: vec![CandidateAttribute::Correction],
                    annotation: None,
                },
                None,
                CandidateMatchKind::FullSpelling,
            ));
            let heads: Vec<u32> = (0..atomic_quota.len() as u32).collect();
            let (tagged, _) =
                ranker.apply_bucket_quotas_indexed(&atomic_quota, &heads, None, false);
            assert!(
                tagged
                    .iter()
                    .any(|&(idx, _)| atomic_quota[idx as usize].candidate.text == "单纠词"),
                "correction word must survive when correction sentences were rejected by sentence quota"
            );

            // 10. Short sentence trim preserves alternate token shape within the cap of 5.
            let mut shape_entries: Vec<_> = (0..5u32)
                .map(|i| {
                    make_sentence(
                        format!("{}同{}啊", cjk(i), cjk(i + 280)),
                        short_code,
                        vec![
                            tok("ni", &cjk(i).to_string(), &["ni"]),
                            tok("hao", &format!("同{}", cjk(i + 280)), &["hao", "ma"]),
                            tok("wo", "啊", &["wo", "men"]),
                        ],
                        Vec::new(),
                        10_000 - i as i32,
                    )
                })
                .collect();
            shape_entries.push(make_sentence(
                "异形短句".into(),
                short_code,
                vec![
                    tok("nihao", "异形", &["ni", "hao"]),
                    tok("mawomen", "短句", &["ma", "wo", "men"]),
                ],
                Vec::new(),
                9_000,
            ));
            // Equal caps must not turn on short-sentence diversity for long sentences.
            let mut long = shape_entries.clone();
            let same_size = display::SentenceLimit { slots: SHORT_SENTENCES.slots, ..display::LONG_SENTENCES };
            short_ranker.trim_final_sentences(&mut long, same_size, &[]);
            assert!(!long.iter().any(|e| e.candidate.text == "异形短句"));
            short_ranker.trim_final_sentences(&mut shape_entries, display::SHORT_SENTENCES, &[]);
            assert_eq!(shape_entries.len(), SHORT_SENTENCES.slots);
            assert!(
                shape_entries.iter().any(|e| e.candidate.text == "异形短句"),
                "short sentence trim should reserve the last slot for an alternate segmentation shape"
            );

            // 11. Short sentence backfill must re-check stem cap after a protected sentence consumes a slot.
            let protected = vec!["今天天阴".to_owned()];
            let same_shape = || {
                vec![
                    tok("ni", "今", &["ni"]),
                    tok("hao", "天天", &["hao", "ma"]),
                    tok("wo", "气", &["wo", "men"]),
                ]
            };
            let mut backfill_entries = vec![
                make_sentence("今天天气".into(), short_code, same_shape(), Vec::new(), 10_000),
                make_sentence(
                    "甲乙丙丁".into(),
                    short_code,
                    vec![
                        tok("ni", "甲", &["ni"]),
                        tok("hao", "乙丙", &["hao", "ma"]),
                        tok("wo", "丁", &["wo", "men"]),
                    ],
                    Vec::new(),
                    9_900,
                ),
                make_sentence(
                    "戊己庚辛".into(),
                    short_code,
                    vec![
                        tok("ni", "戊", &["ni"]),
                        tok("hao", "己庚", &["hao", "ma"]),
                        tok("wo", "辛", &["wo", "men"]),
                    ],
                    Vec::new(),
                    9_800,
                ),
                make_sentence("今天天晴".into(), short_code, same_shape(), Vec::new(), 9_700),
                make_sentence(
                    "今天天阴".into(),
                    short_code,
                    same_shape(),
                    vec![CandidateAttribute::Onnx],
                    9_600,
                ),
            ];
            short_ranker.trim_final_sentences(
                &mut backfill_entries,
                display::SHORT_SENTENCES,
                &protected,
            );
            let stem_count = backfill_entries
                .iter()
                .filter(|entry| entry.candidate.text.starts_with("今天天"))
                .count();
            assert_eq!(stem_count, 2, "backfill must not exceed MAX_SENTENCES_PER_STEM");
            assert!(backfill_entries.iter().any(|entry| entry.candidate.text == "今天天阴"));
            assert!(!backfill_entries.iter().any(|entry| entry.candidate.text == "今天天晴"));
        }

        fn repo_root() -> PathBuf {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../..")
                .canonicalize()
                .expect("repo root should resolve")
        }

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
                &std::fs::read(dir.join("yivacyime_lm_v6.int8.onnx")).unwrap(),
                &std::fs::read(dir.join("tokenizer.json")).unwrap(),
                &std::fs::read(root.join("tests/fixtures/reranker-linear.json")).unwrap(),
                dylib.as_deref(),
            )
            .expect("bundled reranker should open")
        }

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

        #[test]
        fn long_rerank_limits_batches_and_variant_rerank_scores_unsupported_slot_zero() {
            let reranker = open_test_reranker();
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("今天天气", ["jin", "tian", "tian", "qi"], 100_000),
                DictionaryEntry::from_syllables("金田天气", ["jin", "tian", "tian", "qi"], 99_000),
                DictionaryEntry::from_syllables("津田天气", ["jin", "tian", "tian", "qi"], 98_000),
            ]);
            let mut params = EngineParameters::default();
            params.reranker.max_candidates = 2;
            let result = refresh_with(&dict, None, Some(&reranker), None, "jintiantianqi", &Arc::new(params));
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

        #[test]
        fn mixed_spelling_reranks_complete_paths_with_their_readings() {
            let reranker = open_test_reranker();
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("市场上", ["shi", "chang", "shang"], 42390),
                DictionaryEntry::from_syllables("上厕所", ["shang", "ce", "suo"], 12000),
                DictionaryEntry::from_syllables("生产商", ["sheng", "chan", "shang"], 5000),
                DictionaryEntry::from_syllables("四川省", ["si", "chuan", "sheng"], 1988),
                DictionaryEntry::from_syllables("人民", ["ren", "min"], 31315),
                DictionaryEntry::from_syllables("医院", ["yi", "yuan"], 66643),
                DictionaryEntry::from_syllables("人民意愿", ["ren", "min", "yi", "yuan"], 500),
                DictionaryEntry::from_syllables("人民一员", ["ren", "min", "yi", "yuan"], 122),
            ]);
            let params = Arc::new(EngineParameters::default());
            for code in ["scsrenminyiyuan", "scsrmyy"] {
                let result = refresh_with(&dict, None, Some(&reranker), None, code, &params);
                let (candidate, metadata) = &result.candidates[0];
                assert_eq!(candidate.text, "四川省人民医院");
                assert_eq!(candidate.code, code);
                assert_eq!(usize::from(candidate.consumed_code_len), code.len());
                assert!(candidate.has_attribute(CandidateAttribute::Onnx));
                assert_eq!(metadata.token_path, [
                    tok("sichuansheng", "四川省", &["si", "chuan", "sheng"]),
                    tok("renmin", "人民", &["ren", "min"]),
                    tok("yiyuan", "医院", &["yi", "yuan"]),
                ]);
                let mut user = TestUserContext { active: true, ..Default::default() };
                user.overrides.insert(
                    ("sichuanshengrenminyiyuan".into(), candidate.text.clone()),
                    yivacy_rules::CandidateOverrideKind::Blocked,
                );
                let blocked = refresh_with(&dict, None, Some(&reranker), Some(&user), code, &params);
                assert!(blocked.candidates.iter().all(|(c, _)| c.text != candidate.text));

                let mut disabled = EngineParameters::default();
                disabled.reranker.enabled = false;
                let disabled = Arc::new(disabled);
                let without = refresh_with(&dict, None, None, None, code, &disabled);
                assert_eq!(
                    refresh_with(&dict, None, Some(&reranker), None, code, &disabled).candidates,
                    without.candidates,
                );
            }
        }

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
                refresh_with(&dict, None, reranker, None, "jintiantianqizhenhao", params)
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
                        <= crate::defaults::display::LONG_SENTENCES.slots,
                    "sentence limit exceeded: {sentences:?}"
                );
                assert_eq!(
                    sentences.iter().filter(|text| text.starts_with("今天天气真")).count(),
                    2,
                    "{sentences:?}"
                );
            }
            // Unsupported slot-0 abbreviations still participate in variant reranking.
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("覅查结果", ["zhi", "liang", "jian", "du"], 120_000),
                DictionaryEntry::from_syllables("质量监督", ["zhi", "liang", "jian", "du"], 90_000),
            ]);
            let params = Arc::new(EngineParameters::default());
            let out = refresh_with(&dict, None, Some(&reranker), None, "zljd", &params);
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

        #[test]
        fn contextual_channel_requires_context_and_skips_confident_inputs() {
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
                refresh_with_context(
                    &dict,
                    Some(&reranker),
                    None,
                    "jintiantianqi",
                    context,
                    &params,
                )
            };

            // Without a left context the mid/short channel stays closed.
            assert!(!run("")
                .candidates
                .iter()
                .any(|entry| entry.0.has_attribute(CandidateAttribute::Onnx)));
            // With one, the ambiguous phrase is reranked.
            assert!(run("我们刚才在讨论")
                .candidates
                .iter()
                .any(|entry| entry.0.has_attribute(CandidateAttribute::Onnx)));

            // A confident short-channel ranking (large score gap) skips reranking entirely.
            let confident_dict = MemoryDictionary::new([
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
            let out = refresh_with_context(
                &confident_dict,
                Some(&reranker),
                None,
                "jintiantianqihao",
                "我们刚才在讨论",
                &params,
            );
            assert_eq!(out.candidates[0].0.text, "今田天起好");
            assert!(!out
                .candidates
                .iter()
                .any(|entry| entry.0.has_attribute(CandidateAttribute::Onnx)));
        }

        #[test]
        fn neural_reranker_propagates_cancellation_and_reranks_long_sentences_by_default() {
            let reranker = open_test_reranker();

            // Cancellation returns None before scoring (ordering itself is covered by yivacy-lm).
            let candidates = ["今天天气真豪", "今天天气真好"].map(|text| Candidate {
                id: 0,
                text: text.to_owned(),
                consumed_code_len: 20,
                code: "jintiantianqizhenhao".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: 0,
                attributes: Vec::new(),
                annotation: None,
            });
            let inputs: Vec<_> = candidates
                .iter()
                .map(|candidate| RerankCandidate {
                    candidate,
                    segment_count: 1,
                    single_char_tokens: 0,
                    is_exact_word: true,
                    reading: &[],
                })
                .collect();
            let cancelled = AtomicBool::new(true);
            assert!(reranker
                .rerank_order(
                    "jintiantianqizhenhao",
                    "",
                    &inputs,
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

            let short_out = refresh_with(&dict, None, Some(&reranker), None, "nihao", &params);
            assert_eq!(short_out.candidates[0].0.text, "拟好");
            assert!(!short_out.candidates[0]
                .0
                .has_attribute(CandidateAttribute::Onnx));

            // A 4-char phrase (code_len = 14) only reranks when a left context is
            // available; without one the engine order stands.
            let phrase_out = refresh_with(&dict, None, Some(&reranker), None, "jintiantianqi", &params);
            assert_eq!(phrase_out.candidates[0].0.text, "今田天起");
            assert!(!phrase_out.candidates[0]
                .0
                .has_attribute(CandidateAttribute::Onnx));

            let baseline_sent = refresh_with(&dict, None, None, None, "jintiantianqizhenhao", &params);
            assert_eq!(baseline_sent.candidates[0].0.text, "今田天起真好");
            assert!(!baseline_sent.candidates[0]
                .0
                .has_attribute(CandidateAttribute::Onnx));

            let sent_out = refresh_with(&dict, None, Some(&reranker), None, "jintiantianqizhenhao", &params);
            assert_eq!(sent_out.candidates[0].0.text, "今天天气真好");
            assert!(sent_out.candidates[0]
                .0
                .has_attribute(CandidateAttribute::Onnx));
        }

        #[test]
        fn neural_reranker_gates_inputs_and_falls_back_on_failure() {
            let reranker = open_test_reranker();
            // Make the target sentence a lower-prior alternative before reranking.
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

            let full_out = refresh_with(&dict, None, Some(&reranker), None, "jintiantianqizhenhao", &params);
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
                composed_sentences.len() <= crate::defaults::display::LONG_SENTENCES.slots,
                "expected at most {} final composed sentences, got {composed_sentences:?}",
                crate::defaults::display::LONG_SENTENCES.slots
            );

            // User-attributed candidates must be skipped by ONNX reranking and retain their user slot.
            let user_ctx = TestUserContext {
                active: true,
                phrase_bonuses: [(
                    ("jintiantianqizhenhao".into(), "今田天起真好".into()),
                    80_000,
                )]
                .into(),
                permanent: [(
                    ("jintiantianqizhenhao".into(), "今田天起真好".into()),
                    true,
                )]
                .into(),
                ..Default::default()
            };
            let sink = TestSnapshot(Arc::new(user_ctx));
            let user_out = refresh_with(
                &dict,
                None,
                Some(&reranker),
                Some(sink.snapshot()),
                "jintiantianqizhenhao",
                &params,
            );
            let user_entry = user_out
                .candidates
                .iter()
                .find(|c| c.0.text == "今田天起真好")
                .expect("user phrase should remain in output");
            assert!(user_entry.0.has_attribute(CandidateAttribute::User));
            assert!(!user_entry.0.has_attribute(CandidateAttribute::Onnx));

            // Incomplete spelling (>= 20 chars) must not trigger ONNX reranker.
            let incomplete_out = refresh_with(&dict, None, Some(&reranker), None, "jintiantianqizhenhaom", &params);
            assert!(!incomplete_out
                .candidates
                .iter()
                .any(|c| c.0.has_attribute(CandidateAttribute::Onnx)));

            // Non-cancelled rerank failure preserves engine order; cancellation still aborts.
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
                &std::fs::read(dir.join("yivacyime_lm_v6.int8.onnx")).unwrap(),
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

            let baseline = refresh_with(&dict, None, None, None, "jintiantianqizhenhao", &params);

            // Non-cancelled rerank_order failure preserves engine-ordered candidates
            // without marking them as Onnx-reranked.
            let fallback = refresh_with(
                &dict,
                None,
                Some(&failing_reranker),
                None,
                "jintiantianqizhenhao",
                &params,
            );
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
                Some(&crate::DictionaryReranker::new(Arc::new(failing_reranker), &dict)),
                None,
                &CandidateInput {
                    cancellation: Some(&cancelled),
                    ..candidate_input("jintiantianqizhenhao", &params)
                },
                None,
            )
            .unwrap();
            assert!(aborted.is_none());
        }

        #[test]
        fn contextual_to_long_boundary_transitions_channels_at_code_len_twelve() {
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
            let len11 = refresh_with_context(
                &dict,
                Some(&reranker),
                None,
                "zhongguoren",
                "我们都是",
                &params,
            );
            assert!(
                len11
                    .candidates
                    .iter()
                    .any(|c| c.0.text.chars().count() == 3 && c.0.has_attribute(CandidateAttribute::Onnx)),
                "expected 3-char sentence to be reranked at length 11"
            );

            // Length 14 (Long, >= min_code_len 12): 4-char composed sentences are reranked under Long.
            let len14 = refresh_with_context(
                &dict,
                Some(&reranker),
                None,
                "zhongguorenmin",
                "我们都是",
                &params,
            );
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

        #[test]
        fn lexical_batch_skips_user_incumbent_without_dropping_rest_of_batch() {
            let reranker = open_test_reranker();
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("施氏", ["shi", "shi"], 120_000),
                DictionaryEntry::from_syllables("试试", ["shi", "shi"], 115_000),
                DictionaryEntry::from_syllables("事实", ["shi", "shi"], 100_000),
            ]);
            let user_ctx = TestUserContext {
                active: true,
                phrase_bonuses: [(("shishi".into(), "施氏".into()), 80_000)].into(),
                permanent: [(("shishi".into(), "施氏".into()), true)].into(),
                ..Default::default()
            };
            let sink = TestSnapshot(Arc::new(user_ctx));
            let params = Arc::new(EngineParameters::default());
            let out = refresh_with_context(
                &dict,
                Some(&reranker),
                Some(sink.snapshot()),
                "shishi",
                "这是一个真实的",
                &params,
            );
            assert_eq!(out.candidates[0].0.text, "施氏");
            assert!(out.candidates[0].0.has_attribute(CandidateAttribute::User));
            assert!(!out.candidates[0].0.has_attribute(CandidateAttribute::Onnx));
            assert_eq!(out.candidates[1].0.text, "事实");
            assert!(out.candidates[1].0.has_attribute(CandidateAttribute::Onnx));
        }
    };
    (char_readings) => {
        use super::*;
        use yivacy_dict::DictionaryEntry as Row;

        #[test]
        fn sums_readings_and_indexes_only_strictly_rare_single_han_rows() {
            let dictionary = MemoryDictionary::new([
                Row::from_syllables("行", ["hang"], 1),
                Row::from_syllables("行", ["xing"], 99),
                Row::from_syllables("重", ["chong"], 1),
                Row::from_syllables("重", ["zhong"], 19),
                Row::from_syllables("单", ["dan"], 0),
                Row::from_syllables("行走", ["xing", "zou"], 999),
            ]);
            let scale = DictionaryWeightScale::new(&dictionary);
            let index = rare_readings(&dictionary, 0.05);
            assert_eq!(index["hang"][&'行'], (0.01, scale.score_q16(1)));
            assert_eq!(index["dan"][&'单'], (0.0, scale.score_q16(0)));
            assert_eq!(index.values().map(|bucket| bucket.len()).sum::<usize>(), 2);
            assert!(rare_readings(&dictionary, 0.0).is_empty());
        }
    };
}
