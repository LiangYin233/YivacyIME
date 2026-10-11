//! Deterministic JSON script runner for portable and Windows TSF harnesses.

use serde::{Deserialize, Serialize};
use std::path::Path;
use yivacy_runtime::{Engine, Session};
use yivacy_tsf::{route_for_key, CandidateNav, CompositionState, KeyRoute, TsfAction, TsfKeyEvent};
use yivacy_types::{Action, ErrorCode, HandleResult, Snapshot, YivacyError};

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

fn harness_engine() -> Engine {
    Engine::with_dictionary(yivacy_dict::MemoryDictionary::new([
        yivacy_dict::DictionaryEntry::new("输入法", "shurufa", 120),
        yivacy_dict::DictionaryEntry::new("输入", "shuru", 100),
        yivacy_dict::DictionaryEntry::new("树", "shu", 80),
        yivacy_dict::DictionaryEntry::new("书", "shu", 100),
        yivacy_dict::DictionaryEntry::new("数", "shu", 90),
    ]))
}

/// Executes one parsed fixture against the deterministic harness dictionary.
pub fn run(script: HarnessScript) -> Result<HarnessReport, YivacyError> {
    let mut session = harness_engine().new_session(&script.profile)?;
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
    let engine = harness_engine();
    let mut session = engine.new_session(&script.profile)?;
    let profile = script.profile;
    let mut events = Vec::with_capacity(script.actions.len());
    // The window owns the highlight; the model keeps the same single-page
    // selection state so an arrow that the window would apply is mirrored here.
    let mut selected_ordinal: u16 = 0;
    let mut last_preedit = String::new();
    for scripted_action in script.actions {
        let current = session.snapshot().clone();
        if current.preedit != last_preedit {
            selected_ordinal = 0;
            last_preedit = current.preedit.clone();
        }
        let expected_revision = scripted_action
            .expected_revision
            .unwrap_or(current.revision);
        let page_ordinals = page_ordinals(&current);
        let route = route_for_key(
            scripted_action.key,
            CompositionState {
                composing: !current.preedit.is_empty(),
                page_ordinals,
                selected_ordinal,
            },
        );
        let (consumed, snapshot, committed) = match route {
            KeyRoute::PassThrough => (false, current, None),
            KeyRoute::ToggleMode => (true, current, None),
            KeyRoute::EndComposition => {
                // The sink inserts the pending pre-edit verbatim into the host
                // document (a TSF edit session this runner cannot model) and
                // leaves the key to the host. What is modelled here is the
                // session state that follows: the composition is over either
                // way, and the pre-edit is never part of the next code.
                let result = session.handle(expected_revision, Action::Cancel)?;
                (false, result.snapshot, result.committed)
            }
            KeyRoute::Action(TsfAction::Navigate { nav }) => {
                selected_ordinal = next_selection(selected_ordinal, page_ordinals, nav);
                (true, current, None)
            }
            KeyRoute::Action(action) => {
                match apply_host_action(&mut session, expected_revision, action, &current)? {
                    Some(result) => (true, result.snapshot, result.committed),
                    None => (true, current, None),
                }
            }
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

/// Ordinal one page position is addressed by.
///
/// The wire contract numbers a page `1..=len`, which is what `SessionView`
/// carries, so a page position is the only ordinal an internal `Snapshot` can
/// offer; the sink reads the same numbering from `CandidateItem::ordinal`.
fn ordinal_of(index: usize) -> u16 {
    u16::try_from(index + 1).unwrap_or(u16::MAX)
}

/// Highest ordinal the shown page exposes.
fn page_ordinals(snapshot: &Snapshot) -> u16 {
    if snapshot.candidates.is_empty() {
        0
    } else {
        ordinal_of(snapshot.candidates.len() - 1)
    }
}

/// Mirrors the window's highlight move over the single-page model this runner
/// uses: a row step moves and clamps, and a page step stays put because the
/// model never paginates.
fn next_selection(selected: u16, page_ordinals: u16, nav: CandidateNav) -> u16 {
    match nav {
        CandidateNav::Move { delta } => {
            if page_ordinals == 0 {
                return 0;
            }
            let current = i32::from(selected.max(1));
            (current + i32::from(delta)).clamp(1, i32::from(page_ordinals)) as u16
        }
        CandidateNav::Page { .. } => selected,
    }
}

/// Applies one claimed host action, mirroring the Windows sink: a numbered
/// candidate is committed by id against the list the window is showing, and the
/// session still checks that the id is current. Navigation is handled by the
/// window, so it yields no session change.
fn apply_host_action(
    session: &mut Session,
    expected_revision: u64,
    action: TsfAction,
    page: &Snapshot,
) -> Result<Option<HandleResult>, YivacyError> {
    let runtime_action = match action {
        TsfAction::Navigate { .. } => return Ok(None),
        TsfAction::CommitCandidate { ordinal } => {
            let candidate_id = page
                .candidates
                .iter()
                .enumerate()
                .find(|(index, _)| ordinal_of(*index) == ordinal)
                .map(|(_, candidate)| candidate.id)
                .ok_or_else(|| YivacyError::new(ErrorCode::CandidateOutOfRange))?;
            return session
                .commit_candidate(expected_revision, candidate_id)
                .map(Some);
        }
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
    };
    session.handle(expected_revision, runtime_action).map(Some)
}

pub fn run_tsf_file(path: &Path) -> Result<TsfHarnessReport, Box<dyn std::error::Error>> {
    let contents = std::fs::read_to_string(path)?;
    let script: TsfHarnessScript = serde_json::from_str(&contents)?;
    Ok(run_tsf(script)?)
}

#[cfg(test)]
mod tests;
