//! SQLite schema, dictionary management, and learning persistence.

use super::data::{
    valid_entry, UserContextBigram, UserContextUnigram, UserDataEntry, UserDataExport,
    UserDictionaryClearScope, UserDictionaryLayer, UserDictionaryPage, UserDictionaryRow,
};
use super::overlay::{ContextMutation, EventMutation, LayerEntry, PhraseMutation, UserOverlay};
use super::policy::{Counters, StoreLimits};
use rusqlite::{params, Connection, Transaction};
use std::path::Path;
use std::time::Duration;
use yivacy_rules::{
    CandidateOverride, CandidateOverrideKind, CandidateOverridePage, CandidateOverrideRow,
    UserDictionaryImportBatch, UserDictionaryImportReport, UserDictionarySort,
    UserDictionaryTransferRow,
};
use yivacy_types::{valid_reading, CandidateSource, ErrorCode, YivacyError};

pub(super) fn parse_user_export(bytes: &[u8]) -> Result<UserDataExport, YivacyError> {
    serde_json::from_slice(bytes).map_err(|_| YivacyError::new(ErrorCode::Parse))
}

pub(super) fn open_connection(
    limits: &StoreLimits,
    path: &Path,
) -> Result<Connection, YivacyError> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(map_io)?;
    }
    let connection = Connection::open(path).map_err(map_io)?;
    connection
        .busy_timeout(Duration::from_millis(limits.sqlite_busy_timeout_ms))
        .map_err(map_io)?;
    create_user_tables(&connection)?;
    drop_retired_overrides(&connection)?;
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .map_err(map_io)?;
    Ok(connection)
}

/// Removes overrides stored under a kind the engine no longer supports.
fn drop_retired_overrides(connection: &Connection) -> Result<(), YivacyError> {
    connection
        .execute(
            "DELETE FROM user_candidate_override WHERE kind NOT IN (?1, ?2)",
            params![
                CandidateOverrideKind::Blocked.as_i64(),
                CandidateOverrideKind::Pinned.as_i64()
            ],
        )
        .map_err(map_io)?;
    Ok(())
}

fn create_user_tables(connection: &Connection) -> Result<(), YivacyError> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS user_entry (\
               code TEXT NOT NULL, text TEXT NOT NULL, frequency INTEGER NOT NULL,\
               effective_frequency REAL NOT NULL DEFAULT 0.0,\
               source INTEGER NOT NULL,\
               reading TEXT NOT NULL DEFAULT '', PRIMARY KEY(code, text)\
             );\
             CREATE TABLE IF NOT EXISTS user_permanent_entry (\
               code TEXT NOT NULL, text TEXT NOT NULL, frequency INTEGER NOT NULL,\
               effective_frequency REAL NOT NULL DEFAULT 0.0,\
               reading TEXT NOT NULL DEFAULT '',\
               PRIMARY KEY(code, text)\
             );\
             CREATE TABLE IF NOT EXISTS user_context_unigram (\
               word TEXT PRIMARY KEY, frequency INTEGER NOT NULL,\
               effective_frequency REAL NOT NULL DEFAULT 0.0\
             );\
             CREATE TABLE IF NOT EXISTS user_context_bigram (\
               previous_word TEXT NOT NULL, next_word TEXT NOT NULL,\
               frequency INTEGER NOT NULL, effective_frequency REAL NOT NULL DEFAULT 0.0,\
               PRIMARY KEY(previous_word, next_word)\
             );\
             CREATE TABLE IF NOT EXISTS user_candidate_override (\
               code TEXT NOT NULL, text TEXT NOT NULL,\
               kind INTEGER NOT NULL, weight INTEGER NOT NULL DEFAULT 0,\
               PRIMARY KEY(code, text)\
             );",
        )
        .map_err(map_io)
}

pub(super) fn read_permanent_dictionary(
    connection: &Connection,
) -> Result<Vec<UserDictionaryTransferRow>, YivacyError> {
    let mut entries = Vec::new();
    visit_permanent_entries(connection, |entry, _| {
        entries.push(entry);
        Ok(())
    })?;
    Ok(entries)
}

