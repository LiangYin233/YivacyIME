//! Backup union directly inside SQLite. No input text enters diagnostics.

use super::data::{
    UserContextBigram, UserContextUnigram, UserDataEntry, UserDataExport, UserDictionaryLayer,
};
use super::overlay::UserOverlay;
use super::policy::{Counters, StoreLimits};
use super::storage::{
    commit_with_overlay, decode_reading, encode_reading, map_io, source_value,
    UPSERT_CONTEXT_BIGRAM_SQL, UPSERT_CONTEXT_UNIGRAM_SQL, UPSERT_PERMANENT_OVERWRITE_SQL,
};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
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
    pub overrides: MergeCounts,
    pub reading_conflicts: u64,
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
            counts.record_update(changed);
        }
    }
    Ok(())
}

trait ContextMergeRow {
    const COUNT_SQL: &'static str;
    const SELECT_SQL: &'static str;
    const UPSERT_SQL: &'static str;
    fn raw_counters(&self) -> (i64, f64);
    fn select(&self, stmt: &mut rusqlite::Statement<'_>)
        -> Result<Option<(i64, f64)>, YivacyError>;
    fn upsert(
        &self,
        stmt: &mut rusqlite::Statement<'_>,
        counters: Counters,
    ) -> Result<(), YivacyError>;
}

impl ContextMergeRow for UserContextUnigram {
    const COUNT_SQL: &'static str = "SELECT COUNT(*) FROM user_context_unigram";
    const SELECT_SQL: &'static str =
        "SELECT frequency, effective_frequency FROM user_context_unigram WHERE word = ?1";
    const UPSERT_SQL: &'static str = UPSERT_CONTEXT_UNIGRAM_SQL;

    fn raw_counters(&self) -> (i64, f64) {
        (self.frequency, self.effective_frequency)
    }

    fn select(
        &self,
        stmt: &mut rusqlite::Statement<'_>,
    ) -> Result<Option<(i64, f64)>, YivacyError> {
        stmt.query_row(params![self.word], |r| Ok((r.get(0)?, r.get(1)?)))
            .optional()
            .map_err(map_io)
    }

    fn upsert(
        &self,
        stmt: &mut rusqlite::Statement<'_>,
        counters: Counters,
    ) -> Result<(), YivacyError> {
        stmt.execute(params![
            self.word,
            counters.frequency,
            counters.effective_frequency
        ])
        .map_err(map_io)?;
        Ok(())
    }
}

impl ContextMergeRow for UserContextBigram {
    const COUNT_SQL: &'static str = "SELECT COUNT(*) FROM user_context_bigram";
    const SELECT_SQL: &'static str =
        "SELECT frequency, effective_frequency FROM user_context_bigram \
         WHERE previous_word = ?1 AND next_word = ?2";
    const UPSERT_SQL: &'static str = UPSERT_CONTEXT_BIGRAM_SQL;

    fn raw_counters(&self) -> (i64, f64) {
        (self.frequency, self.effective_frequency)
    }

    fn select(
        &self,
        stmt: &mut rusqlite::Statement<'_>,
    ) -> Result<Option<(i64, f64)>, YivacyError> {
        stmt.query_row(params![self.previous_word, self.next_word], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .optional()
        .map_err(map_io)
    }

    fn upsert(
        &self,
        stmt: &mut rusqlite::Statement<'_>,
        counters: Counters,
    ) -> Result<(), YivacyError> {
        stmt.execute(params![
            self.previous_word,
            self.next_word,
            counters.frequency,
            counters.effective_frequency
        ])
        .map_err(map_io)?;
        Ok(())
    }
}

fn merge_context_rows<T: ContextMergeRow>(
    transaction: &rusqlite::Transaction<'_>,
    rows: Vec<T>,
    limits: &StoreLimits,
    counts: &mut MergeCounts,
) -> Result<(), YivacyError> {
    let mut count = transaction
        .query_row(T::COUNT_SQL, [], |r| r.get::<_, i64>(0))
        .map_err(map_io)? as usize;
    let mut select = transaction.prepare_cached(T::SELECT_SQL).map_err(map_io)?;
    let mut upsert = transaction.prepare_cached(T::UPSERT_SQL).map_err(map_io)?;
    for row in rows {
        let (frequency, effective_frequency) = row.raw_counters();
        let incoming = Counters::from_raw(frequency, effective_frequency, limits);
        match row.select(&mut select)? {
            None => {
                if count >= limits.max_context_entries {
                    return Err(YivacyError::new(ErrorCode::ResourceLimit));
                }
                row.upsert(&mut upsert, incoming)?;
                count += 1;
                counts.added += 1;
            }
            Some((freq, eff)) => {
                let (merged, changed) =
                    merge_counters(Counters::from_raw(freq, eff, limits), incoming);
                if changed {
                    row.upsert(&mut upsert, merged)?;
                }
                counts.record_update(changed);
            }
        }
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
            backup.context_unigrams,
            limits,
            &mut report.context_unigrams,
        )?;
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

    let overlay = commit_with_overlay(transaction, *limits)?;
    Ok((report, overlay))
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(merge);
}
