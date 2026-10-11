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

    /// Types one lowercase code through the host-key policy.
    fn tsf_keys(code: &str) -> Vec<TsfScriptedAction> {
        code.chars()
            .map(|unicode| TsfScriptedAction {
                key: TsfKeyEvent::text(unicode),
                expected_revision: None,
            })
            .collect()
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
    fn tsf_script_puts_a_numbered_candidate_on_screen() {
        let mut actions = tsf_keys("shu");
        actions.push(TsfScriptedAction {
            key: TsfKeyEvent {
                virtual_key: b'2' as u16,
                ..TsfKeyEvent::default()
            },
            expected_revision: None,
        });
        // A digit the page does not number is host text, not a pick.
        actions.push(TsfScriptedAction {
            key: TsfKeyEvent {
                virtual_key: b'0' as u16,
                ..TsfKeyEvent::default()
            },
            expected_revision: None,
        });
        let report = run_tsf(TsfHarnessScript {
            profile: "pinyin".to_owned(),
            actions,
        })
        .expect("TSF script should run");
        assert!(report.events.iter().take(4).all(|event| event.consumed));
        assert_eq!(
            report.events[3]
                .committed
                .as_ref()
                .map(|commit| commit.text.as_str()),
            Some("数"),
            "a number key commits the candidate it numbers"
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
        assert_eq!(report.final_snapshot.preedit, "");
    }

    #[test]
    fn tsf_script_ends_the_composition_for_a_text_key_the_profile_rejects() {
        let mut actions = tsf_keys("shu");
        actions.push(TsfScriptedAction {
            key: TsfKeyEvent {
                virtual_key: 0xbb,
                ..TsfKeyEvent::default()
            },
            expected_revision: None,
        });
        let report = run_tsf(TsfHarnessScript {
            profile: "pinyin".to_owned(),
            actions,
        })
        .expect("TSF script should run");
        assert!(!report.events.last().expect("an event").consumed);
        assert_eq!(report.final_snapshot.status, SnapshotStatus::Idle);
        assert_eq!(report.final_snapshot.preedit, "");
    }

    #[test]
    fn the_checked_in_tsf_fixture_reports_both_commit_routes() {
        // The compatibility smoke runs this same fixture and only reads its exit
        // code, so the sequence it encodes is pinned here.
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
                unicode: Some('A'),
                caps_lock: true,
                ..TsfKeyEvent::default()
            },
            expected_revision: None,
        });
        let report = run_tsf(TsfHarnessScript {
            profile: "pinyin".to_owned(),
            actions,
        })
        .expect("TSF script should run");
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
            profile: String,
            revision: u64,
            preedit: String,
            cursor_utf16: u32,
            segments: Vec<yivacy_types::Segment>,
            candidates: Vec<yivacy_types::Candidate>,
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
        assert_eq!(snapshot.status, expected.status);
        assert_eq!(snapshot.committed, expected.committed);
    }
}