fn visit_permanent_entries(
    connection: &Connection,
    mut visit: impl FnMut(UserDictionaryTransferRow, f64) -> Result<(), YivacyError>,
) -> Result<(), YivacyError> {
    let mut statement = connection
        .prepare(
            "SELECT code, text, frequency, reading, effective_frequency \
             FROM user_permanent_entry ORDER BY code, text",
        )
        .map_err(map_io)?;
    let mut rows = statement.query([]).map_err(map_io)?;
    while let Some(row) = rows.next().map_err(map_io)? {
        let entry = UserDictionaryTransferRow {
            code: row.get(0).map_err(map_io)?,
            text: row.get(1).map_err(map_io)?,
            weight: row.get(2).map_err(map_io)?,
            reading: decode_reading(&row.get::<_, String>(3).map_err(map_io)?),
        };
        visit(entry, row.get(4).map_err(map_io)?)?;
    }
    Ok(())
}

pub(super) fn import_permanent_dictionary(
    connection: &mut Connection,
    limits: &StoreLimits,
    batch: UserDictionaryImportBatch,
    in_dictionary: impl Fn(&str, &str) -> bool,
) -> Result<(UserDictionaryImportReport, Option<UserOverlay>), YivacyError> {
    let transaction = connection.transaction().map_err(map_io)?;
    let mut report = UserDictionaryImportReport {
        unsupported: batch.unsupported,
        ..UserDictionaryImportReport::default()
    };
    {
        let mut insert = transaction
            .prepare_cached(
                "INSERT INTO user_permanent_entry(code, text, frequency, effective_frequency, reading) \
                 VALUES (?1, ?2, ?3, ?3, ?4) ON CONFLICT(code, text) DO NOTHING",
            )
            .map_err(map_io)?;
        // The loaded dictionary already supplies the reading for newly tracked pairs.
        let mut increment_frequency = transaction
            .prepare_cached(
                "INSERT INTO user_entry(code, text, frequency, effective_frequency, source) \
                 SELECT ?1, ?2, ?3, ?3, ?4 WHERE ?3 > 0 \
                 ON CONFLICT(code, text) DO UPDATE SET \
                 frequency = min(user_entry.frequency + excluded.frequency, ?5), \
                 effective_frequency = min(user_entry.effective_frequency + excluded.effective_frequency, CAST(?5 AS REAL)) \
                 WHERE user_entry.frequency < ?5 OR user_entry.effective_frequency < ?5",
            )
            .map_err(map_io)?;
        for row in batch.entries {
            if !valid_entry(&row.code, &row.text)
                || !valid_reading(&row.reading)
                || row.reading.is_empty()
                || row.reading.concat() != row.code
            {
                report.unsupported += 1;
                continue;
            }
            let weight = row.weight.clamp(0, limits.count_limit);
            if in_dictionary(&row.code, &row.text) {
                let updated = increment_frequency
                    .execute(params![
                        row.code,
                        row.text,
                        weight,
                        source_value(CandidateSource::Dictionary),
                        limits.count_limit,
                    ])
                    .map_err(map_io)?;
                report.frequency_updates += updated as u64;
                continue;
            }
            let added = insert
                .execute(params![
                    row.code,
                    row.text,
                    weight,
                    encode_reading(&row.reading),
                ])
                .map_err(map_io)?;
            report.added += added as u64;
            report.duplicates += (added == 0) as u64;
        }
    }
    let overlay = (report.added > 0 || report.frequency_updates > 0)
        .then(|| load_overlay(&transaction, *limits))
        .transpose()?;
    transaction.commit().map_err(map_io)?;
    Ok((report, overlay))
}

/// One persisted phrase row with counters already clamped to `limits`.
///
/// Shared by the export document and the in-memory overlay loader so both
/// apply the same `valid_entry` filter, reading decoding, and `Counters`
/// clamping.
struct PhraseRow {
    code: String,
    text: String,
    reading: Vec<String>,
    counters: Counters,
}

fn visit_frequency_phrase_rows(
    connection: &Connection,
    limits: &StoreLimits,
    mut visit: impl FnMut(PhraseRow, CandidateSource) -> Result<(), YivacyError>,
) -> Result<(), YivacyError> {
    let mut statement = connection
        .prepare(
            "SELECT code, text, frequency, effective_frequency, source, reading \
             FROM user_entry ORDER BY code, text",
        )
        .map_err(map_io)?;
    let rows = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, f64>(3)?,
                source_from_i64(row.get::<_, Option<i64>>(4)?)?,
                row.get::<_, String>(5)?,
            ))
        })
        .map_err(map_io)?;
    for row in rows {
        let (code, text, frequency, effective_frequency, source, raw_reading) =
            row.map_err(map_io)?;
        if !valid_entry(&code, &text) {
            continue;
        }
        let counters = Counters::from_raw(frequency, effective_frequency, limits);
        visit(
            PhraseRow {
                code,
                text,
                reading: decode_reading(&raw_reading),
                counters,
            },
            source.ok_or_else(|| YivacyError::new(ErrorCode::Io))?,
        )?;
    }
    Ok(())
}

