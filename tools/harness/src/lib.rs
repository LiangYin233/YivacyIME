//! Deterministic JSON script runner for the portable engine.

pub mod evaluation;
pub mod prediction;

#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use std::path::Path;
use yivacy_engine::{Action, DictionaryEntry, Engine, MemoryDictionary, Snapshot, YivacyError};

/// A fixture can supply a keyboard stroke or an explicit composition edit.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged)]
pub enum HarnessAction {
    Edit(Action),
    Stroke(FixtureStroke),
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "type", content = "value", rename_all = "snake_case")]
pub enum FixtureStroke {
    Key(yivacy_keys::KeyStroke),
}

/// Versioned fixture script containing actions in processing order.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct HarnessScript {
    /// Ordered actions, each a JSON object matching a tagged `Action` variant.
    #[serde(default)]
    pub actions: Vec<HarnessAction>,
}

/// Per-action event emitted by a script run.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct HarnessEvent {
    /// Snapshot produced by the action.
    pub snapshot: Snapshot,
}

/// Complete, stable JSON-compatible harness output.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct HarnessReport {
    /// Ordered per-action event sequence.
    pub events: Vec<HarnessEvent>,
    /// Final session snapshot.
    pub final_snapshot: Snapshot,
}

fn harness_engine() -> Engine {
    Engine::with_dictionary(MemoryDictionary::new([
        DictionaryEntry::from_syllables("输入法", ["shu", "ru", "fa"], 120),
        DictionaryEntry::from_syllables("输入", ["shu", "ru"], 100),
        DictionaryEntry::from_syllables("树", ["shu"], 80),
        DictionaryEntry::from_syllables("书", ["shu"], 100),
        DictionaryEntry::from_syllables("数", ["shu"], 90),
    ]))
}

/// Executes one parsed fixture against the deterministic harness dictionary.
pub fn run(script: HarnessScript) -> Result<HarnessReport, YivacyError> {
    let mut session = harness_engine().new_session();
    let mut events = Vec::with_capacity(script.actions.len());
    for action in script.actions {
        let snapshot = match action {
            HarnessAction::Edit(edit) => session.handle(edit)?.snapshot,
            HarnessAction::Stroke(FixtureStroke::Key(stroke)) => match stroke.unicode {
                Some(ch) if !stroke.modifiers.has_host_shortcut() => {
                    session.handle(Action::InsertChar(ch))?.snapshot
                }
                _ => session.shared_snapshot(),
            },
        };
        events.push(HarnessEvent {
            snapshot: (*snapshot).clone(),
        });
    }
    Ok(HarnessReport {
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

/// Queries the repository Git revision and dirty flag at runtime.
pub(crate) fn git_state() -> (Option<String>, Option<bool>) {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let run = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .arg("--no-optional-locks")
            .arg("-C")
            .arg(&root)
            .args(args)
            .output()
            .ok()?;
        output.status.success().then_some(())?;
        String::from_utf8(output.stdout).ok()
    };
    let revision = run(&["rev-parse", "--verify", "HEAD"]).map(|s| s.trim().to_owned());
    let dirty = revision.as_ref().and_then(|_| {
        run(&["status", "--porcelain", "--untracked-files=no"]).map(|s| !s.is_empty())
    });
    (revision, dirty)
}

#[cfg(test)]
mod lib_tests {
    crate::tests::yivacy_tests!(lib);
}
