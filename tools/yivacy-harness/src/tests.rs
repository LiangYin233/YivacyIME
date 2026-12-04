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
                    prior_commits: Vec::new(),
                },
                EvaluationCase {
                    id: "baseline-clean".into(),
                    code: "beijing".into(),
                    expected: "北京".into(),
                    tag: "base".into(),
                    learning_events: Vec::new(),
                    prior_commits: Vec::new(),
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
        fn prior_commits_seed_the_session_before_the_case_input() {
            let engine = eval_engine();
            let cases = vec![EvaluationCase {
                id: "seeded".into(),
                code: "xian".into(),
                expected: "西安".into(),
                tag: "context".into(),
                learning_events: Vec::new(),
                prior_commits: vec!["beijing".into()],
            }];

            let report = evaluate_engine(&engine, &cases, true).unwrap();
            assert_eq!(report.total, 1);
            assert_eq!(report.results[0].expected_rank, Some(1));
        }
    };
}

pub(crate) use yivacy_tests;