fn visit_permanent_phrase_rows(
    connection: &Connection,
    limits: &StoreLimits,
    mut visit: impl FnMut(PhraseRow) -> Result<(), YivacyError>,
) -> Result<(), YivacyError> {
    visit_permanent_entries(connection, |entry, effective_frequency| {
        if valid_entry(&entry.code, &entry.text) {
            visit(PhraseRow {
                code: entry.code,
                text: entry.text,
                reading: entry.reading,
                counters: Counters::from_raw(entry.weight, effective_frequency, limits),
            })?;
        }
        Ok(())
    })
}

fn visit_context_unigram_rows(
    connection: &Connection,
    limits: &StoreLimits,
    mut visit: impl FnMut(String, Counters),
) -> Result<(), YivacyError> {
    let limit = i64::try_from(limits.max_context_entries).unwrap_or(i64::MAX);
    let mut statement = connection
        .prepare(
            "SELECT word, frequency, effective_frequency \
             FROM user_context_unigram ORDER BY effective_frequency DESC, word LIMIT ?1",
        )
        .map_err(map_io)?;
    let mut rows = statement.query(params![limit]).map_err(map_io)?;
    while let Some(row) = rows.next().map_err(map_io)? {
        let counters = Counters::from_raw(
            row.get::<_, i64>(1).map_err(map_io)?,
            row.get::<_, f64>(2).map_err(map_io)?,
            limits,
        );
        visit(row.get(0).map_err(map_io)?, counters);
    }
    Ok(())
}

fn visit_context_bigram_rows(
    connection: &Connection,
    limits: &StoreLimits,
    mut visit: impl FnMut(String, String, Counters),
) -> Result<(), YivacyError> {
    let limit = i64::try_from(limits.max_context_entries).unwrap_or(i64::MAX);
    let mut statement = connection
        .prepare(
            "SELECT previous_word, next_word, frequency, effective_frequency \
             FROM user_context_bigram ORDER BY effective_frequency DESC, previous_word, next_word LIMIT ?1",
        )
        .map_err(map_io)?;
    let mut rows = statement.query(params![limit]).map_err(map_io)?;
    while let Some(row) = rows.next().map_err(map_io)? {
        let counters = Counters::from_raw(
            row.get::<_, i64>(2).map_err(map_io)?,
            row.get::<_, f64>(3).map_err(map_io)?,
            limits,
        );
        visit(
            row.get(0).map_err(map_io)?,
            row.get(1).map_err(map_io)?,
            counters,
        );
    }
    Ok(())
}

fn visit_override_rows(
    connection: &Connection,
    mut visit: impl FnMut(CandidateOverrideRow),
) -> Result<(), YivacyError> {
    let mut statement = connection
        .prepare(
            "SELECT code, text, kind, weight \
             FROM user_candidate_override ORDER BY code, text",
        )
        .map_err(map_io)?;
    let mut rows = statement.query([]).map_err(map_io)?;
    while let Some(row) = rows.next().map_err(map_io)? {
        visit(map_override_row(row)?);
    }
    Ok(())
}

fn map_override_row(row: &rusqlite::Row<'_>) -> Result<CandidateOverrideRow, YivacyError> {
    let kind = row.get::<_, i64>(2).map_err(map_io)?;
    Ok(CandidateOverrideRow {
        code: row.get(0).map_err(map_io)?,
        text: row.get(1).map_err(map_io)?,
        kind: CandidateOverrideKind::from_i64(kind)
            .ok_or_else(|| YivacyError::new(ErrorCode::Io))?,
        weight: row.get(3).map_err(map_io)?,
    })
}

