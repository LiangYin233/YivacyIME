use super::{run, run_tsf, HarnessScript, ScriptedAction, TsfHarnessScript, TsfScriptedAction};
use serde::Deserialize;
use yivacy_engine::{Action, Candidate, CommitResult, KeyStroke, Segment, SnapshotStatus};
use yivacy_tsf::{virtual_key, TsfKeyEvent};

#[test]
fn decoder_fixtures_have_fixed_sizes_and_disjoint_texts_and_codes() {
    use super::evaluation::EvaluationCase;
    use std::collections::BTreeSet;
    let sources: serde_json::Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/decoder-current-events.json"
    ))
    .unwrap();
    let mut ids = BTreeSet::new();
    let mut texts = BTreeSet::new();
    let mut codes = BTreeSet::new();
    let mut single_character_total = 0;
    for (fixture, count, topical_count, single_character_count) in [
        (
            include_str!("../../../tests/fixtures/decoder-1000.json"),
            1000,
            100,
            50,
        ),
        (
            include_str!("../../../tests/fixtures/decoder-calibration-100.json"),
            100,
            25,
            10,
        ),
        (
            include_str!("../../../tests/fixtures/decoder-sentence-calibration.json"),
            12,
            8,
            0,
        ),
    ] {
        let cases: Vec<EvaluationCase> = serde_json::from_str(fixture).unwrap();
        assert_eq!(cases.len(), count);
        let single_characters = cases
            .iter()
            .filter(|case| case.expected.chars().count() == 1)
            .count();
        assert_eq!(single_characters, single_character_count);
        single_character_total += single_characters;
        for case in cases {
            assert!(ids.insert(case.id));
            assert!(texts.insert(case.expected));
            assert!(codes.insert(case.code));
        }
        let rows: Vec<serde_json::Value> = serde_json::from_str(fixture).unwrap();
        let topical: Vec<_> = rows
            .iter()
            .filter(|row| row.get("source").is_some())
            .collect();
        assert_eq!(topical.len(), topical_count);
        for row in topical {
            let source = &sources["sources"][row["source"].as_str().unwrap()];
            assert!(source["url"].as_str().unwrap().starts_with("https://"));
            assert!(row["tag"]
                .as_str()
                .unwrap()
                .contains(source["kind"].as_str().unwrap()));
        }
    }
    assert!(single_character_total <= 200);
    let sentences: Vec<serde_json::Value> = serde_json::from_str(include_str!(
        "../../../tests/fixtures/decoder-sentences.json"
    ))
    .unwrap();
    let regression: Vec<serde_json::Value> =
        serde_json::from_str(include_str!("../../../tests/fixtures/decoder-1000.json")).unwrap();
    assert_eq!(sentences.len(), 70);
    for sentence in sentences {
        assert!(regression.contains(&sentence));
    }
}

