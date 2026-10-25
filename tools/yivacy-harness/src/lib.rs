//! Deterministic JSON script runner for portable and Windows TSF harnesses.

pub mod evaluation;

use serde::{Deserialize, Serialize};
use std::path::Path;
use yivacy_engine::{
    Action, ConfigCandidateNav as CandidateNav, ConfigInputMode as InputMode, DictionaryEntry,
    Engine, EngineSession, ErrorCode, HandleResult, KeyCandidateViewport, KeyDisposition,
    KeyEffect, KeyEventPhase, KeyInputEvent, KeyRoutingContext, MemoryDictionary,
    PhysicalKeyStroke, Snapshot, YivacyError,
};
use yivacy_tsf::{KeyEventPhase as TsfEventPhase, TsfKeyEvent};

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

/// Versioned host-key script for exercising the TSF bridge without a GUI host.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TsfHarnessScript {
    #[serde(default)]
    pub actions: Vec<TsfScriptedAction>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct TsfScriptedAction {
    pub key: TsfKeyEvent,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct TsfHarnessEvent {
    pub consumed: bool,
    pub snapshot: Snapshot,
    pub committed: Option<yivacy_engine::CommitResult>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
pub struct TsfHarnessReport {
    pub events: Vec<TsfHarnessEvent>,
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
    let mut session = harness_engine().new_session()?;
    let mut events = Vec::with_capacity(script.actions.len());
    for scripted_action in script.actions {
        let HandleResult {
            snapshot,
            committed,
        } = session.handle(scripted_action.action)?;
        events.push(HarnessEvent {
            snapshot,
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

/// Executes a host-key script through the same key policy the Windows sink uses,
/// driving a real runtime session so the deterministic result does not depend on
/// the backend process being available.
pub fn run_tsf(script: TsfHarnessScript) -> Result<TsfHarnessReport, YivacyError> {
    let mut session = harness_session()?;
    let mut events = Vec::with_capacity(script.actions.len());
    let mut input_mode = InputMode::Chinese;
    let mut selected_id = None;
    for scripted_action in script.actions {
        // The production host refreshes candidates after the foreground key
        // route settles. A fixture action boundary represents that settled view.
        if !session.candidates_current() {
            session.refresh_candidates()?;
        }
        let current = session.snapshot().clone();
        let context = KeyRoutingContext {
            input_mode,
            viewport: Some(KeyCandidateViewport {
                visible_ids: current
                    .candidates
                    .iter()
                    .map(|candidate| candidate.id)
                    .collect(),
                selected_id,
            }),
            navigation_pending: false,
        };
        let decision = session.route_key_event(to_engine_event(scripted_action.key), &context)?;
        let consumed = decision.disposition == KeyDisposition::Consume;
        let mut committed = decision
            .snapshot
            .as_ref()
            .and_then(|snapshot| snapshot.committed.clone());
        let mut snapshot = decision
            .snapshot
            .unwrap_or_else(|| session.snapshot().clone());
        match decision.effect {
            Some(KeyEffect::ToggleInputMode) => {
                input_mode = match input_mode {
                    InputMode::Chinese => InputMode::English,
                    InputMode::English => InputMode::Chinese,
                };
            }
            Some(KeyEffect::Navigate { nav }) => {
                selected_id = next_candidate_id(selected_id, &current, nav);
            }
            None => {}
        }
        if !decision.candidates_current {
            let refreshed = session.refresh_candidates()?;
            if refreshed.committed.is_some() {
                committed = refreshed.committed;
            }
            snapshot = refreshed.snapshot;
        }
        if snapshot.preedit != current.preedit {
            selected_id = None;
        }
        events.push(TsfHarnessEvent {
            consumed,
            snapshot,
            committed,
        });
    }
    if !session.candidates_current() {
        session.refresh_candidates()?;
    }
    Ok(TsfHarnessReport {
        events,
        final_snapshot: session.snapshot().clone(),
    })
}

fn harness_session() -> Result<EngineSession, YivacyError> {
    let wire_key_mappings = yivacy_host::default_runtime_config()
        .map_err(|_| YivacyError::new(ErrorCode::Internal))?
        .key_mappings;
    let key_mappings = serde_json::from_value(serde_json::to_value(wire_key_mappings).unwrap())
        .map_err(|_| YivacyError::new(ErrorCode::Internal))?;
    Ok(EngineSession::new(
        harness_engine().new_session()?,
        key_mappings,
    ))
}

fn to_engine_event(event: TsfKeyEvent) -> KeyInputEvent {
    KeyInputEvent {
        phase: match event.phase {
            TsfEventPhase::Down => KeyEventPhase::Down,
            TsfEventPhase::Up => KeyEventPhase::Up,
        },
        stroke: PhysicalKeyStroke {
            virtual_key: event.virtual_key,
            scan_code: event.scan_code,
            extended: event.extended,
            repeat: event.repeat,
            caps_lock: event.caps_lock,
            unicode: event.unicode,
            modifiers: event.modifiers.0,
        },
    }
}

/// Applies the window's row highlight movement to the single page exposed by the harness.
fn next_candidate_id(
    selected_id: Option<u32>,
    snapshot: &Snapshot,
    nav: CandidateNav,
) -> Option<u32> {
    match nav {
        CandidateNav::Move { delta } => {
            let last = snapshot.candidates.len().checked_sub(1)?;
            let current = selected_id
                .and_then(|id| {
                    snapshot
                        .candidates
                        .iter()
                        .position(|candidate| candidate.id == id)
                })
                .unwrap_or(0);
            let target = if delta < 0 {
                current.saturating_sub(usize::from(delta.unsigned_abs()))
            } else {
                current.saturating_add(usize::from(delta as u8)).min(last)
            };
            snapshot
                .candidates
                .get(target)
                .map(|candidate| candidate.id)
        }
        CandidateNav::Page { .. } => selected_id,
    }
}

pub fn run_tsf_file(path: &Path) -> Result<TsfHarnessReport, Box<dyn std::error::Error>> {
    let contents = std::fs::read_to_string(path)?;
    let script: TsfHarnessScript = serde_json::from_str(&contents)?;
    Ok(run_tsf(script)?)
}

#[cfg(test)]
mod tests;