fn read_export_data(
    connection: &Connection,
    limits: &StoreLimits,
) -> Result<UserDataExport, YivacyError> {
    let mut entries = Vec::new();
    visit_frequency_phrase_rows(connection, limits, |row, source| {
        entries.push(UserDataEntry {
            layer: UserDictionaryLayer::Frequency,
            code: row.code,
            text: row.text,
            reading: row.reading,
            frequency: row.counters.frequency,
            effective_frequency: row.counters.effective_frequency,
            source: Some(source),
        });
        Ok(())
    })?;
    visit_permanent_phrase_rows(connection, limits, |row| {
        entries.push(UserDataEntry {
            layer: UserDictionaryLayer::Permanent,
            code: row.code,
            text: row.text,
            reading: row.reading,
            frequency: row.counters.frequency,
            effective_frequency: row.counters.effective_frequency,
            source: None,
        });
        Ok(())
    })?;

    let mut context_unigrams = Vec::new();
    visit_context_unigram_rows(connection, limits, |word, counters| {
        context_unigrams.push(UserContextUnigram {
            word,
            frequency: counters.frequency,
            effective_frequency: counters.effective_frequency,
        });
    })?;
    let mut context_bigrams = Vec::new();
    visit_context_bigram_rows(connection, limits, |previous_word, next_word, counters| {
        context_bigrams.push(UserContextBigram {
            previous_word,
            next_word,
            frequency: counters.frequency,
            effective_frequency: counters.effective_frequency,
        });
    })?;

    let mut overrides = Vec::new();
    visit_override_rows(connection, |row| overrides.push(row))?;

    Ok(UserDataExport {
        entries,
        context_unigrams,
        context_bigrams,
        overrides,
    })
}

pub(super) fn load_overlay(
    connection: &Connection,
    limits: StoreLimits,
) -> Result<UserOverlay, YivacyError> {
    let mut overlay = UserOverlay {
        limits,
        ..UserOverlay::default()
    };
    visit_frequency_phrase_rows(connection, &limits, |row, _| {
        overlay.insert_loaded_phrase(
            row.code,
            row.text,
            Some(LayerEntry {
                counters: row.counters,
                reading: row.reading,
            }),
            None,
        );
        Ok(())
    })?;
    visit_permanent_phrase_rows(connection, &limits, |row| {
        overlay.insert_loaded_phrase(
            row.code,
            row.text,
            None,
            Some(LayerEntry {
                counters: row.counters,
                reading: row.reading,
            }),
        );
        Ok(())
    })?;
    visit_context_unigram_rows(connection, &limits, |word, counters| {
        overlay.insert_loaded_unigram(word, counters);
    })?;
    visit_context_bigram_rows(connection, &limits, |previous_word, next_word, counters| {
        overlay.insert_loaded_bigram(previous_word, next_word, counters);
    })?;
    visit_override_rows(connection, |row| {
        overlay.insert_loaded_override(
            row.code,
            row.text,
            CandidateOverride {
                kind: row.kind,
                weight: row.weight,
            },
        );
    })?;
    overlay.rebuild_learned_word_index();
    Ok(overlay)
}

pub(super) fn export_json(
    connection: &Connection,
    limits: &StoreLimits,
) -> Result<Vec<u8>, YivacyError> {
    let export = read_export_data(connection, limits)?;
    serde_json::to_vec_pretty(&export).map_err(|_| YivacyError::new(ErrorCode::Internal))
}

pub(super) const UPSERT_PERMANENT_OVERWRITE_SQL: &str = "\
    INSERT INTO user_permanent_entry(code, text, frequency, effective_frequency, reading) \
    VALUES (?1, ?2, ?3, ?4, ?5) \
    ON CONFLICT(code, text) DO UPDATE SET \
      frequency = excluded.frequency, effective_frequency = excluded.effective_frequency, \
      reading = excluded.reading";

const UPSERT_ENTRY_PRESERVE_READING_SQL: &str = "\
    INSERT INTO user_entry(code, text, frequency, effective_frequency, source, reading) \
    VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
    ON CONFLICT(code, text) DO UPDATE SET \
      frequency = excluded.frequency, effective_frequency = excluded.effective_frequency, \
      source = excluded.source, \
      reading = CASE WHEN excluded.reading != '' \
                     THEN excluded.reading ELSE user_entry.reading END";

const UPSERT_PERMANENT_PRESERVE_READING_SQL: &str = "\
    INSERT INTO user_permanent_entry(code, text, frequency, effective_frequency, reading) \
    VALUES (?1, ?2, ?3, ?4, ?5) \
    ON CONFLICT(code, text) DO UPDATE SET \
      frequency = excluded.frequency, effective_frequency = excluded.effective_frequency, \
      reading = CASE WHEN excluded.reading != '' \
                     THEN excluded.reading ELSE user_permanent_entry.reading END";

pub(super) const UPSERT_CONTEXT_UNIGRAM_SQL: &str = "\
    INSERT INTO user_context_unigram(word, frequency, effective_frequency) \
    VALUES (?1, ?2, ?3) \
    ON CONFLICT(word) DO UPDATE SET \
      frequency = excluded.frequency, effective_frequency = excluded.effective_frequency";