#[test]
fn real_pack_evaluation_counts_complete_matches_and_commit_results() {
    use super::evaluation::{evaluate_engine, EvaluationCase};
    use yivacy_engine::{DictionaryEntry, Engine, MemoryDictionary};
    let engine = Engine::with_dictionary(MemoryDictionary::new([
        DictionaryEntry::from_syllables("书", ["shu"], 10_000),
        DictionaryEntry::from_syllables("树", ["shu"], 8_000),
    ]))
    .with_max_correction_edits(0);
    let cases = [
        EvaluationCase {
            id: "preferred".into(),
            code: "shu".into(),
            expected: "书".into(),
            tag: "homophone".into(),
            learning_events: Vec::new(),
        },
        EvaluationCase {
            id: "missing".into(),
            code: "shu".into(),
            expected: "不存在".into(),
            tag: "recall".into(),
            learning_events: Vec::new(),
        },
        EvaluationCase {
            id: "single-final".into(),
            code: "a".into(),
            expected: "啊".into(),
            tag: "single-final".into(),
            learning_events: Vec::new(),
        },
        EvaluationCase {
            id: "multisyllable".into(),
            code: "nihao".into(),
            expected: "你好".into(),
            tag: "multisyllable".into(),
            learning_events: Vec::new(),
        },
    ];
    let report = evaluate_engine(&engine, &cases, false).unwrap();
    assert_eq!(
        (
            report.total,
            report.top1,
            report.recalled,
            report.correct_commits
        ),
        (4, 1, 1, 1)
    );
    #[cfg(feature = "benchmark-timings")]
    {
        let timings = report
            .stage_timings
            .as_ref()
            .expect("timings feature is enabled");
        assert_eq!(timings.decode_beam.sample_count, report.refresh_count);
        let nested_total: f64 = timings
            .beam
            .values()
            .map(|stage| {
                assert_eq!(stage.sample_count, report.refresh_count);
                stage.total_ms
            })
            .sum();
        assert!((nested_total - timings.decode_beam.total_ms).abs() < 0.000_001);
        let total: f64 = [
            &timings.analysis,
            &timings.segments,
            &timings.exact_candidates,
            &timings.direct_texts,
            &timings.decode_beam,
            &timings.abbreviation,
            &timings.prefix_recall,
            &timings.prefix_unit_candidates,
            &timings.classification,
            &timings.decoded_merge,
            &timings.learning_paths,
            &timings.final_merge,
            &timings.cleanup,
            &timings.snapshot,
            &timings.other,
        ]
        .into_iter()
        .map(|stage| {
            assert_eq!(stage.sample_count, report.refresh_count);
            stage.total_ms
        })
        .sum();
        assert!(
            total
                <= report
                    .results
                    .iter()
                    .map(|case| case.elapsed_ms)
                    .sum::<f64>()
        );
        assert!(timings.work["beam_prepared_rows"].total > 0);
        assert!(timings
            .work
            .values()
            .all(|count| count.max_per_refresh <= count.total));
    }
    let incremental = evaluate_engine(&engine, &cases[..1], true).unwrap();
    assert_eq!(incremental.refresh_count, 3);
    assert_eq!(incremental.results[0].expected_rank, Some(1));
}

#[test]
fn case_learning_events_use_an_isolated_user_overlay_snapshot() {
    use super::evaluation::{
        evaluate_engine, EvaluationCase, EvaluationLearningEvent, EvaluationLearningToken,
    };
    use yivacy_engine::{DictionaryEntry, Engine, MemoryDictionary};

    let engine = Engine::with_dictionary(MemoryDictionary::new([
        DictionaryEntry::from_syllables("你", ["ni"], 100),
        DictionaryEntry::from_syllables("泥", ["ni"], 100),
        DictionaryEntry::from_syllables("好", ["hao"], 100),
        DictionaryEntry::from_syllables("号", ["hao"], 100),
    ]))
    .with_max_correction_edits(0);
    let baseline = EvaluationCase {
        id: "baseline".into(),
        code: "nihao".into(),
        expected: "你好".into(),
        tag: "clean".into(),
        learning_events: Vec::new(),
    };
    let trained = EvaluationCase {
        id: "trained".into(),
        code: "nihao".into(),
        expected: "你好".into(),
        tag: "learned".into(),
        learning_events: vec![EvaluationLearningEvent {
            code: "nihao".into(),
            text: "你好".into(),
            token_path: vec![
                EvaluationLearningToken {
                    code: "ni".into(),
                    text: "你".into(),
                    reading: vec!["ni".into()],
                },
                EvaluationLearningToken {
                    code: "hao".into(),
                    text: "好".into(),
                    reading: vec!["hao".into()],
                },
            ],
            repeat: 3,
            changed_default: true,
        }],
    };
    let baseline_after_training = EvaluationCase {
        id: "baseline-after-training".into(),
        ..baseline.clone()
    };
    let cases = [baseline, trained, baseline_after_training];

    for incremental in [false, true] {
        let report = evaluate_engine(&engine, &cases, incremental).unwrap();
        let expected_score = |index: usize| {
            report.results[index]
                .candidates
                .iter()
                .find(|candidate| candidate.text == "你好" && candidate.consumed_code_len == 5)
                .expect("the complete expected candidate should be present")
                .score_q16
        };
        let baseline_rank = report.results[0]
            .expected_rank
            .expect("the expected output should be recalled");
        let learned_rank = report.results[1]
            .expected_rank
            .expect("the learned expected output should be recalled");
        assert!(learned_rank < baseline_rank);
        assert!(expected_score(1) > expected_score(0));
        assert_eq!(report.results[2].expected_rank, Some(baseline_rank));
        assert_eq!(expected_score(2), expected_score(0));
    }
}

