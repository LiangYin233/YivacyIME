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
            assert_eq!(regression.len(), 3680);
            assert_eq!(calibration.len(), 920);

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
