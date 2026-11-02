//! Backup union in the local learning clock. No input text enters diagnostics.

use super::data::{UserDataExport, UserDictionaryLayer};
use super::overlay::{
    decayed_effective_count_with_parameters, ContextCount, OverlayEntry, PermanentOverlayEntry,
    UserOverlay,
};
use serde::{Deserialize, Serialize};
use std::collections::{btree_map::Entry, BTreeMap};
use yivacy_types::{ErrorCode, YivacyError};

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct MergeCounts {
    pub added: u64,
    pub updated: u64,
    pub unchanged: u64,
}

impl MergeCounts {
    fn record_update(&mut self, changed: bool) {
        if changed {
            self.updated += 1;
        } else {
            self.unchanged += 1;
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub struct UserDataMergeReport {
    pub permanent: MergeCounts,
    pub frequency: MergeCounts,
    pub context_unigrams: MergeCounts,
    pub context_bigrams: MergeCounts,
    pub reading_conflicts: u64,
}

fn merge_reading(local: &mut Vec<String>, backup: Vec<String>, conflicts: &mut u64) -> bool {
    if local.is_empty() && !backup.is_empty() {
        *local = backup;
        true
    } else {
        if !backup.is_empty() && !local.is_empty() && *local != backup {
            *conflicts += 1;
        }
        false
    }
}

fn merge_count(
    local: &mut ContextCount,
    incoming: ContextCount,
    sequence: i64,
    parameters: &yivacy_rules::LearningParameters,
) -> bool {
    let current = decayed_effective_count_with_parameters(
        parameters,
        local.effective_frequency,
        local.last_sequence,
        sequence,
    );
    let frequency = local.frequency.max(incoming.frequency);
    let effective = current.max(incoming.effective_frequency);
    if frequency == local.frequency && effective == current {
        return false;
    }
    *local = ContextCount {
        frequency,
        effective_frequency: effective,
        last_sequence: sequence,
    };
    true
}

pub(super) fn prepare_merge(
    local: &UserOverlay,
    backup: UserDataExport,
) -> Result<(UserOverlay, UserDataMergeReport), YivacyError> {
    let mut merged = local.clone();
    let mut report = UserDataMergeReport::default();
    let sequence = local.event_sequence;
    let parameters = &local.parameters;
    let incoming_count = |frequency, effective, last| ContextCount {
        frequency,
        effective_frequency: decayed_effective_count_with_parameters(
            parameters,
            effective,
            last,
            backup.event_sequence,
        ),
        last_sequence: sequence,
    };
    for row in backup.entries {
        let key = (row.code, row.text);
        match row.layer {
            UserDictionaryLayer::Permanent => match merged.permanent_entries.entry(key) {
                Entry::Vacant(entry) => {
                    entry.insert(PermanentOverlayEntry {
                        reading: row.reading,
                    });
                    report.permanent.added += 1;
                }
                Entry::Occupied(mut entry) => {
                    report.permanent.record_update(merge_reading(
                        &mut entry.get_mut().reading,
                        row.reading,
                        &mut report.reading_conflicts,
                    ));
                }
            },
            UserDictionaryLayer::Frequency => {
                let incoming = incoming_count(
                    row.frequency.unwrap(),
                    row.effective_frequency,
                    row.last_sequence.unwrap(),
                );
                match merged.counts.entry(key) {
                    Entry::Vacant(entry) => {
                        entry.insert(OverlayEntry {
                            frequency: incoming.frequency,
                            effective_frequency: incoming.effective_frequency,
                            last_sequence: sequence,
                            source: row.source.unwrap(),
                            reading: row.reading,
                        });
                        report.frequency.added += 1;
                    }
                    Entry::Occupied(mut entry) => {
                        let entry = entry.get_mut();
                        let mut count = ContextCount {
                            frequency: entry.frequency,
                            effective_frequency: entry.effective_frequency,
                            last_sequence: entry.last_sequence,
                        };
                        let count_changed = merge_count(&mut count, incoming, sequence, parameters);
                        let reading_changed = merge_reading(
                            &mut entry.reading,
                            row.reading,
                            &mut report.reading_conflicts,
                        );
                        if reading_changed && !count_changed {
                            count.effective_frequency = decayed_effective_count_with_parameters(
                                parameters,
                                count.effective_frequency,
                                count.last_sequence,
                                sequence,
                            );
                            count.last_sequence = sequence;
                        }
                        if count_changed || reading_changed {
                            entry.frequency = count.frequency;
                            entry.effective_frequency = count.effective_frequency;
                            entry.last_sequence = count.last_sequence;
                        }
                        report
                            .frequency
                            .record_update(count_changed || reading_changed);
                    }
                }
            }
        }
    }
    merge_context_counts(
        &mut merged.context_unigrams,
        backup.context_unigrams.into_iter().map(|row| {
            (
                row.word,
                incoming_count(row.frequency, row.effective_frequency, row.last_sequence),
            )
        }),
        &mut report.context_unigrams,
        sequence,
        parameters,
    );
    merge_context_counts(
        &mut merged.context_bigrams,
        backup.context_bigrams.into_iter().map(|row| {
            (
                (row.previous_word, row.next_word),
                incoming_count(row.frequency, row.effective_frequency, row.last_sequence),
            )
        }),
        &mut report.context_bigrams,
        sequence,
        parameters,
    );
    if merged.context_unigrams.len() > parameters.max_context_entries
        || merged.context_bigrams.len() > parameters.max_context_entries
    {
        return Err(YivacyError::new(ErrorCode::ResourceLimit));
    }
    Ok((merged, report))
}

fn merge_context_counts<K: Ord>(
    counts: &mut BTreeMap<K, ContextCount>,
    incoming: impl Iterator<Item = (K, ContextCount)>,
    report: &mut MergeCounts,
    sequence: i64,
    parameters: &yivacy_rules::LearningParameters,
) {
    for (key, incoming) in incoming {
        match counts.entry(key) {
            Entry::Vacant(entry) => {
                entry.insert(incoming);
                report.added += 1;
            }
            Entry::Occupied(mut entry) => {
                report.record_update(merge_count(entry.get_mut(), incoming, sequence, parameters))
            }
        }
    }
}
