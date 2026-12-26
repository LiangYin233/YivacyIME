macro_rules! yivacy_tests {
    (lib) => {
        use super::*;
        use yivacy_engine::SnapshotStatus;

        #[test]
        fn golden_fixture_matches_final_snapshot_contract() {
            let golden =
                Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/golden.json");
            let report = run_file(&golden).expect("golden fixture should execute cleanly");

            assert_eq!(report.events.len(), 12);
            // Step 3 typed 'u', step 4 backspaced back to "sh", step 9 completed "shurufa".
            assert_eq!(report.events[3].snapshot.preedit, "sh");
            assert_eq!(
                report.events[8]
                    .snapshot
                    .candidates
                    .first()
                    .map(|candidate| candidate.text.as_str()),
                Some("输入法")
            );
            // Step 10 committed top candidate `"输入法"`, steps 11-12 reset and cancelled cleanly.
            assert_eq!(
                report.events[9]
                    .snapshot
                    .committed
                    .as_ref()
                    .map(|commit| commit.text.as_str()),
                Some("输入法")
            );
            assert_eq!(report.events[10].snapshot.status, SnapshotStatus::Idle);
            assert_eq!(
                report.final_snapshot,
                report.events.last().unwrap().snapshot
            );
            assert_eq!(report.final_snapshot.status, SnapshotStatus::Idle);
            assert!(report.final_snapshot.candidates.is_empty());
        }
    };

    (evaluation) => {
        use super::*;
        use yivacy_engine::{DictionaryEntry, MemoryDictionary};

        fn eval_engine() -> Engine {
            Engine::with_dictionary(MemoryDictionary::new([
                DictionaryEntry::from_syllables("北京", ["bei", "jing"], 200),
                DictionaryEntry::from_syllables("背景", ["bei", "jing"], 100),
                DictionaryEntry::from_syllables("西安", ["xi", "an"], 150),
            ]))
        }

        fn case(id: &str, code: &str, expected: &str, tag: &str) -> EvaluationCase {
            EvaluationCase {
                id: id.into(),
                code: code.into(),
                expected: expected.into(),
                tag: tag.into(),
                domain: String::new(),
                mechanisms: Vec::new(),
                learning_events: Vec::new(),
                before: Vec::new(),
                context: String::new(),
                context_kind: ContextKind::Provided,
                pair: None,
            }
        }

        #[test]
        fn disabling_extensions_keeps_plain_input_and_removes_number_and_time_modes() {
            let cases = [
                case("number", "uusz128", "壹佰贰拾捌", "extension"),
                case("time", "uurqnow", "2026-12-22 10:30:00", "extension"),
                case("plain", "beijing", "北京", "plain"),
            ];
            let enabled = configure_extensions(eval_engine(), Some(ExtensionConfig::default()));
            let disabled = configure_extensions(enabled.clone(), None);
            for incremental in [false, true] {
                let on = evaluate_engine(&enabled, &cases, incremental).unwrap();
                let off = evaluate_engine(&disabled, &cases, incremental).unwrap();
                assert_eq!(on.slices["extension"].recalled, 2);
                assert_eq!(off.slices["extension"].recalled, 0);
                assert_eq!(off.slices["plain"].top1, 1);
                assert!(!off.extensions.emoji_enabled && !off.extensions.symbol_enabled);
            }
        }

        #[test]
        fn worker_spawn_failure_stops_dispatch_and_reports_the_os_error() {
            let next = AtomicUsize::new(0);
            let error = spawn_workers(3, &next, 10, |id| match id {
                0 => Ok(()),
                1 => Err(std::io::Error::other("thread limit")),
                _ => panic!("must stop spawning after a failure"),
            })
            .unwrap_err();
            assert!(error.contains("worker 2") && error.contains("thread limit"));
            assert_eq!(next.load(Ordering::Relaxed), 10);
        }

        #[test]
        fn parallel_workers_restore_fixture_order() {
            let (results, _) =
                run_with_workers(&eval_engine(), None, &[2, 0, 1], 2, |_, index, _| Ok(index))
                    .unwrap();
            assert_eq!(results, [0, 1, 2]);
        }

        #[test]
        fn reports_expose_only_build_time_git_metadata_and_preserve_compound_trace() {
            let report = build_evaluation_report(&eval_engine(), vec![], vec![], false, None);
            let json = serde_json::to_value(report).unwrap();
            let revision = option_env!("YIVACY_HARNESS_REVISION");
            let dirty = option_env!("YIVACY_HARNESS_DIRTY").map(|s| s.parse::<bool>().unwrap());
            assert_eq!(
                json.get("git_revision"),
                revision.map(serde_json::Value::from).as_ref()
            );
            assert_eq!(
                json.get("git_dirty"),
                dirty.map(serde_json::Value::from).as_ref()
            );

            let cases = [case("compound", "beijingxian", "北京西安", "trace")];
            let mut trace = Vec::new();
            evaluate_engine_inner(&eval_engine(), &cases, false, Some(&mut trace)).unwrap();
            let refresh: serde_json::Value = serde_json::from_slice(&trace).unwrap();
            let candidate = refresh["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["text"] == "北京西安")
                .unwrap();
            assert_eq!(candidate["token_lens"], serde_json::json!([2, 2]));
            assert_eq!(
                candidate["reading"],
                serde_json::json!(["bei", "jing", "xi", "an"])
            );
        }

        #[test]
        fn per_case_learning_events_affect_only_their_owning_case() {
            let engine = eval_engine();
            let mut boosted = case("boosted", "beijing", "背景", "learning");
            boosted.learning_events = vec![EvaluationLearningEvent {
                code: "beijing".into(),
                text: "背景".into(),
                token_path: Vec::new(),
                repeat: 3,
                changed_default: true,
                phrase_mode: PhraseLearningMode::FrequencyOnly,
                previous_word: None,
            }];
            let cases = vec![boosted, case("baseline-clean", "beijing", "北京", "base")];

            let report = evaluate_engine(&engine, &cases, true).unwrap();
            assert_eq!(report.total, 2);
            // Learning event overrides baseline default for case 0 while case 1 keeps baseline order.
            assert_eq!(report.results[0].expected_rank, Some(1));
            assert_eq!(report.results[1].expected_rank, Some(1));
            assert_eq!(report.top1, 2);
            assert_eq!(report.correct_commits, 2);

            let full_key_report = evaluate_engine(&engine, &cases, false).unwrap();
            assert!(report.refresh_count > full_key_report.refresh_count);
            assert_eq!(full_key_report.top1, 2);
        }

        #[test]
        fn candidate_fixtures_match_the_authored_contract() {
            let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
            let load = |name: &str| std::fs::read_to_string(fixtures.join(name)).unwrap();
            let regression: Vec<EvaluationCase> =
                serde_json::from_str(&load("semantic-regression.json")).unwrap();
            let calibration: Vec<EvaluationCase> =
                serde_json::from_str(&load("semantic-calibration.json")).unwrap();
            validate_cases(&regression).unwrap();
            validate_cases(&calibration).unwrap();
            assert_eq!(regression.len(), 3704);
            assert_eq!(calibration.len(), 926);

            let check_promotion_fixtures = |cases: &[EvaluationCase]| -> usize {
                let mut count = 0;
                for item in cases
                    .iter()
                    .filter(|item| item.mechanisms.iter().any(|m| m == "phrase-promotion"))
                {
                    count += 1;
                    let empty = UserOverlay::default();
                    assert!(
                        !empty.is_permanent_phrase(&item.code, &item.expected),
                        "{} should not be permanent before learning",
                        item.id
                    );
                    assert!(empty.learned_word_layer().is_none());

                    let immature_repeat = minimum_promotion_repeat(&item.expected) - 1;
                    let pre_mature: Vec<_> = item
                        .learning_events
                        .iter()
                        .cloned()
                        .map(|mut event| {
                            event.repeat = immature_repeat;
                            event
                        })
                        .collect();
                    let pending = build_case_overlay(&pre_mature);
                    assert!(
                        !pending.is_permanent_phrase(&item.code, &item.expected),
                        "{} should remain probationary at repeat={immature_repeat}",
                        item.id
                    );
                    assert!(pending.learned_word_layer().is_none());

                    let promoted = build_case_overlay(&item.learning_events);
                    assert!(
                        promoted.is_permanent_phrase(&item.code, &item.expected),
                        "{} should be permanent after full learning_events",
                        item.id
                    );
                    assert!(promoted.learned_word_layer().is_some());
                }
                count
            };
            assert_eq!(check_promotion_fixtures(&regression), 28);
            assert_eq!(check_promotion_fixtures(&calibration), 7);

            let prediction_regression: Vec<crate::prediction::PredictionCase> =
                serde_json::from_str(&load("prediction-regression.json")).unwrap();
            let prediction_calibration: Vec<crate::prediction::PredictionCase> =
                serde_json::from_str(&load("prediction-calibration.json")).unwrap();
            crate::prediction::validate_prediction_cases(&prediction_regression).unwrap();
            crate::prediction::validate_prediction_cases(&prediction_calibration).unwrap();
            assert_eq!(prediction_regression.len(), 320);
            assert_eq!(prediction_calibration.len(), 80);
        }

        #[test]
        fn phrase_promotion_transitions_permanent_state_and_enables_oov_recall() {
            let engine = Engine::with_dictionary(MemoryDictionary::new([
                DictionaryEntry::from_syllables("假一病", ["jia", "yi", "bing"], 500),
                DictionaryEntry::from_syllables("甲", ["jia"], 10),
                DictionaryEntry::from_syllables("乙", ["yi"], 10),
                DictionaryEntry::from_syllables("丙", ["bing"], 10),
                DictionaryEntry::from_syllables(
                    "假一病定五",
                    ["jia", "yi", "bing", "ding", "wu"],
                    500,
                ),
                DictionaryEntry::from_syllables("丁", ["ding"], 10),
                DictionaryEntry::from_syllables("戊", ["wu"], 10),
            ]));
            let make_event = |code: &str,
                              text: &str,
                              reading: &[&str],
                              repeat: u16,
                              mode: PhraseLearningMode| {
                EvaluationLearningEvent {
                    code: code.into(),
                    text: text.into(),
                    token_path: vec![LearningToken {
                        code: code.into(),
                        text: text.into(),
                        reading: reading.iter().map(|s| (*s).to_owned()).collect(),
                    }],
                    repeat,
                    changed_default: true,
                    phrase_mode: mode,
                    previous_word: None,
                }
            };
            let check_oov = |id: &str,
                             code: &str,
                             text: &str,
                             reading: &[&str],
                             mature_repeat: u16,
                             expected_len: usize| {
                // FrequencyOnly never promotes even above the maturity threshold.
                let freq_overlay = build_case_overlay(&[make_event(
                    code,
                    text,
                    reading,
                    mature_repeat + 2,
                    PhraseLearningMode::FrequencyOnly,
                )]);
                assert!(!freq_overlay.is_permanent_phrase(code, text), "{id}");

                // One event short of maturity stays probationary and out of recall.
                let pending_event = make_event(
                    code,
                    text,
                    reading,
                    mature_repeat - 1,
                    PhraseLearningMode::PromoteWhenMature,
                );
                let pending_overlay = build_case_overlay(std::slice::from_ref(&pending_event));
                assert!(!pending_overlay.is_permanent_phrase(code, text), "{id}");
                assert!(pending_overlay.learned_word_layer().is_none(), "{id}");
                let mut pending_case = case(id, code, text, "personalization");
                pending_case.mechanisms = vec!["phrase-promotion".into()];
                pending_case.learning_events = vec![pending_event];
                let pending_report = evaluate_engine(&engine, &[pending_case], false).unwrap();
                assert_ne!(pending_report.results[0].expected_rank, Some(1), "{id}");

                // Reaching maturity promotes to permanent and recalls as a single learned word.
                let mature_event = make_event(
                    code,
                    text,
                    reading,
                    mature_repeat,
                    PhraseLearningMode::PromoteWhenMature,
                );
                let mature_overlay = build_case_overlay(std::slice::from_ref(&mature_event));
                assert!(mature_overlay.is_permanent_phrase(code, text), "{id}");
                assert!(mature_overlay.learned_word_layer().is_some(), "{id}");
                let mut mature_case = case(id, code, text, "personalization");
                mature_case.mechanisms = vec!["phrase-promotion".into()];
                mature_case.learning_events = vec![mature_event];
                validate_cases(std::slice::from_ref(&mature_case)).unwrap();
                let mut trace = Vec::new();
                let mature_report =
                    evaluate_engine_inner(&engine, &[mature_case], false, Some(&mut trace))
                        .unwrap();
                assert_eq!(mature_report.results[0].expected_rank, Some(1), "{id}");
                assert_eq!(mature_report.correct_commits, 1, "{id}");
                let refresh: serde_json::Value = serde_json::from_slice(&trace).unwrap();
                let candidate = refresh["candidates"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .find(|item| item["text"] == text)
                    .unwrap();
                assert_eq!(
                    candidate["token_lens"],
                    serde_json::json!([expected_len]),
                    "{id}"
                );
            };

            check_oov("short", "jiayibing", "甲乙丙", &["jia", "yi", "bing"], 2, 3);
            check_oov(
                "long",
                "jiayibingdingwu",
                "甲乙丙丁戊",
                &["jia", "yi", "bing", "ding", "wu"],
                3,
                5,
            );
        }

        #[test]
        fn validate_cases_enforces_promote_when_mature_mode_and_readings() {
            let mut base = case("promo", "jiayi", "甲乙", "personalization");
            base.mechanisms = vec!["phrase-promotion".into()];
            base.learning_events = vec![EvaluationLearningEvent {
                code: "jiayi".into(),
                text: "甲乙".into(),
                token_path: vec![LearningToken {
                    code: "jiayi".into(),
                    text: "甲乙".into(),
                    reading: vec!["jia".into(), "yi".into()],
                }],
                repeat: 2,
                changed_default: true,
                phrase_mode: PhraseLearningMode::PromoteWhenMature,
                previous_word: None,
            }];
            assert!(validate_cases(std::slice::from_ref(&base)).is_ok());

            let mut freq_only = base.clone();
            freq_only.learning_events[0].phrase_mode = PhraseLearningMode::FrequencyOnly;
            assert!(validate_cases(&[freq_only]).is_err());

            let mut missing_tokens = base.clone();
            missing_tokens.learning_events[0].token_path.clear();
            assert!(validate_cases(&[missing_tokens]).is_err());

            let mut empty_reading = base.clone();
            empty_reading.learning_events[0].token_path[0]
                .reading
                .clear();
            assert!(validate_cases(&[empty_reading]).is_err());

            let mut mismatched_reading = base.clone();
            mismatched_reading.learning_events[0].token_path[0].reading =
                vec!["jia".into(), "bing".into()];
            assert!(validate_cases(&[mismatched_reading]).is_err());

            let mut empty_token_code = base.clone();
            empty_token_code.learning_events[0].token_path[0]
                .code
                .clear();
            assert!(validate_cases(&[empty_token_code]).is_err());

            let mut mismatched_text = base.clone();
            mismatched_text.learning_events[0].token_path[0].text = "甲丙".into();
            assert!(validate_cases(&[mismatched_text]).is_err());

            let mut whitespace_reading = base.clone();
            whitespace_reading.learning_events[0].token_path[0].reading =
                vec!["jia ".into(), "yi".into()];
            assert!(validate_cases(&[whitespace_reading]).is_err());

            let mut immature_short = base;
            immature_short.learning_events[0].repeat = 1;
            assert!(validate_cases(&[immature_short]).is_err());

            let mut immature_long = case(
                "promo-long",
                "jiayibingdingwu",
                "甲乙丙丁戊",
                "personalization",
            );
            immature_long.mechanisms = vec!["phrase-promotion".into()];
            immature_long.learning_events = vec![EvaluationLearningEvent {
                code: "jiayibingdingwu".into(),
                text: "甲乙丙丁戊".into(),
                token_path: vec![LearningToken {
                    code: "jiayibingdingwu".into(),
                    text: "甲乙丙丁戊".into(),
                    reading: vec![
                        "jia".into(),
                        "yi".into(),
                        "bing".into(),
                        "ding".into(),
                        "wu".into(),
                    ],
                }],
                repeat: 2,
                changed_default: true,
                phrase_mode: PhraseLearningMode::PromoteWhenMature,
                previous_word: None,
            }];
            assert!(validate_cases(std::slice::from_ref(&immature_long)).is_err());
            immature_long.learning_events[0].repeat = 3;
            assert!(validate_cases(&[immature_long]).is_ok());

            let mut pair_left = case("pair-left", "xian", "西安", "context-word");
            pair_left.context = "我们准备去".into();
            pair_left.pair = Some("pair-tag-mismatch".into());
            let mut pair_right = case("pair-right", "xian", "先", "context-sentence");
            pair_right.context = "请你等一下".into();
            pair_right.pair = Some("pair-tag-mismatch".into());
            assert!(validate_cases(&[pair_left, pair_right]).is_err());
        }

        #[test]
        fn host_context_cases_report_new_metadata_slices() {
            let mut seeded = case("host", "xian", "西安", "context-word");
            seeded.context = "我们准备去".into();
            seeded.context_kind = ContextKind::Host;
            seeded.domain = "travel".into();
            seeded.mechanisms = vec!["rerank-contextual".into(), "host-context".into()];

            let report = evaluate_engine(&eval_engine(), &[seeded], false).unwrap();
            let result = &report.results[0];
            assert!(result.replay_passed);
            assert_eq!(result.expected_rank, Some(1));
            assert_eq!(result.context_source, "host");
            assert!(report.context_source_slices.contains_key("host"));
            assert!(report.domain_slices.contains_key("travel"));
            assert!(report.mechanism_slices.contains_key("rerank-contextual"));
        }

        #[test]
        fn replay_selects_the_intended_non_default_context() {
            let mut seeded = case("seeded", "xian", "西安", "context");
            seeded.before = vec![
                ReplayStep::Type {
                    code: "beijing".into(),
                },
                ReplayStep::Select {
                    text: "背景".into(),
                    expected: Some("背景".into()),
                },
            ];

            let report = evaluate_engine(&eval_engine(), &[seeded], true).unwrap();
            assert_eq!(report.total, 1);
            let result = &report.results[0];
            assert!(result.replay_passed);
            assert_eq!(result.replay[0].actual_commit.as_deref(), Some("背景"));
            assert_eq!(result.expected_rank, Some(1));
        }

        #[test]
        fn replay_handles_backspace_and_partial_select_before_commit() {
            let mut seeded = case("partial", "xian", "西安", "session");
            seeded.before = vec![
                ReplayStep::Type {
                    code: "beijingx".into(),
                },
                ReplayStep::Backspace,
                ReplayStep::Type {
                    code: "xian".into(),
                },
                ReplayStep::Select {
                    text: "北京".into(),
                    expected: None,
                },
                ReplayStep::Commit {
                    expected: "北京西安".into(),
                },
            ];

            let report = evaluate_engine(&eval_engine(), &[seeded], true).unwrap();
            let result = &report.results[0];
            assert!(result.replay_passed);
            assert_eq!(result.replay[0].actual_commit, None);
            assert_eq!(result.replay[1].actual_commit.as_deref(), Some("北京西安"));
            assert_eq!(result.expected_rank, Some(1));
        }
    };

    (prediction) => {
        use super::*;
        use crate::evaluation::EvaluationLearningEvent;
        use yivacy_engine::{Engine, MemoryDictionary};

        fn learned_case(events: Vec<EvaluationLearningEvent>) -> PredictionCase {
            PredictionCase {
                id: "p1".into(),
                tag: "prediction-learned".into(),
                domain: "daily-chat".into(),
                mechanisms: vec!["learned-bigram".into()],
                mode: PredictionMode::Learned,
                left_context: "我想打开".into(),
                expected: "设置".into(),
                top_k: 5,
                learning_events: events,
            }
        }

        fn bigram_event(previous: &str, text: &str, repeat: u16) -> EvaluationLearningEvent {
            EvaluationLearningEvent {
                code: "shezhi".into(),
                text: text.into(),
                token_path: Vec::new(),
                repeat,
                changed_default: false,
                phrase_mode: yivacy_engine::PhraseLearningMode::FrequencyOnly,
                previous_word: Some(previous.into()),
            }
        }

        #[test]
        fn learned_prediction_ranks_suffix_bigrams_and_slices() {
            let engine = Engine::with_dictionary(MemoryDictionary::default());
            let cases = vec![learned_case(vec![
                bigram_event("打开", "文件", 1),
                bigram_event("打开", "设置", 2),
            ])];
            validate_prediction_cases(&cases).unwrap();
            let (results, times) = run_prediction_cases(&engine, None, &cases).unwrap();
            assert_eq!(results[0].expected_rank, Some(1));
            assert_eq!(
                results[0].predictions.first().map(String::as_str),
                Some("设置")
            );
            let report = build_prediction_report(engine.dictionary_size(), results, times);
            assert_eq!(report.total, 1);
            assert_eq!(report.top1, 1);
            assert_eq!(report.mrr, 1.0);
            assert!(report.slices.contains_key("prediction-learned"));
            assert!(report.domain_slices.contains_key("daily-chat"));
            assert!(report.mechanism_slices.contains_key("learned-bigram"));
        }

        #[test]
        fn prediction_requires_a_learnable_target_at_the_longest_matching_suffix() {
            for mode in [PredictionMode::Learned, PredictionMode::Fusion] {
                for events in [
                    vec![bigram_event("关闭", "设置", 1)],
                    vec![bigram_event("打开", "文件", 1)],
                    vec![bigram_event("打开", "设置", 0)],
                    vec![bigram_event("", "设置", 1)],
                    vec![
                        bigram_event("开", "设置", 1),
                        bigram_event("打开", "文件", 1),
                    ],
                ] {
                    let mut case = learned_case(events);
                    case.mode = mode;
                    assert!(validate_prediction_cases(&[case]).is_err());
                }
                let mut case = learned_case(vec![
                    bigram_event("关闭", "设置", 1),
                    bigram_event("打开", "设置", 1),
                ]);
                case.mode = mode;
                validate_prediction_cases(&[case]).unwrap();
            }
        }

        #[test]
        fn prediction_validation_requires_events_and_bounds_top_k() {
            let mut missing_events = learned_case(Vec::new());
            assert!(validate_prediction_cases(&[missing_events.clone()]).is_err());
            missing_events.mode = PredictionMode::Neural;
            missing_events.top_k = 0;
            assert!(validate_prediction_cases(&[missing_events]).is_err());
            let mut neural = learned_case(Vec::new());
            neural.mode = PredictionMode::Neural;
            assert!(validate_prediction_cases(&[neural]).is_ok());
        }
    };
}

pub(crate) use yivacy_tests;
