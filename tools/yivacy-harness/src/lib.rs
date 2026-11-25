//! Deterministic JSON script runner for the portable engine.

pub mod evaluation;

#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
use std::path::Path;
use yivacy_engine::{
    Action, DictionaryEntry, Engine, HandleResult, MemoryDictionary, Snapshot, YivacyError,
};

/// Versioned fixture script containing actions in processing order.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct HarnessScript {
    /// Ordered actions. Each item is a JSON object matching a tagged `Action` variant.
    #[serde(default)]
    pub actions: Vec<ScriptedAction>,
}

/// One structured action applied to the current session state.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ScriptedAction {
    /// Action applied to the session.
    pub action: Action,
}

/// Per-action event emitted by a script run.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct HarnessEvent {
    /// Snapshot produced by the action.
    pub snapshot: Snapshot,
    /// Commit event produced by this action, if any.
    pub committed: Option<yivacy_engine::CommitResult>,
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
    for scripted_action in script.actions {
        let HandleResult {
            snapshot,
            committed,
        } = session.handle(scripted_action.action)?;
        events.push(HarnessEvent {
            snapshot: (*snapshot).clone(),
            committed,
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

#[cfg(test)]
mod lib_tests {
    crate::tests::yivacy_tests!(lib);
}
