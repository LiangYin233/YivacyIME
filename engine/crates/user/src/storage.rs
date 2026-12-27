//! SQLite schema, dictionary management, and learning persistence.

use super::data::{
    UserContextBigram, UserDataEntry, UserDataExport, UserDictionaryClearScope,
    UserDictionaryLayer, UserDictionaryPage, UserDictionaryRow, valid_entry,
};
use super::overlay::{
    ContextMutation, EventMutation, LayerEntry, PhraseMutation, PhraseOperation, UserOverlay,
};
use super::policy::{Counters, StoreLimits, is_mature_permanent};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::path::Path;
use std::time::Duration;
use yivacy_rules::{
    CandidateOverrideKind, CandidateOverridePage, CandidateOverrideRow, Page,
    UserContextBigramPage, UserContextBigramRow, UserDictionarySort,
};
use yivacy_types::{CandidateSource, ErrorCode, ErrorDetail, UserStoreError, YivacyError};

pub(super) fn parse_user_export(bytes: &[u8]) -> Result<UserDataExport, YivacyError> {
    serde_json::from_slice(bytes).map_err(|_| {
        YivacyError::with_detail(
            ErrorCode::Parse,
            ErrorDetail::UserStore(UserStoreError::ExportJson),
        )
    })
}

pub(super) fn open_connection(
    limits: &StoreLimits,
    path: &Path,
) -> Result<Connection, YivacyError> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(|error| {
            log_write_failure(&error);
            YivacyError::with_detail(
                ErrorCode::Io,
                ErrorDetail::UserStore(UserStoreError::CreateDir),
            )
        })?;
    }
    let connection = Connection::open(path).map_err(map_sqlite_stage(|sqlite_code| {
        UserStoreError::OpenDb { sqlite_code }
    }))?;
    connection
        .busy_timeout(Duration::from_millis(limits.sqlite_busy_timeout_ms))
        .map_err(map_sqlite_stage(|sqlite_code| {
            UserStoreError::BusyTimeout { sqlite_code }
        }))?;
    create_user_tables(&connection)?;
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .map_err(map_sqlite_stage(|sqlite_code| UserStoreError::PragmaWal {
            sqlite_code,
        }))?;
    Ok(connection)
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
        .map_err(map_sqlite_stage(|sqlite_code| UserStoreError::SchemaInit {
            sqlite_code,
        }))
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
    mut visit: impl FnMut(PhraseRow, CandidateSource),
) -> Result<(), YivacyError> {
    let mut statement = connection
        .prepare(
            "SELECT code, text, frequency, effective_frequency, source, reading \
             FROM user_entry ORDER BY effective_frequency DESC, frequency DESC, code, text LIMIT ?1",
        )
        .map_err(map_io)?;
    let rows = statement
        .query_map([limits.max_context_entries as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, f64>(3)?,
                source_from_i64(row.get::<_, i64>(4)?)?,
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
            source,
        );
    }
    Ok(())
}

fn visit_permanent_phrase_rows(
    connection: &Connection,
    limits: &StoreLimits,
    mut visit: impl FnMut(PhraseRow),
) -> Result<(), YivacyError> {
    let mut statement = connection
        .prepare(
            "SELECT code, text, frequency, reading, effective_frequency \
             FROM user_permanent_entry ORDER BY code, text",
        )
        .map_err(map_io)?;
    let mut rows = statement.query([]).map_err(map_io)?;
    while let Some(row) = rows.next().map_err(map_io)? {
        let code: String = row.get(0).map_err(map_io)?;
        let text: String = row.get(1).map_err(map_io)?;
        if valid_entry(&code, &text) {
            visit(PhraseRow {
                code,
                text,
                reading: decode_reading(&row.get::<_, String>(3).map_err(map_io)?),
                counters: Counters::from_raw(
                    row.get(2).map_err(map_io)?,
                    row.get(4).map_err(map_io)?,
                    limits,
                ),
            });
        }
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
             FROM user_context_bigram ORDER BY effective_frequency DESC, frequency DESC, previous_word, next_word LIMIT ?1",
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
    })?;
    visit_context_bigram_rows(connection, &limits, |previous_word, next_word, counters| {
        overlay.insert_loaded_bigram(previous_word, next_word, counters);
    })?;
    visit_override_rows(connection, |row| {
        overlay.insert_loaded_override(row.code, row.text, row.kind);
    })?;
    overlay.rebuild_phrase_indexes();
    Ok(overlay)
}

