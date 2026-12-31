macro_rules! yivacy_tests {
    (mixed) => {
        use super::*;
        use crate::tests::make_dict;

        #[test]
        fn recovers_a_pruned_reading_with_a_complete_multiword_suffix() {
            let dict = make_dict(&[
                ("najiushi", "那就是", 5000, &["na", "jiu", "shi"]),
                ("nanjingshi", "南京市", 500, &["nan", "jing", "shi"]),
                ("keji", "科技", 900, &["ke", "ji"]),
                ("zhongxin", "中心", 800, &["zhong", "xin"]),
                ("kejizhongxin", "科技重心", 10, &["ke", "ji", "zhong", "xin"]),
                ("dizhi", "地址", 600, &["di", "zhi"]),
            ]);
            let settings = BeamModelSettings::for_decode(&dict, false);
            let code = "njskejizhongxindizhi";
            let mut analysis = SegmentationAnalysis::new(&dict, code, 0);
            // Simulate losing the weaker reading at the global edge cutoff.
            analysis.edges.retain(|edge| edge.code_str(&dict) != "nanjingshi");
            let rows = mixed_spelling_candidates(&dict, &analysis, &settings, None).unwrap();
            let found = rows.iter()
                .find(|r| r.candidate.text == "南京市科技中心地址")
                .unwrap();
            assert_eq!(usize::from(found.candidate.consumed_code_len), code.len());
            assert!(found.candidate.is_abbreviation());
            assert!(found.mixed_spelling);
            assert_eq!(found.token_path[0].reading, ["nan", "jing", "shi"]);
            assert_eq!(
                found.token_path.iter().map(|t| t.text.as_str()).collect::<Vec<_>>(),
                ["南京市", "科技", "中心", "地址"]
            );
            assert!(rows.iter().any(|r| r.candidate.text == "那就是科技中心地址"));
        }

        #[test]
        fn initials_resegment_only_attested_syllables_across_competing_cuts() {
            let dict = make_dict(&[
                ("beijingde", "北京的", 800, &["bei", "jing", "de"]),
                ("beijingdaxue", "北京大学", 600, &["bei", "jing", "da", "xue"]),
                ("xinshangyezhongxin", "新商业重心", 10, &["xin", "shang", "ye", "zhong", "xin"]),
                ("xinshangye", "新商业", 400, &["xin", "shang", "ye"]),
                ("shiyanzhongxin", "实验重心", 20, &["shi", "yan", "zhong", "xin"]),
                ("shiyan", "实验", 500, &["shi", "yan"]),
                ("zhongxin", "中心", 900, &["zhong", "xin"]),
                ("shouye", "首页", 5000, &["shou", "ye"]),
                ("zaixian", "在线", 6000, &["zai", "xian"]),
            ]);
            let settings = BeamModelSettings::for_decode(&dict, false);
            let mut analysis = SegmentationAnalysis::new(&dict, "bjdxsyzx", 0);
            analysis.edges.retain(|e| e.start != 0);
            let rows = mixed_spelling_candidates(&dict, &analysis, &settings, None).unwrap();
            let texts: Vec<_> = rows.iter().map(|r| r.candidate.text.as_str()).collect();
            assert_eq!(texts.len(), 2);
            assert!(texts.contains(&"北京的新商业中心"));
            assert!(texts.contains(&"北京大学实验中心"));
            let cancelled = AtomicBool::new(true);
            assert!(mixed_spelling_candidates(&dict, &analysis, &settings, Some(&cancelled)).is_none());

            // Independent initials alone do not justify combining the most frequent words.
            analysis.edges.retain(|e| e.end - e.start < 4);
            assert!(mixed_spelling_candidates(&dict, &analysis, &settings, None).unwrap().is_empty());
        }

        #[test]
        fn resegmented_readings_share_the_budget_even_with_separators() {
            let dict = make_dict(&[
                ("nanjingshi", "南京市", 800, &["nan", "jing", "shi"]),
                ("najiushi", "那就是", 700, &["na", "jiu", "shi"]),
                ("nvjiaoshi", "女教师", 600, &["nv", "jiao", "shi"]),
                ("nanjiaoshi", "男教师", 500, &["nan", "jiao", "shi"]),
                ("nongjishi", "农技师", 400, &["nong", "ji", "shi"]),
                ("naojishui", "脑积水", 300, &["nao", "ji", "shui"]),
                ("nengjieshi", "能解释", 200, &["neng", "jie", "shi"]),
                ("shiyanzhongxin", "实验重心", 10, &["shi", "yan", "zhong", "xin"]),
                ("shangyezhongxin", "商业重心", 10, &["shang", "ye", "zhong", "xin"]),
                ("shiyan", "实验", 2000, &["shi", "yan"]),
                ("shangye", "商业", 500, &["shang", "ye"]),
                ("zhongxin", "中心", 3000, &["zhong", "xin"]),
            ]);
            let settings = BeamModelSettings::for_decode(&dict, false);
            let recall = |code| {
                let analysis = SegmentationAnalysis::new(&dict, code, 0);
                mixed_spelling_candidates(&dict, &analysis, &settings, None).unwrap()
            };
            let spelled = recall("njsshiyanzhongxin");
            for code in ["njssyzx", "njs'sy'zx"] {
                let rows = recall(code);
                let mut texts: Vec<_> = rows.iter().map(|r| r.candidate.text.as_str()).collect();
                texts.sort_unstable();
                texts.dedup();
                assert_eq!(texts.len(), decoder_defaults::MAX_MIXED_SPELLING_CANDIDATES);
                assert_eq!(rows.len(), texts.len());
                assert_eq!(rows[0].candidate.text, "南京市实验中心");
                assert_eq!(rows[1].candidate.text, "南京市商业中心");
                assert!(rows[0].candidate.score_q16 < spelled[0].candidate.score_q16);
                assert_eq!(usize::from(rows[0].candidate.consumed_code_len), code.len());
            }
        }

        #[test]
        fn mixed_recall_requires_a_long_abbreviation_and_complete_words() {
            let dict = make_dict(&[
                ("beijing", "北京", 200, &["bei", "jing"]),
                ("beijingshi", "北京市", 100, &["bei", "jing", "shi"]),
                ("jiaotong", "交通", 100, &["jiao", "tong"]),
            ]);
            let settings = BeamModelSettings::for_decode(&dict, false);
            for code in ["bjjiaotong", "beijingshijiaotong", "bjsjt", "bjsjiaoton", "bjsjiaotongx"] {
                let analysis = SegmentationAnalysis::new(&dict, code, 1);
                let rows = mixed_spelling_candidates(&dict, &analysis, &settings, None).unwrap();
                assert!(rows.is_empty(), "{code}");
            }
            let analysis = SegmentationAnalysis::new(&dict, "bjsjiaotong", 1);
            let rows = mixed_spelling_candidates(&dict, &analysis, &settings, None).unwrap();
            assert_eq!(rows[0].candidate.text, "北京市交通");
            let cancelled = AtomicBool::new(true);
            assert!(mixed_spelling_candidates(&dict, &analysis, &settings, Some(&cancelled)).is_none());
        }
    };
    (recall) => {
        use super::*;
        use crate::analysis::SegmentationAnalysis;
        use crate::tests::make_dict;
        use std::sync::atomic::AtomicBool;
        use yivacy_dict::DictionaryEntry;

        #[test]
        fn exact_recall_honors_hard_boundaries_and_returns_all_matches() {
            let dict = make_dict(&[
                ("xian", "西安", 100, &["xian"]),
                ("xian", "先贤", 50, &["xian"]),
                ("xian", "闲仙", 20, &["xian"]),
                ("xi", "西", 80, &["xi"]),
                ("an", "安", 90, &["an"]),
            ]);
            let boundary_analysis = SegmentationAnalysis::new(&dict, "xi'an", 0);
            let boundary_hits =
                exact_candidates_with_analysis(&dict, &boundary_analysis, |_| {}, None).unwrap();
            assert!(boundary_hits.is_empty());

            let full_analysis = SegmentationAnalysis::new(&dict, "xian", 0);
            let all_hits =
                exact_candidates_with_analysis(&dict, &full_analysis, |_| {}, None).unwrap();
            assert_eq!(all_hits.len(), 3);
            assert_eq!(all_hits[0].candidate.text, "西安");
            assert_eq!(all_hits[1].candidate.text, "先贤");
            assert_eq!(all_hits[2].candidate.text, "闲仙");
        }

        #[test]
        fn recall_dedup_reconciles_abbreviation_attribute_with_match_kind() {
            let candidate =
                |score_q16, attributes, match_kind| RankedEntry::recalled(
                    Candidate {
                        id: 0,
                        text: "same".to_owned(),
                        consumed_code_len: 4,
                        code: "same".to_owned(),
                        source: CandidateSource::Dictionary,
                        score_q16,
                        attributes,
                        annotation: None,
                    },
                    None,
                    match_kind,
                );
            let dedup = |entries: Vec<RankedEntry>| {
                let mut entries = entries;
                sort_and_dedup_candidates(&mut entries);
                entries
            };

            for entries in [
                vec![
                    candidate(
                        2_000,
                        vec![CandidateAttribute::Abbreviation],
                        CandidateMatchKind::Abbreviation,
                    ),
                    candidate(1_000, Vec::new(), CandidateMatchKind::FullSpelling),
                ],
                vec![
                    candidate(
                        2_000,
                        vec![CandidateAttribute::Abbreviation],
                        CandidateMatchKind::FullSpelling,
                    ),
                    candidate(
                        1_000,
                        vec![CandidateAttribute::Abbreviation],
                        CandidateMatchKind::Abbreviation,
                    ),
                ],
            ] {
                let deduplicated = dedup(entries);
                assert_eq!(deduplicated.len(), 1);
                assert_eq!(deduplicated[0].match_kind, CandidateMatchKind::FullSpelling);
                assert!(!deduplicated[0]
                    .candidate
                    .has_attribute(CandidateAttribute::Abbreviation));
            }

            let deduplicated = dedup(vec![
                candidate(2_000, Vec::new(), CandidateMatchKind::Abbreviation),
                candidate(1_000, Vec::new(), CandidateMatchKind::Abbreviation),
            ]);
            assert_eq!(deduplicated.len(), 1);
            assert!(deduplicated[0]
                .candidate
                .has_attribute(CandidateAttribute::Abbreviation));
        }

        #[test]
        fn prefix_recall_honors_apostrophe_boundaries_and_literal_ascii_words() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("西安", ["xi", "an"], 1_000),
                DictionaryEntry::from_syllables("现代", ["xian", "dai"], 2_000),
                DictionaryEntry::from_syllables("略胜", ["lve", "sheng"], 1_000),
                DictionaryEntry::from_syllables("绿饿", ["lv", "e"], 2_000),
                DictionaryEntry::from_syllables("5G手机", ["wu", "g", "shou", "ji"], 0),
                DictionaryEntry::from_syllables("AD钙奶", ["ad", "gai", "nai"], 0),
                DictionaryEntry::from_literal_code("A", "a", 500),
                DictionaryEntry::from_literal_code("AI", "ai", 1_000),
            ]);
            let opts = |limit| RecallOptions {
                limit,
                excluded_texts: None,
                has_context: false,
                cancellation: None,
            };

            for (code, expected, unexpected) in [
                ("xi'an", "西安", Some("现代")),
                ("lue'sh", "略胜", None),
                ("lue", "略胜", Some("绿饿")),
                ("wu'g", "5G手机", None),
                ("ad'ga", "AD钙奶", None),
            ] {
                let hits = prefix_candidates(&dict, &crate::policy::Query::new(code), opts(8), |_| None, |_| {}).unwrap();
                assert!(hits.iter().any(|c| c.candidate.text == expected), "code={code}");
                if let Some(unexpected) = unexpected {
                    assert!(!hits.iter().any(|c| c.candidate.text == unexpected), "code={code}");
                }
            }

            // Literal single-letter ASCII "A" is retained via word budget rather than SingleChar.
            let a_hits = prefix_candidates(&dict, &crate::policy::Query::new("ai"), opts(8), |_| None, |_| {}).unwrap();
            assert!(a_hits.iter().any(|c| c.candidate.text == "AI"));
        }

        #[test]
        fn stratified_abbreviation_recall_preserves_multi_syllable_words() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("正适合", ["zheng", "shi", "hao"], 500),
                DictionaryEntry::from_syllables("招商会", ["zhao", "shang", "hui"], 450),
                DictionaryEntry::from_syllables("这时候", ["zhe", "shi", "hou"], 400),
                DictionaryEntry::from_syllables("知识", ["zhi", "shi"], 50_000),
                DictionaryEntry::from_syllables("这是", ["zhe", "shi"], 45_000),
                DictionaryEntry::from_syllables("真实", ["zhen", "shi"], 40_000),
                DictionaryEntry::from_syllables("注释", ["zhu", "shi"], 35_000),
            ]);
            let rules = SpellingRules::default();
            let abbr = abbreviation_candidates(
                &dict,
                "zhsh",
                &rules,
                RecallOptions {
                    limit: 4,
                    excluded_texts: None,
                    has_context: false,
                    cancellation: None,
                },
                |_| {},
            )
            .unwrap();
            let texts: Vec<_> = abbr.iter().map(|c| c.candidate.text.as_str()).collect();
            assert!(
                texts.iter().any(|text| *text == "正适合" || *text == "招商会"),
                "stratified recall must reserve slots for 3-syllable words even when 2-syllable words score higher: {texts:?}"
            );
            assert!(
                texts.iter().any(|text| *text == "知识"),
                "top 2-syllable abbreviation should remain retained: {texts:?}"
            );
        }

        use std::sync::atomic::Ordering::Relaxed;
        use yivacy_types::{AbbreviationConfig, EngineParameters, PINYIN_RULES};

        fn compare_single_initial_search(
            dictionary: &MemoryDictionary,
            input: &str,
            rules: &SpellingRules,
            has_context: bool,
            single_initial_limit: usize,
        ) -> (Vec<RankedEntry>, usize, usize) {
            let excluded = HashSet::from_iter(["险"]);
            let run = |force_general_search| {
                let mut scored = 0;
                let candidates = abbreviation_candidates_inner(
                    dictionary,
                    input,
                    rules,
                    RecallOptions {
                        limit: 8,
                        excluded_texts: Some(&excluded),
                        has_context,
                        cancellation: None,
                    },
                    |candidate| {
                        scored += 1;
                        if has_context && candidate.text == "仙" {
                            candidate.score_q16 += 45;
                            candidate.attributes.push(CandidateAttribute::User);
                        }
                    },
                    Some((single_initial_limit, force_general_search)),
                )
                .unwrap();
                (candidates, scored)
            };
            let (actual, scored) = run(false);
            let (legacy, legacy_scored) = run(true);
            assert_eq!(
                actual, legacy,
                "input {input}, context {has_context}, cap {single_initial_limit}"
            );
            (actual, scored, legacy_scored)
        }

        #[test]
        fn single_initial_recall_matches_general_search_and_falls_back_only_past_cap() {
            let dictionary = MemoryDictionary::new(PINYIN_RULES.syllables.iter().enumerate().map(
                |(index, &syllable)| {
                    let text = char::from_u32(0x4e00 + index as u32).unwrap().to_string();
                    DictionaryEntry::from_syllables(text, [syllable], 500)
                },
            ));
            let mut params = EngineParameters::default();
            let defaults = params.pinyin.abbreviations.clone();
            for abbreviations in [
                defaults,
                vec![AbbreviationConfig::InitialPrefixes {
                    prefixes: ["zh", "ch", "sh", "x", "z"].map(str::to_owned).to_vec(),
                }],
                Vec::new(),
            ] {
                params.pinyin.abbreviations = abbreviations;
                let rules = SpellingRules::new(&params);
                for input in b'a'..=b'z' {
                    for has_context in [false, true] {
                        let (candidates, scored, legacy_scored) = compare_single_initial_search(
                            &dictionary,
                            &char::from(input).to_string(),
                            &rules,
                            has_context,
                            decoder_defaults::MAX_ABBREVIATION_CODES,
                        );
                        assert_eq!(scored, candidates.len());
                        assert_eq!(legacy_scored, 2 * scored);
                    }
                }
            }

            // At the cap the optimized search still matches general search; past it, it falls
            // back to general search without changing the candidates.
            let dictionary = make_dict(&[
                ("za", "杂", 10, &["za"]),
                ("zai", "在", 900, &["zai"]),
                ("zan", "赞", 500, &["zan"]),
            ]);
            let rules = SpellingRules::default();
            let (at_limit, scored, legacy_scored) =
                compare_single_initial_search(&dictionary, "z", &rules, false, 3);
            assert_eq!(scored, 3);
            assert_eq!(legacy_scored, 6);
            let (over_limit, scored, legacy_scored) =
                compare_single_initial_search(&dictionary, "z", &rules, false, 2);
            assert_eq!(scored, 5);
            assert_eq!(legacy_scored, scored);
            assert_eq!(over_limit, at_limit);
        }

        #[test]
        fn single_initial_recall_preserves_flattened_keys_and_learning_readings() {
            use crate::ranking::CandidateRanker;
            use crate::scoring::{BeamModelSettings, BeamScoringContext};
            use crate::timings::CandidateStageTimings;

            let dictionary = make_dict(&[
                ("xian", "仙", 300, &["xian"]),
                ("xian", "仙", 400, &["xi", "an"]),
                ("xian", "险", 900, &["xian"]),
                ("xian", "闲", 400, &[]),
                ("xian", "𠀀", 400, &["xian"]),
                ("xian", "鲜花", 400, &["xian"]),
                ("xian", "X", 400, &["xian"]),
                ("xian10", "线", 500, &[]),
                ("xianwin", "限", 500, &["xian", "win"]),
            ]);
            let rules = SpellingRules::default();
            let (rows, scored, legacy_scored) =
                compare_single_initial_search(&dictionary, "x", &rules, true, 64);
            assert!(legacy_scored > scored);
            assert_eq!(rows.len(), 3);
            let analysis = SegmentationAnalysis::new(&dictionary, "x", 0);
            let settings = BeamModelSettings::for_dictionary(&dictionary, 100, 0);
            let ranker = CandidateRanker::new(
                &dictionary,
                &analysis,
                &settings,
                BeamScoringContext {
                    octagram: None,
                    initial_context: &[],
                    octagram_context: "",
                    user_context: None,
                    user_context_word: None,
                },
                None,
                crate::policy::Query::new("x"),
            );
            let candidates = ranker
                .finalize(rows, None, 0, None, &mut CandidateStageTimings::default())
                .unwrap();
            let recall = |text| {
                candidates
                    .iter()
                    .find(|(candidate, _)| candidate.text == text)
                    .unwrap()
            };
            let (candidate, metadata) = recall("仙");
            assert!(candidate.has_attribute(CandidateAttribute::Abbreviation));
            assert!(candidate.has_attribute(CandidateAttribute::User));
            assert_eq!(metadata.token_path[0].reading, ["xi", "an"]);
            assert_eq!(recall("闲").1.token_path[0].reading, ["xian"]);
            assert_eq!(recall("𠀀").1.token_path[0].reading, ["xian"]);
        }

        #[test]
        fn single_initial_recall_respects_cancellation_after_scoring() {
            let dictionary = make_dict(&[("xian", "仙", 30, &["xian"])]);
            let cancellation = AtomicBool::new(false);
            let result = abbreviation_candidates(
                &dictionary,
                "x",
                &SpellingRules::default(),
                RecallOptions {
                    limit: 8,
                    excluded_texts: None,
                    has_context: false,
                    cancellation: Some(&cancellation),
                },
                |_| cancellation.store(true, Relaxed),
            );
            assert!(cancellation.load(Relaxed));
            assert!(result.is_none());
        }
    };
    (prefix) => {
        use super::*;
        use yivacy_dict::DictionaryEntry;

        #[test]
        fn prefix_trie_pruning_avoids_exhaustive_scan_and_stops_on_cancellation() {
            let mut entries: Vec<_> = (0..80usize)
                .map(|i| DictionaryEntry {
                    text: format!("词{i:02}"),
                    code: format!("ni{}", char::from(b'a' + (i % 26) as u8)),
                    syllables: Vec::new(),
                    weight: (1 + (i % 10)) as i32,
                    annotation: None,
                })
                .collect();
            entries.push(DictionaryEntry {
                text: "你好".into(),
                code: "nihao".into(),
                syllables: vec!["ni".into(), "hao".into()],
                weight: 10_000,
                annotation: None,
            });
            let dict = MemoryDictionary::new(entries);

            let keys = dict.prefix_code_range("ni");
            let mut recall = PrefixRecall::new(&dict, 2, 1, None, |_| {}, None);
            recall
                .collect(dict.prefix_index_root().unwrap(), &keys, PrefixRowClass::Any)
                .unwrap();
            assert!(
                recall.visited_word_rows < 81,
                "expected block pruning to scan fewer than 81 rows, visited {}",
                recall.visited_word_rows
            );
            let winners = recall.selection.finish();
            assert_eq!(winners.len(), 1);
            assert_eq!(winners[0].candidate.text, "你好");

            let cancelled = AtomicBool::new(true);
            assert!(prefix_candidates(
                &dict,
                &crate::policy::Query::new("ni"),
                RecallOptions {
                    limit: 4,
                    excluded_texts: None,
                    has_context: false,
                    cancellation: Some(&cancelled),
                },
                |_| None,
                |_| {},
            )
            .is_none());
        }
    };
}
