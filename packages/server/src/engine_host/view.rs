//! Projection from internal session state onto the single-pipe engine contract.

use yivacy_engine::{Candidate, CandidateAttribute, KeyStroke, Snapshot, SnapshotStatus};
use yivacy_ipc::engine::{KeyStrokeView, TeardownPolicy, TextEdit};
use yivacy_ipc::{CandidateItem, HostCandidateBatch, HostCandidateItem};

/// Minimal document edit projected from an engine snapshot.
pub fn text_edit(snapshot: &Snapshot, teardown_policy: TeardownPolicy) -> TextEdit {
    TextEdit {
        composing: !snapshot.preedit.is_empty(),
        preedit: snapshot.preedit.clone(),
        cursor_utf16: snapshot.cursor_utf16,
        commit: snapshot
            .committed
            .as_ref()
            .map(|commit| commit.text.clone()),
        end_composition: matches!(snapshot.status, SnapshotStatus::Idle),
        teardown_policy,
    }
}

/// Candidate rows projected for the custom UI candidate window.
pub fn candidate_items(snapshot: &Snapshot) -> Vec<CandidateItem> {
    snapshot.candidates.iter().map(candidate_item).collect()
}

/// Compact candidate batch pushed to TSF only for UIless native rendering.
pub fn host_candidates(
    items: &[CandidateItem],
    generation: u64,
    selectable: bool,
) -> HostCandidateBatch {
    HostCandidateBatch {
        generation,
        selectable,
        candidates: items
            .iter()
            .map(|item| HostCandidateItem {
                id: item.id,
                text: item.text.clone(),
            })
            .collect(),
    }
}

fn candidate_item(candidate: &Candidate) -> CandidateItem {
    CandidateItem {
        id: candidate.id,
        text: candidate.text.clone(),
        annotation: display_annotation(candidate),
    }
}

/// Formats engine properties at the display boundary.
fn display_annotation(candidate: &Candidate) -> Option<String> {
    let mut labels: Vec<&str> = candidate
        .attributes
        .iter()
        .filter_map(|attribute| match attribute {
            CandidateAttribute::Abbreviation => None,
            CandidateAttribute::Correction => Some("纠错"),
            CandidateAttribute::Gram => Some("gram"),
            CandidateAttribute::User => Some("user"),
        })
        .collect();
    if let Some(annotation) = candidate.annotation.as_deref() {
        labels.push(annotation);
    }
    (!labels.is_empty()).then(|| labels.join(" · "))
}

pub(super) fn key_stroke(stroke: KeyStrokeView) -> KeyStroke {
    KeyStroke {
        virtual_key: stroke.virtual_key,
        scan_code: stroke.scan_code,
        extended: stroke.extended,
        repeat: stroke.repeat,
        caps_lock: stroke.caps_lock,
        unicode: stroke.unicode,
        modifiers: stroke.modifiers,
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(view);
}