pub(super) const UPSERT_CONTEXT_BIGRAM_SQL: &str = "\
    INSERT INTO user_context_bigram(previous_word, next_word, frequency, effective_frequency) \
    VALUES (?1, ?2, ?3, ?4) \
    ON CONFLICT(previous_word, next_word) DO UPDATE SET \
      frequency = excluded.frequency, effective_frequency = excluded.effective_frequency";

const DELETE_ENTRY_SQL: &str = "DELETE FROM user_entry WHERE code = ?1 AND text = ?2";
const DELETE_CONTEXT_UNIGRAM_SQL: &str = "DELETE FROM user_context_unigram WHERE word = ?1";
const DELETE_CONTEXT_BIGRAM_SQL: &str =
    "DELETE FROM user_context_bigram WHERE previous_word = ?1 AND next_word = ?2";
const DECAY_ENTRY_SQL: &str = "\
    UPDATE user_entry SET effective_frequency = \
    CASE WHEN effective_frequency * ?1 < ?2 THEN 0.0 ELSE effective_frequency * ?1 END";
const DECAY_PERMANENT_SQL: &str = "\
    UPDATE user_permanent_entry SET effective_frequency = \
    CASE WHEN effective_frequency * ?1 < ?2 THEN 0.0 ELSE effective_frequency * ?1 END";
const DECAY_CONTEXT_UNIGRAM_SQL: &str = "\
    UPDATE user_context_unigram SET effective_frequency = \
    CASE WHEN effective_frequency * ?1 < ?2 THEN 0.0 ELSE effective_frequency * ?1 END";
const DECAY_CONTEXT_BIGRAM_SQL: &str = "\
    UPDATE user_context_bigram SET effective_frequency = \
    CASE WHEN effective_frequency * ?1 < ?2 THEN 0.0 ELSE effective_frequency * ?1 END";

pub(super) fn write_mutations(
    connection: &mut Connection,
    limits: &StoreLimits,
    mutations: &[EventMutation],
) -> Result<(), YivacyError> {
    let transaction = connection.transaction().map_err(map_io)?;
    {
        let mut decay_entry_stmt = transaction
            .prepare_cached(DECAY_ENTRY_SQL)
            .map_err(map_io)?;
        let mut decay_perm_stmt = transaction
            .prepare_cached(DECAY_PERMANENT_SQL)
            .map_err(map_io)?;
        let mut decay_unigram_stmt = transaction
            .prepare_cached(DECAY_CONTEXT_UNIGRAM_SQL)
            .map_err(map_io)?;
        let mut decay_bigram_stmt = transaction
            .prepare_cached(DECAY_CONTEXT_BIGRAM_SQL)
            .map_err(map_io)?;
        let mut entry_stmt = transaction
            .prepare_cached(UPSERT_ENTRY_PRESERVE_READING_SQL)
            .map_err(map_io)?;
        let mut perm_stmt = transaction
            .prepare_cached(UPSERT_PERMANENT_PRESERVE_READING_SQL)
            .map_err(map_io)?;
        let mut delete_entry_stmt = transaction
            .prepare_cached(DELETE_ENTRY_SQL)
            .map_err(map_io)?;
        let mut unigram_stmt = transaction
            .prepare_cached(UPSERT_CONTEXT_UNIGRAM_SQL)
            .map_err(map_io)?;
        let mut bigram_stmt = transaction
            .prepare_cached(UPSERT_CONTEXT_BIGRAM_SQL)
            .map_err(map_io)?;
        let mut delete_unigram_stmt = transaction
            .prepare_cached(DELETE_CONTEXT_UNIGRAM_SQL)
            .map_err(map_io)?;
        let mut delete_bigram_stmt = transaction
            .prepare_cached(DELETE_CONTEXT_BIGRAM_SQL)
            .map_err(map_io)?;

        for mutation in mutations {
            if let Some(factor) = mutation.decay_factor {
                let min_eff = limits.min_effective_frequency;
                decay_entry_stmt
                    .execute(params![factor, min_eff])
                    .map_err(map_io)?;
                decay_perm_stmt
                    .execute(params![factor, min_eff])
                    .map_err(map_io)?;
                decay_unigram_stmt
                    .execute(params![factor, min_eff])
                    .map_err(map_io)?;
                decay_bigram_stmt
                    .execute(params![factor, min_eff])
                    .map_err(map_io)?;
            }
            for phrase in &mutation.phrases {
                match phrase {
                    PhraseMutation::UpsertFrequency {
                        code,
                        text,
                        counters,
                        source,
                        reading,
                    } => {
                        entry_stmt
                            .execute(params![
                                code,
                                text,
                                counters.frequency,
                                counters.effective_frequency,
                                source_value(*source),
                                encode_reading(reading),
                            ])
                            .map_err(map_io)?;
                    }
                    PhraseMutation::UpsertPermanent {
                        code,
                        text,
                        counters,
                        reading,
                    }
                    | PhraseMutation::Promote {
                        code,
                        text,
                        counters,
                        reading,
                    } => {
                        perm_stmt
                            .execute(params![
                                code,
                                text,
                                counters.frequency,
                                counters.effective_frequency,
                                encode_reading(reading),
                            ])
                            .map_err(map_io)?;
                        if matches!(phrase, PhraseMutation::Promote { .. }) {
                            delete_entry_stmt
                                .execute(params![code, text])
                                .map_err(map_io)?;
                        }
                    }
                }
            }
            for context in &mutation.contexts {
                match context {
                    ContextMutation::Unigram { word, counters } => {
                        unigram_stmt
                            .execute(params![
                                word,
                                counters.frequency,
                                counters.effective_frequency
                            ])
                            .map_err(map_io)?;
                    }
                    ContextMutation::Bigram {
                        previous_word,
                        next_word,
                        counters,
                    } => {
                        bigram_stmt
                            .execute(params![
                                previous_word,
                                next_word,
                                counters.frequency,
                                counters.effective_frequency,
                            ])
                            .map_err(map_io)?;
                    }
                    ContextMutation::DeleteUnigram { word } => {
                        delete_unigram_stmt.execute(params![word]).map_err(map_io)?;
                    }
                    ContextMutation::DeleteBigram {
                        previous_word,
                        next_word,
                    } => {
                        delete_bigram_stmt
                            .execute(params![previous_word, next_word])
                            .map_err(map_io)?;
                    }
                }
            }
        }
    }
    transaction.commit().map_err(map_io)
}

