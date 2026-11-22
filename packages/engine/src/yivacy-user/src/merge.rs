//! Backup union. No input text enters diagnostics.

use super::data::{UserDataExport, UserDictionaryLayer};
use super::overlay::{OverlayEntry, PermanentOverlayEntry, UserOverlay};
use super::policy::Counters;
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
    if !local.is_empty() || backup.is_empty() {
        if !backup.is_empty() && *local != backup {
            *conflicts += 1;
        }
        return false;
    }
    *local = backup;
    true
}

fn merge_count(local: &mut Counters, incoming: Counters) -> bool {
    let frequency = local.frequency.max(incoming.frequency);
    let effective = local.effective_frequency.max(incoming.effective_frequency);
    if frequency == local.frequency && effective == local.effective_frequency {
        return false;
    }
    *local = Counters {
        frequency,
        effective_frequency: effective,
    };
    true
}

fn merge_occupied_entry(
    local_counters: &mut Counters,
    local_reading: &mut Vec<String>,
    incoming_counters: Counters,
    incoming_reading: Vec<String>,
    report: &mut MergeCounts,
    reading_conflicts: &mut u64,
) {
    let count_changed = merge_count(local_counters, incoming_counters);
    let reading_changed = merge_reading(local_reading, incoming_reading, reading_conflicts);
    report.record_update(count_changed || reading_changed);
}

pub(super) fn prepare_merge(
    local: &UserOverlay,
    backup: UserDataExport,
) -> Result<(UserOverlay, UserDataMergeReport), YivacyError> {
    let mut merged = local.clone();
    let mut report = UserDataMergeReport::default();
    let parameters = &local.parameters;
    for row in backup.entries {
        let key = (row.code, row.text);
        let incoming = Counters::from_raw(row.frequency, row.effective_frequency, parameters);
        match row.layer {
            UserDictionaryLayer::Permanent => match merged.permanent_entries.entry(key) {
                Entry::Vacant(entry) => {
                    entry.insert(PermanentOverlayEntry {
                        counters: incoming,
                        reading: row.reading,
                    });
                    report.permanent.added += 1;
                }
                Entry::Occupied(mut entry) => {
                    let entry = entry.get_mut();
                    merge_occupied_entry(
                        &mut entry.counters,
                        &mut entry.reading,
                        incoming,
                        row.reading,
                        &mut report.permanent,
                        &mut report.reading_conflicts,
                    );
                }
            },
            UserDictionaryLayer::Frequency => match merged.counts.entry(key) {
                Entry::Vacant(entry) => {
                    entry.insert(OverlayEntry {
                        counters: incoming,
                        source: row.source.expect("validated frequency entry has source"),
                        reading: row.reading,
                    });
                    report.frequency.added += 1;
                }
                Entry::Occupied(mut entry) => {
                    let entry = entry.get_mut();
                    merge_occupied_entry(
                        &mut entry.counters,
                        &mut entry.reading,
                        incoming,
                        row.reading,
                        &mut report.frequency,
                        &mut report.reading_conflicts,
                    );
                }
            },
        }
    }
    merge_context_counts(
        &mut merged.context_unigrams,
        backup.context_unigrams.into_iter().map(|row| {
            (
                row.word,
                Counters::from_raw(row.frequency, row.effective_frequency, parameters),
            )
        }),
        &mut report.context_unigrams,
    );
    merge_context_counts(
        &mut merged.context_bigrams,
        backup.context_bigrams.into_iter().map(|row| {
            (
                (row.previous_word, row.next_word),
                Counters::from_raw(row.frequency, row.effective_frequency, parameters),
            )
        }),
        &mut report.context_bigrams,
    );
    if merged.context_unigrams.len() > parameters.max_context_entries
        || merged.context_bigrams.len() > parameters.max_context_entries
    {
        return Err(YivacyError::new(ErrorCode::ResourceLimit));
    }
    Ok((merged, report))
}

fn merge_context_counts<K: Ord>(
    counts: &mut BTreeMap<K, Counters>,
    incoming: impl Iterator<Item = (K, Counters)>,
    report: &mut MergeCounts,
) {
    for (key, incoming) in incoming {
        match counts.entry(key) {
            Entry::Vacant(entry) => {
                entry.insert(incoming);
                report.added += 1;
            }
            Entry::Occupied(mut entry) => {
                report.record_update(merge_count(entry.get_mut(), incoming))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(merge);
}
