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

        #[test]
        fn report_serializes_only_build_time_git_metadata() {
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
        }
        #[test]
        fn refresh_trace_preserves_compound_path_and_reading() {
            let cases = [EvaluationCase {
                id: "compound".into(),
                code: "beijingxian".into(),
                expected: "北京西安".into(),
                tag: "trace".into(),
                learning_events: Vec::new(),
                before: Vec::new(),
                context: String::new(),
                pair: None,
            }];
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
            let cases = vec![
                EvaluationCase {
                    id: "boosted".into(),
                    code: "beijing".into(),
                    expected: "背景".into(),
                    tag: "learning".into(),
                    learning_events: vec![EvaluationLearningEvent {
                        code: "beijing".into(),
                        text: "背景".into(),
                        token_path: Vec::new(),
                        repeat: 3,
                        changed_default: true,
                    }],
                    before: Vec::new(),
                    context: String::new(),
                    pair: None,
                },
                EvaluationCase {
                    id: "baseline-clean".into(),
                    code: "beijing".into(),
                    expected: "北京".into(),
                    tag: "base".into(),
                    learning_events: Vec::new(),
                    before: Vec::new(),
                    context: String::new(),
                    pair: None,
                },
            ];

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
        fn semantic_fixtures_have_valid_pairs_and_disjoint_targets() {
            let regression: Vec<EvaluationCase> = serde_json::from_str(include_str!(
                "../../../tests/fixtures/semantic-regression.json"
            ))
            .unwrap();
            let calibration: Vec<EvaluationCase> = serde_json::from_str(include_str!(
                "../../../tests/fixtures/semantic-calibration.json"
            ))
            .unwrap();

            validate_cases(&regression).unwrap();
            validate_cases(&calibration).unwrap();

            let regression_targets: std::collections::BTreeSet<_> =
                regression.iter().map(|case| &case.expected).collect();
            assert!(calibration
                .iter()
                .all(|case| !regression_targets.contains(&case.expected)));
        }

        #[test]
        fn replay_selects_the_intended_non_default_context() {
            let engine = eval_engine();
            let cases = vec![EvaluationCase {
                id: "seeded".into(),
                code: "xian".into(),
                expected: "西安".into(),
                tag: "context".into(),
                learning_events: Vec::new(),
                before: vec![
                    ReplayStep::Type {
                        code: "beijing".into(),
                    },
                    ReplayStep::Select {
                        text: "背景".into(),
                        expected: Some("背景".into()),
                    },
                ],
                context: String::new(),
                pair: None,
            }];

            let report = evaluate_engine(&engine, &cases, true).unwrap();
            assert_eq!(report.total, 1);
            let result = &report.results[0];
            assert!(result.replay_passed);
            assert_eq!(result.replay[0].actual_commit.as_deref(), Some("背景"));
            assert_eq!(result.expected_rank, Some(1));
        }
    };
}

pub(crate) use yivacy_tests;
