//! Deterministic JSON script runner for portable and Windows TSF harnesses.

use serde::{Deserialize, Serialize};
use std::path::Path;
use yivacy_runtime::Engine;
use yivacy_tsf::{action_for_key, consumes, TsfAction, TsfKeyEvent};
use yivacy_types::{Action, HandleResult, Snapshot, YivacyError};

/// Versioned fixture script. Each action may include the revision it observed.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct HarnessScript {
    /// Built-in profile id.
    pub profile: String,
    /// Ordered actions. Each item is a JSON object matching a tagged `Action` variant.
    #[serde(default)]
    pub actions: Vec<ScriptedAction>,
}

/// One structured action and optional explicit snapshot revision.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ScriptedAction {
    /// Action applied to the session.
    pub action: Action,
    /// Optional fixed revision used to exercise stale-snapshot behavior.
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

/// Per-action event emitted by a script run.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct HarnessEvent {
    /// Snapshot produced by the action.
    pub snapshot: Snapshot,
    /// Commit event produced by this action, if any.
    pub committed: Option<yivacy_types::CommitResult>,
}

/// Complete, stable JSON-compatible harness output.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct HarnessReport {
    /// Script profile.
    pub profile: String,
    /// Ordered per-action event sequence.
    pub events: Vec<HarnessEvent>,
    /// Final session snapshot.
    pub final_snapshot: Snapshot,
}