#[test]
fn evaluation_case_defaults_optional_fields() {
    use super::evaluation::EvaluationCase;

    let case: EvaluationCase =
        serde_json::from_str(r#"{"id":"minimal","code":"shi","expected":"是"}"#)
            .expect("required case fields should parse");
    assert!(case.tag.is_empty());
    assert!(case.learning_events.is_empty());
}

fn key(ch: char) -> ScriptedAction {
    ScriptedAction {
        action: Action::Key(KeyStroke::text(ch)),
    }
}

/// Types one lowercase code through the host-key policy.
fn tsf_keys(code: &str) -> Vec<TsfScriptedAction> {
    code.chars()
        .map(|unicode| TsfScriptedAction {
            key: TsfKeyEvent {
                virtual_key: unicode.to_ascii_uppercase() as u16,
                ..TsfKeyEvent::text(unicode)
            },
        })
        .collect()
}

#[test]
fn scripted_key_sequence_matches_golden_candidate_and_commit() {
    let mut actions: Vec<_> = "shurufa".chars().map(key).collect();
    actions.push(ScriptedAction {
        action: Action::Commit,
    });
    let report = run(HarnessScript { actions }).expect("harness should run");
    assert_eq!(report.final_snapshot.preedit, "");
    assert_eq!(report.final_snapshot.status, SnapshotStatus::Idle);
    assert_eq!(
        report
            .events
            .last()
            .and_then(|event| event.committed.as_ref())
            .map(|commit| commit.text.as_str()),
        Some("输入法")
    );
}

#[test]
fn empty_script_has_a_deterministic_idle_snapshot() {
    let report = run(HarnessScript {
        actions: Vec::new(),
    })
    .expect("empty harness should run");
    assert_eq!(report.events.len(), 0);
    assert_eq!(report.final_snapshot.status, SnapshotStatus::Idle);
    assert_eq!(report.final_snapshot.preedit, "");
}

#[test]
fn structured_actions_apply_to_the_current_session_in_order() {
    let report = run(HarnessScript {
        actions: vec![
            key('s'),
            ScriptedAction {
                action: Action::Backspace,
            },
        ],
    });
    let report = report.expect("ordered actions should be accepted");
    assert_eq!(report.final_snapshot.preedit, "");
}

#[test]
fn tsf_script_puts_a_numbered_candidate_on_screen() {
    let mut actions = tsf_keys("shu");
    actions.push(TsfScriptedAction {
        key: TsfKeyEvent {
            virtual_key: b'2' as u16,
            ..TsfKeyEvent::default()
        },
    });
    // A digit the page does not number is host text, not a pick.
    actions.push(TsfScriptedAction {
        key: TsfKeyEvent {
            virtual_key: b'0' as u16,
            ..TsfKeyEvent::default()
        },
    });
    let report = run_tsf(TsfHarnessScript { actions }).expect("TSF script should run");
    assert!(report.events.iter().take(4).all(|event| event.consumed));
    assert_eq!(
        report.events[3]
            .committed
            .as_ref()
            .map(|commit| commit.text.as_str()),
        Some("数"),
        "a number key commits the candidate it numbers"
    );
    assert_eq!(
        report.events[3].snapshot.committed, report.events[3].committed,
        "the event snapshot retains the number-key commit"
    );
    assert!(
        !report.events[4].consumed,
        "an unnumbered digit belongs to the host"
    );
    assert_eq!(report.final_snapshot.preedit, "");
    assert_eq!(report.final_snapshot.status, SnapshotStatus::Idle);
}

#[test]
fn tsf_script_commits_the_candidate_the_arrows_pick() {
    let mut actions = tsf_keys("shu");
    actions.push(TsfScriptedAction {
        key: TsfKeyEvent {
            virtual_key: virtual_key::DOWN,
            ..TsfKeyEvent::default()
        },
    });
    actions.push(TsfScriptedAction {
        key: TsfKeyEvent {
            virtual_key: virtual_key::ENTER,
            ..TsfKeyEvent::default()
        },
    });
    let report = run_tsf(TsfHarnessScript { actions }).expect("TSF script should run");
    assert!(report.events.iter().all(|event| event.consumed));
    assert!(
        report.events[3].consumed,
        "the arrow is claimed as navigation"
    );
    assert_eq!(report.events[3].snapshot.preedit, "shu");
    assert_eq!(
        report
            .events
            .last()
            .and_then(|event| event.committed.as_ref())
            .map(|commit| commit.text.as_str()),
        Some("数"),
        "Enter commits the candidate the arrows picked"
    );
    let enter_event = report.events.last().expect("the Enter event");
    assert_eq!(
        enter_event.snapshot.committed, enter_event.committed,
        "the event snapshot retains the Enter commit"
    );
    assert_eq!(report.final_snapshot.preedit, "");
}

#[test]
fn tsf_script_ends_the_composition_for_an_explicit_passthrough_text_mapping() {
    let mut actions = tsf_keys("shu");
    actions.push(TsfScriptedAction {
        key: TsfKeyEvent {
            virtual_key: 0xbb,
            ..TsfKeyEvent::default()
        },
    });
    let report = run_tsf(TsfHarnessScript { actions }).expect("TSF script should run");
    assert!(!report.events.last().expect("an event").consumed);
    assert_eq!(
        report
            .events
            .last()
            .and_then(|event| event.committed.as_ref())
            .map(|commit| commit.text.as_str()),
        Some("shu"),
        "a text key ends composition by committing the pending pre-edit"
    );
    assert_eq!(report.final_snapshot.status, SnapshotStatus::Idle);
    assert_eq!(report.final_snapshot.preedit, "");
}

#[test]
fn the_checked_in_tsf_fixture_reports_both_commit_routes() {
    // Pin the sequence used by the documented TSF harness smoke.
    let script: TsfHarnessScript =
        serde_json::from_str(include_str!("../../../tests/fixtures/tsf-basic.json"))
            .expect("the fixture parses");
    let report = run_tsf(script).expect("the fixture runs");
    let committed: Vec<&str> = report
        .events
        .iter()
        .filter_map(|event| event.committed.as_ref())
        .map(|commit| commit.text.as_str())
        .collect();
    assert_eq!(
        committed,
        vec!["数", "数"],
        "the fixture commits through the number key and through the arrows plus Enter"
    );
    assert!(report.events.iter().all(|event| event.consumed));
    assert_eq!(report.final_snapshot.preedit, "");
    assert_eq!(report.final_snapshot.status, SnapshotStatus::Idle);
}

#[test]
fn tsf_script_keeps_letters_of_a_caps_locked_page_in_the_composition() {
    let mut actions = tsf_keys("shu");
    actions.push(TsfScriptedAction {
        key: TsfKeyEvent {
            virtual_key: b'A' as u16,
            unicode: Some('A'),
            caps_lock: true,
            ..TsfKeyEvent::default()
        },
    });
    let report = run_tsf(TsfHarnessScript { actions }).expect("TSF script should run");
    assert!(
        report.events.last().expect("an event").consumed,
        "caps mode keeps feeding an open composition"
    );
    assert_eq!(report.final_snapshot.preedit, "shua");
}

#[test]
fn golden_fixture_matches_final_snapshot_contract() {
    #[derive(Deserialize)]
    struct Expected {
        preedit: String,
        cursor_utf16: u32,
        segments: Vec<Segment>,
        candidates: Vec<Candidate>,
        status: SnapshotStatus,
        committed: Option<CommitResult>,
    }

    let script: HarnessScript =
        serde_json::from_str(include_str!("../../../tests/fixtures/golden.json"))
            .expect("golden script should parse");
    let expected: Expected =
        serde_json::from_str(include_str!("../../../tests/fixtures/golden.expected.json"))
            .expect("golden expectation should parse");
    let report = run(script).expect("golden script should run");
    let snapshot = report.final_snapshot;
    assert_eq!(snapshot.preedit, expected.preedit);
    assert_eq!(snapshot.cursor_utf16, expected.cursor_utf16);
    assert_eq!(snapshot.segments, expected.segments);
    assert_eq!(snapshot.candidates, expected.candidates);
    assert_eq!(snapshot.status, expected.status);
    assert_eq!(snapshot.committed, expected.committed);
}