const FREQUENCY_TABLES: [&str; 3] = ["user_entry", "user_context_unigram", "user_context_bigram"];
const PERMANENT_TABLES: [&str; 1] = ["user_permanent_entry"];
const OVERRIDE_TABLES: [&str; 1] = ["user_candidate_override"];
const ALL_TABLES: [&str; 5] = [
    "user_entry",
    "user_permanent_entry",
    "user_context_unigram",
    "user_context_bigram",
    "user_candidate_override",
];

fn clear_tables(transaction: &Transaction<'_>, tables: &[&str]) -> Result<(), YivacyError> {
    for table in tables {
        let statement = format!("DELETE FROM {table}");
        transaction.execute(&statement, []).map_err(map_io)?;
    }
    Ok(())
}

pub(super) fn commit_with_overlay(
    transaction: rusqlite::Transaction<'_>,
    limits: StoreLimits,
) -> Result<UserOverlay, YivacyError> {
    let overlay = load_overlay(&transaction, limits)?;
    transaction.commit().map_err(map_io)?;
    Ok(overlay)
}

pub(super) fn clear_user_rows(
    connection: &mut Connection,
    limits: StoreLimits,
    scope: UserDictionaryClearScope,
) -> Result<UserOverlay, YivacyError> {
    let transaction = connection.transaction().map_err(map_io)?;
    let tables: &[&str] = match scope {
        UserDictionaryClearScope::Frequency => &FREQUENCY_TABLES,
        UserDictionaryClearScope::Permanent => &PERMANENT_TABLES,
        UserDictionaryClearScope::All => &ALL_TABLES,
    };
    clear_tables(&transaction, tables)?;
    commit_with_overlay(transaction, limits)
}

fn layer_table(layer: UserDictionaryLayer) -> &'static str {
    match layer {
        UserDictionaryLayer::Frequency => "user_entry",
        UserDictionaryLayer::Permanent => "user_permanent_entry",
    }
}

fn page_order_by(sort: UserDictionarySort) -> &'static str {
    match sort {
        UserDictionarySort::Frequency => "frequency DESC, code, text",
        UserDictionarySort::Insertion => "rowid",
        UserDictionarySort::Alphabetical => "code, text",
    }
}

fn page_predicate(search: &str) -> Option<&'static str> {
    (!search.is_empty())
        .then_some("(instr(lower(code), lower(?1)) > 0 OR instr(lower(text), lower(?1)) > 0)")
}