/// Versioned host-key script for exercising the TSF bridge without a GUI host.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TsfHarnessScript {
    pub profile: String,
    #[serde(default)]
    pub actions: Vec<TsfScriptedAction>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TsfScriptedAction {
    pub key: TsfKeyEvent,
    #[serde(default)]
    pub expected_revision: Option<u64>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct TsfHarnessEvent {
    pub consumed: bool,
    pub snapshot: Snapshot,
    pub committed: Option<yivacy_types::CommitResult>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct TsfHarnessReport {
    pub profile: String,
    pub events: Vec<TsfHarnessEvent>,
    pub final_snapshot: Snapshot,
}

/// Executes one parsed fixture against the built-in deterministic engine.
pub fn run(script: HarnessScript) -> Result<HarnessReport, YivacyError> {
    let mut session = Engine::new().new_session(&script.profile)?;
    let profile = script.profile;
    let mut events = Vec::with_capacity(script.actions.len());
    for scripted_action in script.actions {
        let expected_revision = scripted_action
            .expected_revision
            .unwrap_or(session.snapshot().revision);
        let HandleResult {
            snapshot,
            committed,
        } = session.handle(expected_revision, scripted_action.action)?;
        events.push(HarnessEvent {
            snapshot,
            committed,
        });
    }
    Ok(HarnessReport {
        profile,
        events,
        final_snapshot: session.snapshot().clone(),
    })
}

/// Parses and runs a JSON script file without writing user input to any log.
pub fn run_file(path: &Path) -> Result<HarnessReport, Box<dyn std::error::Error>> {
    let contents = std::fs::read_to_string(path)?;
    let script: HarnessScript = serde_json::from_str(&contents)?;
    Ok(run(script)?)
}

/// Executes a host-key script through the same key policy the Windows sink uses,
/// driving a real runtime session so the deterministic result does not depend on
/// the backend process being available.
pub fn run_tsf(script: TsfHarnessScript) -> Result<TsfHarnessReport, YivacyError> {
    let engine = Engine::new();
    let mut session = engine.new_session(&script.profile)?;
    let profile = script.profile;
    let mut events = Vec::with_capacity(script.actions.len());
    for scripted_action in script.actions {
        let expected_revision = scripted_action
            .expected_revision
            .unwrap_or(session.snapshot().revision);
        let action = action_for_key(scripted_action.key);
        let consumed =
            action.is_some_and(|action| consumes(action, !session.snapshot().preedit.is_empty()));
        let (snapshot, committed) = match action.filter(|_| consumed) {
            Some(action) => {
                let result = session.handle(expected_revision, runtime_action(action))?;
                (result.snapshot, result.committed)
            }
            None => (session.snapshot().clone(), None),
        };
        events.push(TsfHarnessEvent {
            consumed,
            snapshot,
            committed,
        });
    }
    Ok(TsfHarnessReport {
        profile,
        events,
        final_snapshot: session.snapshot().clone(),
    })
}

/// Maps one bridge action onto the runtime action model.
fn runtime_action(action: TsfAction) -> Action {
    match action {
        TsfAction::Key(stroke) => Action::Key(yivacy_types::KeyStroke {
            virtual_key: stroke.virtual_key,
            unicode: stroke.unicode,
            modifiers: yivacy_types::Modifiers(stroke.modifiers.0),
            timestamp_ms: stroke.timestamp_ms,
        }),
        TsfAction::Backspace => Action::Backspace,
        TsfAction::Delete => Action::Delete,
        TsfAction::Commit => Action::Commit,
        TsfAction::Cancel => Action::Cancel,
        TsfAction::Page { delta } => Action::Page { delta },
        TsfAction::SelectCandidate { ordinal } => Action::SelectCandidate { ordinal },
    }
}

pub fn run_tsf_file(path: &Path) -> Result<TsfHarnessReport, Box<dyn std::error::Error>> {
    let contents = std::fs::read_to_string(path)?;
    let script: TsfHarnessScript = serde_json::from_str(&contents)?;
    Ok(run_tsf(script)?)
}

#[cfg(test)]
mod tests {
    use super::{run, run_tsf, HarnessScript, ScriptedAction, TsfHarnessScript, TsfScriptedAction};
    use serde::Deserialize;
    use yivacy_tsf::{virtual_key, TsfKeyEvent};
    use yivacy_types::{Action, KeyStroke, SnapshotStatus};

    fn key(ch: char) -> ScriptedAction {
        ScriptedAction {
            action: Action::Key(KeyStroke::text(ch)),
            expected_revision: None,
        }
    }

    #[test]
    fn scripted_key_sequence_matches_golden_candidate_and_commit() {
        let mut actions: Vec<_> = "shurufa".chars().map(key).collect();
        actions.push(ScriptedAction {
            action: Action::Commit,
            expected_revision: None,
        });
        let report = run(HarnessScript {
            profile: "pinyin".into(),
            actions,
        })
        .expect("harness should run");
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
            profile: "pinyin".into(),
            actions: Vec::new(),
        })
        .expect("empty harness should run");
        assert_eq!(report.events.len(), 0);
        assert_eq!(report.final_snapshot.status, SnapshotStatus::Idle);
        assert_eq!(report.final_snapshot.revision, 0);
    }

    #[test]
    fn structured_actions_can_pin_stale_revisions() {
        let report = run(HarnessScript {
            profile: "pinyin".into(),
            actions: vec![
                key('s'),
                ScriptedAction {
                    action: Action::Backspace,
                    expected_revision: Some(0),
                },
            ],
        });
        assert!(report.is_err());
    }

    #[test]
    fn tsf_script_reports_consumption_and_commit_without_host_text() {
        let mut actions = ['s', 'h', 'u']
            .into_iter()
            .map(|unicode| TsfScriptedAction {
                key: TsfKeyEvent::text(unicode),
                expected_revision: None,
            })
            .collect::<Vec<_>>();
        actions.push(TsfScriptedAction {
            key: TsfKeyEvent {
                virtual_key: b'2' as u16,
                ..TsfKeyEvent::default()
            },
            expected_revision: None,
        });
        actions.push(TsfScriptedAction {
            key: TsfKeyEvent {
                virtual_key: virtual_key::ENTER,
                ..TsfKeyEvent::default()
            },
            expected_revision: None,
        });
        let report = run_tsf(TsfHarnessScript {
            profile: "pinyin".to_owned(),
            actions,
        })
        .expect("TSF script should run");
        assert!(report.events.iter().all(|event| event.consumed));
        assert_eq!(
            report
                .events
                .last()
                .and_then(|event| event.committed.as_ref())
                .map(|commit| commit.text.as_str()),
            Some("数")
        );
        assert_eq!(report.final_snapshot.preedit, "");
    }

    #[test]
    fn golden_fixture_matches_final_snapshot_contract() {
        #[derive(Deserialize)]
        struct Expected {
            profile: String,
            revision: u64,
            preedit: String,
            cursor_utf16: u32,
            segments: Vec<yivacy_types::Segment>,
            candidates: Vec<yivacy_types::Candidate>,
            page_index: u16,
            page_count: u16,
            status: yivacy_types::SnapshotStatus,
            committed: Option<yivacy_types::CommitResult>,
        }

        let script: HarnessScript =
            serde_json::from_str(include_str!("../../../tests/fixtures/golden.json"))
                .expect("golden script should parse");
        let expected: Expected =
            serde_json::from_str(include_str!("../../../tests/fixtures/golden.expected.json"))
                .expect("golden expectation should parse");
        let report = run(script).expect("golden script should run");
        let snapshot = report.final_snapshot;
        assert_eq!(report.profile, expected.profile);
        assert_eq!(snapshot.revision, expected.revision);
        assert_eq!(snapshot.preedit, expected.preedit);
        assert_eq!(snapshot.cursor_utf16, expected.cursor_utf16);
        assert_eq!(snapshot.segments, expected.segments);
        assert_eq!(snapshot.candidates, expected.candidates);
        assert_eq!(snapshot.page_index, expected.page_index);
        assert_eq!(snapshot.page_count, expected.page_count);
        assert_eq!(snapshot.status, expected.status);
        assert_eq!(snapshot.committed, expected.committed);
    }
}