pub(super) fn export_json(
    connection: &Connection,
    limits: &StoreLimits,
) -> Result<Vec<u8>, YivacyError> {
    let export = read_export_data(connection, limits)?;
    serde_json::to_vec_pretty(&export).map_err(|_| {
        YivacyError::with_detail(
            ErrorCode::Internal,
            ErrorDetail::UserStore(UserStoreError::ExportEncode),
        )
    })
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

pub(super) const UPSERT_CONTEXT_BIGRAM_SQL: &str = "\
    INSERT INTO user_context_bigram(previous_word, next_word, frequency, effective_frequency) \
    VALUES (?1, ?2, ?3, ?4) \
    ON CONFLICT(previous_word, next_word) DO UPDATE SET \
      frequency = excluded.frequency, effective_frequency = excluded.effective_frequency";

const DELETE_ENTRY_SQL: &str = "DELETE FROM user_entry WHERE code = ?1 AND text = ?2";
const DELETE_PERMANENT_SQL: &str = "DELETE FROM user_permanent_entry WHERE code = ?1 AND text = ?2";
const DELETE_CONTEXT_BIGRAM_SQL: &str =
    "DELETE FROM user_context_bigram WHERE previous_word = ?1 AND next_word = ?2";
const DECAY_ENTRY_SQL: &str = "\
    UPDATE user_entry SET effective_frequency = \
    CASE WHEN effective_frequency * ?1 < ?2 THEN 0.0 ELSE effective_frequency * ?1 END";
const DECAY_PERMANENT_SQL: &str = "\
    UPDATE user_permanent_entry SET effective_frequency = \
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
        let mut delete_perm_stmt = transaction
            .prepare_cached(DELETE_PERMANENT_SQL)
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
        let mut bigram_stmt = transaction
            .prepare_cached(UPSERT_CONTEXT_BIGRAM_SQL)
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
                decay_bigram_stmt
                    .execute(params![factor, min_eff])
                    .map_err(map_io)?;
            }
            for phrase in &mutation.phrases {
                match phrase {
                    PhraseMutation::DeleteFrequency(code, text) => {
                        delete_entry_stmt
                            .execute(params![code, text])
                            .map_err(map_io)?;
                    }
                    PhraseMutation::DeleteProbation(code, text) => {
                        delete_perm_stmt
                            .execute(params![code, text])
                            .map_err(map_io)?;
                    }
                    PhraseMutation::Upsert {
                        code,
                        text,
                        counters,
                        reading,
                        operation,
                    } => match operation {
                        PhraseOperation::Frequency(source) => {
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
                        PhraseOperation::Permanent => {
                            perm_stmt
                                .execute(params![
                                    code,
                                    text,
                                    counters.frequency,
                                    counters.effective_frequency,
                                    encode_reading(reading),
                                ])
                                .map_err(map_io)?;
                        }
                    },
                }
            }
            for context in &mutation.contexts {
                match context {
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

const ALL_TABLES: [&str; 4] = [
    "user_entry",
    "user_permanent_entry",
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

fn in_transaction<T>(
    connection: &mut Connection,
    op: impl FnOnce(&Transaction<'_>) -> Result<T, YivacyError>,
) -> Result<T, YivacyError> {
    let transaction = connection.transaction().map_err(map_io)?;
    let value = op(&transaction)?;
    transaction.commit().map_err(map_io)?;
    Ok(value)
}

pub(super) fn evict_coldest_sql_rows(
    transaction: &Transaction<'_>,
    table: &str,
    keys: &str,
    extra_eviction: impl FnOnce(usize) -> usize,
) -> Result<(), YivacyError> {
    let count: i64 = transaction
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .map_err(map_io)?;
    let remove = extra_eviction(count as usize);
    if remove > 0 {
        let sql = format!(
            "DELETE FROM {table} WHERE rowid IN (SELECT rowid FROM {table} \
             ORDER BY effective_frequency, frequency, {keys} LIMIT ?1)"
        );
        transaction.execute(&sql, [remove as i64]).map_err(map_io)?;
    }
    Ok(())
}

fn evict_coldest_frequency_rows(
    transaction: &Transaction<'_>,
    limits: StoreLimits,
) -> Result<Vec<(String, String)>, YivacyError> {
    let count: i64 = transaction
        .query_row("SELECT COUNT(*) FROM user_entry", [], |row| row.get(0))
        .map_err(map_io)?;
    let count = count as usize;
    if count < limits.max_context_entries {
        return Ok(Vec::new());
    }
    let remove = limits.eviction_count(count);
    let mut statement = transaction
        .prepare(
            "DELETE FROM user_entry WHERE rowid IN (SELECT rowid FROM user_entry \
             ORDER BY effective_frequency, frequency, code, text LIMIT ?1) \
             RETURNING code, text",
        )
        .map_err(map_io)?;
    let mut rows = statement.query([remove as i64]).map_err(map_io)?;
    let mut evicted = Vec::with_capacity(remove);
    while let Some(row) = rows.next().map_err(map_io)? {
        evicted.push((row.get(0).map_err(map_io)?, row.get(1).map_err(map_io)?));
    }
    Ok(evicted)
}

pub(super) fn clear_user_rows(
    connection: &mut Connection,
    scope: UserDictionaryClearScope,
) -> Result<(), YivacyError> {
    let tables: &[&str] = match scope {
        UserDictionaryClearScope::Frequency => &["user_entry"],
        UserDictionaryClearScope::Permanent => &["user_permanent_entry"],
        UserDictionaryClearScope::ContextBigram => &["user_context_bigram"],
        UserDictionaryClearScope::All => &ALL_TABLES,
    };
    in_transaction(connection, |transaction| clear_tables(transaction, tables))
}

fn layer_table(layer: UserDictionaryLayer) -> &'static str {
    match layer {
        UserDictionaryLayer::Frequency => "user_entry",
        UserDictionaryLayer::Permanent => "user_permanent_entry",
    }
}

fn read_table_page<T>(
    connection: &Connection,
    table: &str,
    columns: &str,
    order: &str,
    search: Option<(&str, &str, &str)>,
    (offset, page_size): (u64, u8),
    mut map: impl FnMut(&rusqlite::Row<'_>) -> Result<T, YivacyError>,
) -> Result<Page<T>, YivacyError> {
    let offset = i64::try_from(offset).map_err(|_| YivacyError::new(ErrorCode::InvalidInput))?;
    let search_term = search.map(|(_, _, term)| term.trim()).unwrap_or("");
    let filter = match search {
        Some((first, second, _)) if !search_term.is_empty() => format!(
            " WHERE instr(lower({first}),lower(?1)) > 0 OR instr(lower({second}),lower(?1)) > 0"
        ),
        _ => String::new(),
    };
    let mut args: Vec<&dyn rusqlite::ToSql> = Vec::new();
    if !search_term.is_empty() {
        args.push(&search_term);
    }
    let count = connection
        .query_row(
            &format!("SELECT COUNT(*) FROM {table}{filter}"),
            args.as_slice(),
            |row| row.get::<_, i64>(0).map(|count| count as u64),
        )
        .map_err(map_io)?;
    if page_size == 0 {
        return Ok(Page {
            total_count: count,
            entries: Vec::new(),
        });
    }
    let sql = format!("SELECT {columns} FROM {table}{filter} ORDER BY {order} LIMIT ? OFFSET ?");
    let limit = i64::from(page_size);
    args.extend([&limit as &dyn rusqlite::ToSql, &offset]);
    let mut statement = connection.prepare(&sql).map_err(map_io)?;
    let mut rows = statement.query(args.as_slice()).map_err(map_io)?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next().map_err(map_io)? {
        entries.push(map(row)?);
    }
    Ok(Page {
        total_count: count,
        entries,
    })
}

fn read_page<T>(
    connection: &Connection,
    table: &str,
    offset: u64,
    page_size: u8,
    sort: UserDictionarySort,
    search: &str,
    mut map: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> Result<Page<T>, YivacyError> {
    let (first, second) = if table == "user_context_bigram" {
        ("previous_word", "next_word")
    } else {
        ("code", "text")
    };
    let columns = format!("{first}, {second}, frequency");
    let order = match sort {
        UserDictionarySort::Frequency => format!("frequency DESC, {first}, {second}"),
        UserDictionarySort::Insertion => "rowid".to_owned(),
        UserDictionarySort::Alphabetical => format!("{first}, {second}"),
    };
    read_table_page(
        connection,
        table,
        &columns,
        &order,
        Some((first, second, search)),
        (offset, page_size),
        |row| map(row).map_err(map_io),
    )
}

pub(super) fn read_dictionary_page(
    connection: &Connection,
    layer: UserDictionaryLayer,
    offset: u64,
    page_size: u8,
    sort: UserDictionarySort,
    search: &str,
) -> Result<UserDictionaryPage, YivacyError> {
    read_page(
        connection,
        layer_table(layer),
        offset,
        page_size,
        sort,
        search,
        |row| {
            let text: String = row.get(1)?;
            let frequency: i64 = row.get(2)?;
            let probation =
                layer == UserDictionaryLayer::Permanent && !is_mature_permanent(&text, frequency);
            Ok(UserDictionaryRow {
                code: row.get(0)?,
                text,
                frequency: Some(frequency as u64),
                probation,
            })
        },
    )
}

pub(super) fn read_bigram_page(
    connection: &Connection,
    offset: u64,
    page_size: u8,
    sort: UserDictionarySort,
    search: &str,
) -> Result<UserContextBigramPage, YivacyError> {
    read_page(
        connection,
        "user_context_bigram",
        offset,
        page_size,
        sort,
        search,
        |row| {
            Ok(UserContextBigramRow {
                previous_word: row.get(0)?,
                next_word: row.get(1)?,
                frequency: row.get::<_, i64>(2)? as u64,
            })
        },
    )
}

pub(super) fn delete_bigram(
    connection: &mut Connection,
    previous_word: &str,
    next_word: &str,
) -> Result<u64, YivacyError> {
    in_transaction(connection, |transaction| {
        transaction
            .execute(DELETE_CONTEXT_BIGRAM_SQL, params![previous_word, next_word])
            .map(|deleted| deleted as u64)
            .map_err(map_io)
    })
}

pub(super) fn delete_dictionary_entry(
    connection: &mut Connection,
    layer: UserDictionaryLayer,
    code: &str,
    text: &str,
) -> Result<u64, YivacyError> {
    let table = layer_table(layer);
    in_transaction(connection, |transaction| {
        transaction
            .execute(
                &format!("DELETE FROM {table} WHERE code = ?1 AND text = ?2"),
                params![code, text],
            )
            .map(|deleted| deleted as u64)
            .map_err(map_io)
    })
}

/// Changes the stored usage count of one row in `layer` by `delta`.
///
/// Returns `Some((counters, evicted_frequency_rows))` when a row was written,
pub(super) struct FrequencyAdjustment {
    pub(super) counters: Counters,
    pub(super) evicted: Vec<(String, String)>,
}

/// or `None` when the frequency cap is zero for a new dynamic entry.
pub(super) fn adjust_dictionary_frequency(
    connection: &mut Connection,
    limits: StoreLimits,
    layer: UserDictionaryLayer,
    code: &str,
    text: &str,
    delta: i64,
) -> Result<Option<FrequencyAdjustment>, YivacyError> {
    if !valid_entry(code, text) {
        return Err(YivacyError::new(ErrorCode::InvalidInput));
    }
    let table = layer_table(layer);
    in_transaction(connection, |transaction| {
        let current = transaction
            .query_row(
                &format!(
                    "SELECT frequency, effective_frequency FROM {table} WHERE code = ?1 AND text = ?2"
                ),
                params![code, text],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, f64>(1)?)),
            )
            .optional()
            .map_err(map_io)?;
        let evicted = if layer == UserDictionaryLayer::Frequency && current.is_none() {
            if limits.max_context_entries == 0 {
                return Ok(None);
            }
            evict_coldest_frequency_rows(transaction, limits)?
        } else {
            Vec::new()
        };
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
        match layer {
            UserDictionaryLayer::Frequency => {
                transaction
                    .execute(
                        UPSERT_ENTRY_PRESERVE_READING_SQL,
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
                        UPSERT_PERMANENT_PRESERVE_READING_SQL,
                        params![code, text, frequency, effective_frequency, ""],
                    )
                    .map_err(map_io)?;
            }
        }
        Ok(Some(FrequencyAdjustment {
            counters: Counters {
                frequency,
                effective_frequency,
            },
            evicted,
        }))
    })
}

pub(super) fn upsert_override(
    connection: &mut Connection,
    code: &str,
    text: &str,
    kind: CandidateOverrideKind,
) -> Result<(), YivacyError> {
    if !valid_entry(code, text) {
        return Err(YivacyError::new(ErrorCode::InvalidInput));
    }
    in_transaction(connection, |transaction| {
        transaction
            .execute(
                "INSERT INTO user_candidate_override(code, text, kind, weight) \
                 VALUES (?1, ?2, ?3, 0) \
                 ON CONFLICT(code, text) DO UPDATE SET \
                   kind = excluded.kind, weight = excluded.weight",
                params![code, text, kind.as_i64()],
            )
            .map_err(map_io)?;
        Ok(())
    })
}

pub(super) fn delete_override(
    connection: &mut Connection,
    code: &str,
    text: &str,
) -> Result<(), YivacyError> {
    in_transaction(connection, |transaction| {
        transaction
            .execute(
                "DELETE FROM user_candidate_override WHERE code = ?1 AND text = ?2",
                params![code, text],
            )
            .map_err(map_io)?;
        Ok(())
    })
}

pub(super) fn clear_overrides(connection: &mut Connection) -> Result<(), YivacyError> {
    in_transaction(connection, |transaction| {
        clear_tables(transaction, &["user_candidate_override"])
    })
}

pub(super) fn read_override_page(
    connection: &Connection,
    offset: u64,
    page_size: u8,
) -> Result<CandidateOverridePage, YivacyError> {
    read_table_page(
        connection,
        "user_candidate_override",
        "code, text, kind, weight",
        "code, text",
        None,
        (offset, page_size),
        map_override_row,
    )
}

pub(super) fn source_value(source: CandidateSource) -> i64 {
    match source {
        CandidateSource::Dictionary => 1,
        CandidateSource::Fallback => 2,
        CandidateSource::Generated => 3,
    }
}

fn source_from_i64(value: i64) -> rusqlite::Result<CandidateSource> {
    match value {
        1 => Ok(CandidateSource::Dictionary),
        2 => Ok(CandidateSource::Fallback),
        3 => Ok(CandidateSource::Generated),
        _ => Err(rusqlite::Error::InvalidQuery),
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

fn sqlite_extended_code(error: &rusqlite::Error) -> i32 {
    match error {
        rusqlite::Error::SqliteFailure(ffi_err, _) => ffi_err.extended_code.get(),
        _ => 0,
    }
}

fn log_write_failure(error: &impl std::fmt::Display) {
    #[cfg(test)]
    eprintln!("learning write failed: {error}");
    #[cfg(not(test))]
    let _ = error;
}

fn map_sqlite_stage(
    detail: impl FnOnce(i32) -> UserStoreError,
) -> impl FnOnce(rusqlite::Error) -> YivacyError {
    move |error| {
        log_write_failure(&error);
        YivacyError::with_detail(
            ErrorCode::Io,
            ErrorDetail::UserStore(detail(sqlite_extended_code(&error))),
        )
    }
}

pub(super) fn map_io(error: rusqlite::Error) -> YivacyError {
    map_sqlite_stage(|sqlite_code| UserStoreError::Sqlite { sqlite_code })(error)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(storage);
}
