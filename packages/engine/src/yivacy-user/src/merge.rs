//! Backup union directly inside SQLite. No input text enters diagnostics.

use super::data::{UserContextBigram, UserDataEntry, UserDataExport, UserDictionaryLayer};
use super::overlay::UserOverlay;
use super::policy::{Counters, StoreLimits};
use super::storage::{
    commit_with_overlay, decode_reading, encode_reading, map_io, source_value,
    UPSERT_CONTEXT_BIGRAM_SQL, UPSERT_PERMANENT_OVERWRITE_SQL,
};
use rusqlite::{params, Connection, OptionalExtension};
use yivacy_rules::{MergeCounts, UserDataMergeReport};
use yivacy_types::YivacyError;

fn record_update(counts: &mut MergeCounts, changed: bool) {
    if changed {
        counts.updated += 1;
    } else {
        counts.unchanged += 1;
    }
}

fn merge_reading(
    local: Vec<String>,
    backup: Vec<String>,
    conflicts: &mut u64,
) -> (Vec<String>, bool) {
    if !local.is_empty() || backup.is_empty() {
        if !backup.is_empty() && local != backup {
            *conflicts += 1;
        }
        return (local, false);
    }
    (backup, true)
}

fn merge_counters(local: Counters, incoming: Counters) -> (Counters, bool) {
    let frequency = local.frequency.max(incoming.frequency);
    let effective_frequency = local.effective_frequency.max(incoming.effective_frequency);
    let changed = frequency != local.frequency || effective_frequency != local.effective_frequency;
    (
        Counters {
            frequency,
            effective_frequency,
        },
        changed,
    )
}

fn merge_phrase_entry(
    select: &mut rusqlite::Statement<'_>,
    row: UserDataEntry,
    limits: &StoreLimits,
    conflicts: &mut u64,
    upsert: impl FnOnce(&str, &str, Counters, String) -> Result<(), YivacyError>,
    counts: &mut MergeCounts,
) -> Result<(), YivacyError> {
    let incoming = Counters::from_raw(row.frequency, row.effective_frequency, limits);
    let existing = select
        .query_row(params![row.code, row.text], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, f64>(1)?,
                r.get::<_, String>(2)?,
            ))
        })
        .optional()
        .map_err(map_io)?;
    match existing {
        None => {
            upsert(&row.code, &row.text, incoming, encode_reading(&row.reading))?;
            counts.added += 1;
        }
        Some((freq, eff, raw_reading)) => {
            let local = Counters::from_raw(freq, eff, limits);
            let (merged_counters, count_changed) = merge_counters(local, incoming);
            let (merged_reading, reading_changed) =
                merge_reading(decode_reading(&raw_reading), row.reading, conflicts);
            let changed = count_changed || reading_changed;
            if changed {
                upsert(
                    &row.code,
                    &row.text,
                    merged_counters,
                    encode_reading(&merged_reading),
                )?;
            }
            record_update(counts, changed);
        }
    }
    Ok(())
}