fn map_dictionary_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<UserDictionaryRow> {
    let frequency = row.get::<_, Option<i64>>(2)?.map(|value| value as u64);
    Ok(UserDictionaryRow {
        code: row.get::<_, String>(0)?,
        text: row.get::<_, String>(1)?,
        frequency,
    })
}

pub(super) fn read_dictionary_page(
    connection: &Connection,
    layer: UserDictionaryLayer,
    offset: u64,
    page_size: u8,
    sort: UserDictionarySort,
    search: &str,
) -> Result<UserDictionaryPage, YivacyError> {
    let offset = i64::try_from(offset).map_err(|_| YivacyError::new(ErrorCode::InvalidInput))?;
    let table = layer_table(layer);
    let search = search.trim();
    let predicate = page_predicate(search);
    let total_count: i64 = match predicate {
        Some(predicate) => connection
            .query_row(
                &format!("SELECT COUNT(*) FROM {table} WHERE {predicate}"),
                params![search],
                |row| row.get(0),
            )
            .map_err(map_io)?,
        None => connection
            .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                row.get(0)
            })
            .map_err(map_io)?,
    };
    if page_size == 0 {
        return Ok(UserDictionaryPage {
            total_count: total_count as u64,
            entries: Vec::new(),
        });
    }
    let order_by = page_order_by(sort);
    let mut statement = match predicate {
        Some(predicate) => connection.prepare(&format!(
            "SELECT code, text, frequency FROM {table} WHERE {predicate} \
             ORDER BY {order_by} LIMIT ?2 OFFSET ?3"
        )),
        None => connection.prepare(&format!(
            "SELECT code, text, frequency FROM {table} ORDER BY {order_by} LIMIT ?1 OFFSET ?2"
        )),
    }
    .map_err(map_io)?;
    let rows = match predicate {
        Some(_) => statement.query_map(
            params![search, i64::from(page_size), offset],
            map_dictionary_row,
        ),
        None => statement.query_map(params![i64::from(page_size), offset], map_dictionary_row),
    }
    .map_err(map_io)?;
    let entries = rows
        .map(|row| row.map_err(map_io))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(UserDictionaryPage {
        total_count: total_count as u64,
        entries,
    })
}

pub(super) fn delete_dictionary_entry(
    connection: &mut Connection,
    limits: StoreLimits,
    layer: UserDictionaryLayer,
    code: &str,
    text: &str,
) -> Result<(u64, UserOverlay), YivacyError> {
    let transaction = connection.transaction().map_err(map_io)?;
    let table = layer_table(layer);
    let deleted = transaction
        .execute(
            &format!("DELETE FROM {table} WHERE code = ?1 AND text = ?2"),
            params![code, text],
        )
        .map_err(map_io)? as u64;
    let overlay = commit_with_overlay(transaction, limits)?;
    Ok((deleted, overlay))
}

/// Changes the stored usage count of one row in `layer` by `delta`.
pub(super) fn adjust_dictionary_frequency(
    connection: &mut Connection,
    limits: StoreLimits,
    layer: UserDictionaryLayer,
    code: &str,
    text: &str,
    delta: i64,
) -> Result<UserOverlay, YivacyError> {
    if !valid_entry(code, text) {
        return Err(YivacyError::new(ErrorCode::InvalidInput));
    }
    let table = layer_table(layer);
    let transaction = connection.transaction().map_err(map_io)?;
    let current = transaction
        .query_row(
            &format!(
                "SELECT frequency, effective_frequency FROM {table} WHERE code = ?1 AND text = ?2"
            ),
            params![code, text],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, f64>(1)?)),
        )
        .ok();
    let (frequency, effective_frequency) = match current {
        Some((frequency, effective_frequency)) => (
            frequency.saturating_add(delta).clamp(0, limits.count_limit),
            (effective_frequency + delta as f64).clamp(0.0, limits.count_limit as f64),
        ),
        None => (
            delta.clamp(0, limits.count_limit),
            (delta as f64).clamp(0.0, limits.count_limit as f64),
        ),
    };
    let upsert = match layer {
        UserDictionaryLayer::Frequency => UPSERT_ENTRY_PRESERVE_READING_SQL,
        UserDictionaryLayer::Permanent => UPSERT_PERMANENT_PRESERVE_READING_SQL,
    };
    match layer {
        UserDictionaryLayer::Frequency => {
            transaction
                .execute(
                    upsert,
                    params![
                        code,
                        text,
                        frequency,
                        effective_frequency,
                        source_value(CandidateSource::Dictionary),
                        ""
                    ],
                )
                .map_err(map_io)?;
        }
        UserDictionaryLayer::Permanent => {
            transaction
                .execute(
                    upsert,
                    params![code, text, frequency, effective_frequency, ""],
                )
                .map_err(map_io)?;
        }
    }
    commit_with_overlay(transaction, limits)
}

