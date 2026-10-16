use super::{run, run_tsf, HarnessScript, ScriptedAction, TsfHarnessScript, TsfScriptedAction};
use serde::Deserialize;
use yivacy_engine::{Action, Candidate, CommitResult, KeyStroke, Segment, SnapshotStatus};
use yivacy_tsf::{virtual_key, TsfKeyEvent};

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
        },
        EvaluationCase {
            id: "missing".into(),
            code: "shu".into(),
            expected: "不存在".into(),
            tag: "recall".into(),
        },
        EvaluationCase {
            id: "single-final".into(),
            code: "a".into(),
            expected: "啊".into(),
            tag: "single-final".into(),
        },
        EvaluationCase {
            id: "multisyllable".into(),
            code: "nihao".into(),
            expected: "你好".into(),
            tag: "multisyllable".into(),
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
        assert_eq!(timings.normal_beam.sample_count, report.refresh_count);
        assert_eq!(timings.correction_beam.sample_count, 1);
    }
    let incremental = evaluate_engine(&engine, &cases[..1], true).unwrap();
    assert_eq!(incremental.refresh_count, 3);
    assert_eq!(incremental.results[0].expected_rank, Some(1));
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
fn tsf_script_ends_the_composition_for_an_unmapped_text_key() {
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