fn merge_context_rows(
    transaction: &rusqlite::Transaction<'_>,
    rows: Vec<UserContextBigram>,
    limits: &StoreLimits,
    counts: &mut MergeCounts,
) -> Result<(), YivacyError> {
    let mut select = transaction
        .prepare_cached(
            "SELECT frequency, effective_frequency FROM user_context_bigram \
             WHERE previous_word = ?1 AND next_word = ?2",
        )
        .map_err(map_io)?;
    let mut upsert = transaction
        .prepare_cached(UPSERT_CONTEXT_BIGRAM_SQL)
        .map_err(map_io)?;
    for row in rows {
        let incoming = Counters::from_raw(row.frequency, row.effective_frequency, limits);
        let existing = select
            .query_row(params![row.previous_word, row.next_word], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()
            .map_err(map_io)?;
        let counters = if let Some((freq, eff)) = existing {
            let (merged, changed) = merge_counters(Counters::from_raw(freq, eff, limits), incoming);
            record_update(counts, changed);
            if !changed {
                continue;
            }
            merged
        } else {
            counts.added += 1;
            incoming
        };
        upsert
            .execute(params![
                row.previous_word,
                row.next_word,
                counters.frequency,
                counters.effective_frequency
            ])
            .map_err(map_io)?;
    }
    Ok(())
}

pub(super) fn merge_export(
    connection: &mut Connection,
    backup: UserDataExport,
    limits: &StoreLimits,
) -> Result<(UserDataMergeReport, UserOverlay), YivacyError> {
    let transaction = connection.transaction().map_err(map_io)?;
    let mut report = UserDataMergeReport::default();

    {
        let mut select_freq = transaction
            .prepare_cached(
                "SELECT frequency, effective_frequency, reading \
                 FROM user_entry WHERE code = ?1 AND text = ?2",
            )
            .map_err(map_io)?;
        let mut select_perm = transaction
            .prepare_cached(
                "SELECT frequency, effective_frequency, reading \
                 FROM user_permanent_entry WHERE code = ?1 AND text = ?2",
            )
            .map_err(map_io)?;
        let mut upsert_freq = transaction
            .prepare_cached(
                "INSERT INTO user_entry(code, text, frequency, effective_frequency, source, reading) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
                 ON CONFLICT(code, text) DO UPDATE SET \
                   frequency = excluded.frequency, effective_frequency = excluded.effective_frequency, \
                   reading = excluded.reading",
            )
            .map_err(map_io)?;
        let mut upsert_perm = transaction
            .prepare_cached(UPSERT_PERMANENT_OVERWRITE_SQL)
            .map_err(map_io)?;

        for row in backup.entries {
            match row.layer {
                UserDictionaryLayer::Permanent => {
                    merge_phrase_entry(
                        &mut select_perm,
                        row,
                        limits,
                        &mut report.reading_conflicts,
                        |code, text, counters, reading| {
                            upsert_perm
                                .execute(params![
                                    code,
                                    text,
                                    counters.frequency,
                                    counters.effective_frequency,
                                    reading
                                ])
                                .map_err(map_io)?;
                            Ok(())
                        },
                        &mut report.permanent,
                    )?;
                }
                UserDictionaryLayer::Frequency => {
                    let source = row.source.expect("validated frequency entry has source");
                    merge_phrase_entry(
                        &mut select_freq,
                        row,
                        limits,
                        &mut report.reading_conflicts,
                        |code, text, counters, reading| {
                            upsert_freq
                                .execute(params![
                                    code,
                                    text,
                                    counters.frequency,
                                    counters.effective_frequency,
                                    source_value(source),
                                    reading
                                ])
                                .map_err(map_io)?;
                            Ok(())
                        },
                        &mut report.frequency,
                    )?;
                }
            }
        }

        merge_context_rows(
            &transaction,
            backup.context_bigrams,
            limits,
            &mut report.context_bigrams,
        )?;

        // A local override always wins: a backup must never revive a candidate the
        // user blocked, pinned, or reweighted after the backup was written.
        let mut insert_override = transaction
            .prepare_cached(
                "INSERT INTO user_candidate_override(code, text, kind, weight) \
                 VALUES (?1, ?2, ?3, ?4) ON CONFLICT(code, text) DO NOTHING",
            )
            .map_err(map_io)?;
        for row in backup.overrides {
            let added = insert_override
                .execute(params![row.code, row.text, row.kind.as_i64(), row.weight])
                .map_err(map_io)?;
            if added == 0 {
                report.overrides.unchanged += 1;
            } else {
                report.overrides.added += 1;
            }
        }
    }

    for (table, keys) in [
        ("user_entry", "code, text"),
        ("user_context_bigram", "previous_word, next_word"),
    ] {
        let count: i64 = transaction
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .map_err(map_io)?;
        if count > limits.max_context_entries as i64 {
            let sql = format!(
                "DELETE FROM {table} WHERE rowid IN (SELECT rowid FROM {table}
                ORDER BY effective_frequency, frequency, {keys} LIMIT ?1)"
            );
            transaction
                .execute(&sql, [count - limits.max_context_entries as i64])
                .map_err(map_io)?;
        }
    }
    let overlay = commit_with_overlay(transaction, *limits)?;
    Ok((report, overlay))
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(merge);
}