pub(super) fn upsert_override(
    connection: &mut Connection,
    limits: StoreLimits,
    code: &str,
    text: &str,
    candidate_override: CandidateOverride,
) -> Result<UserOverlay, YivacyError> {
    // Stored overrides must stay export-valid: a backup carrying a malformed key
    // or a weight outside its fixed tier would fail validation on the next merge.
    if !valid_entry(code, text) {
        return Err(YivacyError::new(ErrorCode::InvalidInput));
    }
    let transaction = connection.transaction().map_err(map_io)?;
    transaction
        .execute(
            "INSERT INTO user_candidate_override(code, text, kind, weight) \
             VALUES (?1, ?2, ?3, ?4) \
             ON CONFLICT(code, text) DO UPDATE SET \
               kind = excluded.kind, weight = excluded.weight",
            params![
                code,
                text,
                candidate_override.kind.as_i64(),
                candidate_override.weight
            ],
        )
        .map_err(map_io)?;
    commit_with_overlay(transaction, limits)
}

pub(super) fn delete_override(
    connection: &mut Connection,
    limits: StoreLimits,
    code: &str,
    text: &str,
) -> Result<UserOverlay, YivacyError> {
    let transaction = connection.transaction().map_err(map_io)?;
    transaction
        .execute(
            "DELETE FROM user_candidate_override WHERE code = ?1 AND text = ?2",
            params![code, text],
        )
        .map_err(map_io)?;
    commit_with_overlay(transaction, limits)
}

pub(super) fn clear_overrides(
    connection: &mut Connection,
    limits: StoreLimits,
) -> Result<UserOverlay, YivacyError> {
    let transaction = connection.transaction().map_err(map_io)?;
    clear_tables(&transaction, &OVERRIDE_TABLES)?;
    commit_with_overlay(transaction, limits)
}

pub(super) fn read_override_page(
    connection: &Connection,
    offset: u64,
    page_size: u8,
) -> Result<CandidateOverridePage, YivacyError> {
    let offset = i64::try_from(offset).map_err(|_| YivacyError::new(ErrorCode::InvalidInput))?;
    let total_count: i64 = connection
        .query_row("SELECT COUNT(*) FROM user_candidate_override", [], |row| {
            row.get(0)
        })
        .map_err(map_io)?;
    if page_size == 0 {
        return Ok(CandidateOverridePage {
            total_count: total_count as u64,
            entries: Vec::new(),
        });
    }
    let mut statement = connection
        .prepare(
            "SELECT code, text, kind, weight FROM user_candidate_override \
             ORDER BY code, text LIMIT ?1 OFFSET ?2",
        )
        .map_err(map_io)?;
    let mut rows = statement
        .query(params![i64::from(page_size), offset])
        .map_err(map_io)?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next().map_err(map_io)? {
        entries.push(map_override_row(row)?);
    }
    Ok(CandidateOverridePage {
        total_count: total_count as u64,
        entries,
    })
}

pub(super) fn source_value(source: CandidateSource) -> i64 {
    match source {
        CandidateSource::Dictionary => 1,
        CandidateSource::Fallback => 2,
        CandidateSource::Generated => 3,
    }
}

fn source_from_i64(value: Option<i64>) -> rusqlite::Result<Option<CandidateSource>> {
    match value {
        Some(1) => Ok(Some(CandidateSource::Dictionary)),
        Some(2) => Ok(Some(CandidateSource::Fallback)),
        Some(3) => Ok(Some(CandidateSource::Generated)),
        Some(_) => Err(rusqlite::Error::InvalidQuery),
        None => Ok(None),
    }
}

pub(super) fn encode_reading(reading: &[String]) -> String {
    reading.join(" ")
}

pub(super) fn decode_reading(raw: &str) -> Vec<String> {
    if raw.is_empty() {
        Vec::new()
    } else {
        raw.split(' ').map(str::to_owned).collect()
    }
}

pub(super) fn map_io(error: impl std::fmt::Display) -> YivacyError {
    #[cfg(test)]
    eprintln!("learning write failed: {error}");
    #[cfg(not(test))]
    let _ = error;
    YivacyError::new(ErrorCode::Io)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(storage);
}
