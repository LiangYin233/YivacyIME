//! Deterministic JSON script runner for portable and Windows TSF harnesses.

use serde::{Deserialize, Serialize};
use std::path::Path;
use yivacy_runtime::Engine;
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

#[cfg(test)]
mod tests {
    use super::{run, HarnessScript, ScriptedAction};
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
}
