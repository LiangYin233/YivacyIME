//! SQLite schema, dictionary management, and learning transactions.

use super::data::{
    valid_entry, UserDataExport, UserDictionaryClearScope, UserDictionaryLayer, UserDictionaryPage,
    UserDictionaryRow,
};
use super::overlay::{OverlayEntry, PermanentOverlayEntry, UserOverlay};
use super::policy::{ContextKey, ContextSlot, Counters, EntryKey, EventPlan, LearningTarget};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::path::Path;
use std::time::Duration;
use yivacy_types::{CandidateSource, ErrorCode, LearningEvent, YivacyError};

pub(super) fn parse_user_export(bytes: &[u8]) -> Result<UserDataExport, YivacyError> {
    serde_json::from_slice(bytes).map_err(|_| YivacyError::new(ErrorCode::Parse))
}

pub(super) fn open_connection(
    parameters: &yivacy_rules::LearningParameters,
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
        .busy_timeout(Duration::from_millis(parameters.sqlite_busy_timeout_ms))
        .map_err(map_io)?;
    create_user_tables(&connection)?;
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .map_err(map_io)?;
    Ok(connection)
}

fn create_user_tables(connection: &Connection) -> Result<(), YivacyError> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS user_entry (\
               code TEXT NOT NULL, text TEXT NOT NULL, frequency INTEGER NOT NULL,\
               effective_frequency REAL NOT NULL DEFAULT 0.0,\
               source INTEGER NOT NULL,\
               reading_json TEXT NOT NULL DEFAULT '[]', PRIMARY KEY(code, text)\
             );\
             CREATE TABLE IF NOT EXISTS user_permanent_entry (\
               code TEXT NOT NULL, text TEXT NOT NULL, frequency INTEGER NOT NULL,\
               effective_frequency REAL NOT NULL DEFAULT 0.0,\
               reading_json TEXT NOT NULL,\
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
             );",
        )
        .map_err(map_io)
}

pub(super) fn load_overlay(
    connection: &Connection,
    parameters: std::sync::Arc<yivacy_rules::LearningParameters>,
) -> Result<UserOverlay, YivacyError> {
    let mut overlay = UserOverlay {
        parameters: std::sync::Arc::clone(&parameters),
        ..UserOverlay::default()
    };
    {
        let mut statement = connection
            .prepare(
                "SELECT code, text, frequency, effective_frequency, source, reading_json \
                 FROM user_entry ORDER BY code, text",
            )
            .map_err(map_io)?;
        let rows = statement
            .query_map([], |row| {
                let reading_json = row.get::<_, String>(5)?;
                let reading = serde_json::from_str(&reading_json)
                    .map_err(|_| rusqlite::Error::InvalidQuery)?;
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, f64>(3)?,
                    source_from_i64(row.get::<_, Option<i64>>(4)?)?,
                    reading,
                ))
            })
            .map_err(map_io)?;
        for row in rows {
            let (code, text, frequency, effective_frequency, source, reading) =
                row.map_err(map_io)?;
            if valid_entry(&code, &text) {
                overlay.counts.insert(
                    (code, text),
                    OverlayEntry {
                        counters: Counters::from_raw(
                            frequency,
                            effective_frequency,
                            parameters.as_ref(),
                        ),
                        source: source.ok_or_else(|| YivacyError::new(ErrorCode::Io))?,
                        reading,
                    },
                );
            }
        }
    }
    {
        let mut statement = connection
            .prepare(
                "SELECT code, text, frequency, effective_frequency, reading_json \
                 FROM user_permanent_entry ORDER BY code, text",
            )
            .map_err(map_io)?;
        let rows = statement
            .query_map([], |row| {
                let reading_json = row.get::<_, String>(4)?;
                let reading = serde_json::from_str(&reading_json)
                    .map_err(|_| rusqlite::Error::InvalidQuery)?;
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, f64>(3)?,
                    reading,
                ))
            })
            .map_err(map_io)?;
        for row in rows {
            let (code, text, frequency, effective_frequency, reading) = row.map_err(map_io)?;
            if valid_entry(&code, &text) {
                overlay.permanent_entries.insert(
                    (code, text),
                    PermanentOverlayEntry {
                        counters: Counters::from_raw(
                            frequency,
                            effective_frequency,
                            parameters.as_ref(),
                        ),
                        reading,
                    },
                );
            }
        }
    }
    {
        let mut statement = connection
            .prepare(
                "SELECT word, frequency, effective_frequency \
                 FROM user_context_unigram ORDER BY word LIMIT ?1",
            )
            .map_err(map_io)?;
        let limit = i64::try_from(parameters.max_context_entries).unwrap_or(i64::MAX);
        let rows = statement
            .query_map(params![limit], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, f64>(2)?,
                ))
            })
            .map_err(map_io)?;
        for row in rows {
            let (word, frequency, effective_frequency) = row.map_err(map_io)?;
            overlay.context_unigrams.insert(
                word,
                Counters::from_raw(frequency, effective_frequency, parameters.as_ref()),
            );
        }
    }
    {
        let mut statement = connection
            .prepare(
                "SELECT previous_word, next_word, frequency, effective_frequency \
                 FROM user_context_bigram ORDER BY previous_word, next_word LIMIT ?1",
            )
            .map_err(map_io)?;
        let limit = i64::try_from(parameters.max_context_entries).unwrap_or(i64::MAX);
        let rows = statement
            .query_map(params![limit], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, f64>(3)?,
                ))
            })
            .map_err(map_io)?;
        for row in rows {
            let (previous_word, next_word, frequency, effective_frequency) = row.map_err(map_io)?;
            overlay.context_bigrams.insert(
                (previous_word, next_word),
                Counters::from_raw(frequency, effective_frequency, parameters.as_ref()),
            );
        }
    }
    Ok(overlay)
}

pub(super) fn overlay_from_export(
    export: UserDataExport,
    parameters: std::sync::Arc<yivacy_rules::LearningParameters>,
) -> UserOverlay {
    let mut overlay = UserOverlay {
        parameters: std::sync::Arc::clone(&parameters),
        ..UserOverlay::default()
    };
    for entry in export.entries {
        let counters = Counters::from_raw(
            entry.frequency,
            entry.effective_frequency,
            parameters.as_ref(),
        );
        match entry.layer {
            UserDictionaryLayer::Frequency => {
                overlay.counts.insert(
                    (entry.code, entry.text),
                    OverlayEntry {
                        counters,
                        source: entry.source.expect("validated frequency entry has source"),
                        reading: entry.reading,
                    },
                );
            }
            UserDictionaryLayer::Permanent => {
                overlay.permanent_entries.insert(
                    (entry.code, entry.text),
                    PermanentOverlayEntry {
                        counters,
                        reading: entry.reading,
                    },
                );
            }
        }
    }
    for entry in export
        .context_unigrams
        .into_iter()
        .take(parameters.max_context_entries)
    {
        overlay.context_unigrams.insert(
            entry.word,
            Counters::from_raw(
                entry.frequency,
                entry.effective_frequency,
                parameters.as_ref(),
            ),
        );
    }
    for entry in export
        .context_bigrams
        .into_iter()
        .take(parameters.max_context_entries)
    {
        overlay.context_bigrams.insert(
            (entry.previous_word, entry.next_word),
            Counters::from_raw(
                entry.frequency,
                entry.effective_frequency,
                parameters.as_ref(),
            ),
        );
    }
    overlay
}

const UPSERT_ENTRY_OVERWRITE_SQL: &str = "\
    INSERT INTO user_entry(code, text, frequency, effective_frequency, source, reading_json) \
    VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
    ON CONFLICT(code, text) DO UPDATE SET \
      frequency = excluded.frequency, effective_frequency = excluded.effective_frequency, \
      source = excluded.source, reading_json = excluded.reading_json";

const UPSERT_PERMANENT_OVERWRITE_SQL: &str = "\
    INSERT INTO user_permanent_entry(code, text, frequency, effective_frequency, reading_json) \
    VALUES (?1, ?2, ?3, ?4, ?5) \
    ON CONFLICT(code, text) DO UPDATE SET \
      frequency = excluded.frequency, effective_frequency = excluded.effective_frequency, \
      reading_json = excluded.reading_json";

const UPSERT_ENTRY_PRESERVE_READING_SQL: &str = "\
    INSERT INTO user_entry(code, text, frequency, effective_frequency, source, reading_json) \
    VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
    ON CONFLICT(code, text) DO UPDATE SET \
      frequency = excluded.frequency, effective_frequency = excluded.effective_frequency, \
      source = excluded.source, \
      reading_json = CASE WHEN excluded.reading_json != '[]' \
                          THEN excluded.reading_json ELSE user_entry.reading_json END";

const UPSERT_PERMANENT_PRESERVE_READING_SQL: &str = "\
    INSERT INTO user_permanent_entry(code, text, frequency, effective_frequency, reading_json) \
    VALUES (?1, ?2, ?3, ?4, ?5) \
    ON CONFLICT(code, text) DO UPDATE SET \
      frequency = excluded.frequency, effective_frequency = excluded.effective_frequency, \
      reading_json = CASE WHEN excluded.reading_json != '[]' \
                          THEN excluded.reading_json ELSE user_permanent_entry.reading_json END";

const UPSERT_CONTEXT_UNIGRAM_SQL: &str = "\
    INSERT INTO user_context_unigram(word, frequency, effective_frequency) \
    VALUES (?1, ?2, ?3) \
    ON CONFLICT(word) DO UPDATE SET \
      frequency = excluded.frequency, effective_frequency = excluded.effective_frequency";

const UPSERT_CONTEXT_BIGRAM_SQL: &str = "\
    INSERT INTO user_context_bigram(previous_word, next_word, frequency, effective_frequency) \
    VALUES (?1, ?2, ?3, ?4) \
    ON CONFLICT(previous_word, next_word) DO UPDATE SET \
      frequency = excluded.frequency, effective_frequency = excluded.effective_frequency";

pub(super) fn merge_data(
    connection: &mut Connection,
    local: &UserOverlay,
    merged: &UserOverlay,
) -> Result<(), YivacyError> {
    let transaction = connection.transaction().map_err(map_io)?;
    {
        let mut entry_stmt = transaction
            .prepare_cached(UPSERT_ENTRY_OVERWRITE_SQL)
            .map_err(map_io)?;
        for (key, row) in &merged.counts {
            let (code, text) = key;
            if local.counts.get(key) == Some(row) {
                continue;
            }
            let reading = reading_json(&row.reading)?;
            entry_stmt
                .execute(params![
                    code,
                    text,
                    row.counters.frequency,
                    row.counters.effective_frequency,
                    source_value(row.source),
                    reading
                ])
                .map_err(map_io)?;
        }
        let mut permanent_stmt = transaction
            .prepare_cached(UPSERT_PERMANENT_OVERWRITE_SQL)
            .map_err(map_io)?;
        for (key, row) in &merged.permanent_entries {
            let (code, text) = key;
            if local.permanent_entries.get(key) == Some(row) {
                continue;
            }
            let reading = reading_json(&row.reading)?;
            permanent_stmt
                .execute(params![
                    code,
                    text,
                    row.counters.frequency,
                    row.counters.effective_frequency,
                    reading
                ])
                .map_err(map_io)?;
        }
        let mut unigram_stmt = transaction
            .prepare_cached(UPSERT_CONTEXT_UNIGRAM_SQL)
            .map_err(map_io)?;
        for (word, row) in &merged.context_unigrams {
            if local.context_unigrams.get(word) == Some(row) {
                continue;
            }
            unigram_stmt
                .execute(params![word, row.frequency, row.effective_frequency])
                .map_err(map_io)?;
        }
        let mut bigram_stmt = transaction
            .prepare_cached(UPSERT_CONTEXT_BIGRAM_SQL)
            .map_err(map_io)?;
        for (key, row) in &merged.context_bigrams {
            let (previous, next) = key;
            if local.context_bigrams.get(key) == Some(row) {
                continue;
            }
            bigram_stmt
                .execute(params![
                    previous,
                    next,
                    row.frequency,
                    row.effective_frequency
                ])
                .map_err(map_io)?;
        }
    }
    transaction.commit().map_err(map_io)
}

pub(super) fn replace_data(
    connection: &mut Connection,
    export: &UserDataExport,
) -> Result<(), YivacyError> {
    let transaction = connection.transaction().map_err(map_io)?;
    clear_tables(&transaction, &ALL_TABLES)?;
    {
        let mut entry_stmt = transaction
            .prepare_cached(UPSERT_ENTRY_OVERWRITE_SQL)
            .map_err(map_io)?;
        let mut permanent_stmt = transaction
            .prepare_cached(UPSERT_PERMANENT_OVERWRITE_SQL)
            .map_err(map_io)?;
        for entry in &export.entries {
            let reading_json = reading_json(&entry.reading)?;
            match entry.layer {
                UserDictionaryLayer::Frequency => {
                    entry_stmt
                        .execute(params![
                            entry.code,
                            entry.text,
                            entry.frequency,
                            entry.effective_frequency,
                            source_value(
                                entry.source.expect("validated frequency entry has source")
                            ),
                            reading_json,
                        ])
                        .map_err(map_io)?;
                }
                UserDictionaryLayer::Permanent => {
                    permanent_stmt
                        .execute(params![
                            entry.code,
                            entry.text,
                            entry.frequency,
                            entry.effective_frequency,
                            reading_json
                        ])
                        .map_err(map_io)?;
                }
            }
        }
        let mut unigram_stmt = transaction
            .prepare_cached(UPSERT_CONTEXT_UNIGRAM_SQL)
            .map_err(map_io)?;
        for entry in &export.context_unigrams {
            unigram_stmt
                .execute(params![
                    entry.word,
                    entry.frequency,
                    entry.effective_frequency
                ])
                .map_err(map_io)?;
        }
        let mut bigram_stmt = transaction
            .prepare_cached(UPSERT_CONTEXT_BIGRAM_SQL)
            .map_err(map_io)?;
        for entry in &export.context_bigrams {
            bigram_stmt
                .execute(params![
                    entry.previous_word,
                    entry.next_word,
                    entry.frequency,
                    entry.effective_frequency,
                ])
                .map_err(map_io)?;
        }
    }
    transaction.commit().map_err(map_io)
}

const FREQUENCY_TABLES: [&str; 3] = ["user_entry", "user_context_unigram", "user_context_bigram"];
const PERMANENT_TABLES: [&str; 1] = ["user_permanent_entry"];
const ALL_TABLES: [&str; 4] = [
    "user_entry",
    "user_permanent_entry",
    "user_context_unigram",
    "user_context_bigram",
];

fn clear_tables(transaction: &Transaction<'_>, tables: &[&str]) -> Result<(), YivacyError> {
    for table in tables {
        let statement = format!("DELETE FROM {table}");
        transaction.execute(&statement, []).map_err(map_io)?;
    }
    Ok(())
}

pub(super) fn clear_user_rows(
    connection: &mut Connection,
    scope: UserDictionaryClearScope,
) -> Result<(), YivacyError> {
    let transaction = connection.transaction().map_err(map_io)?;
    let tables: &[&str] = match scope {
        UserDictionaryClearScope::Frequency => &FREQUENCY_TABLES,
        UserDictionaryClearScope::Permanent => &PERMANENT_TABLES,
        UserDictionaryClearScope::All => &ALL_TABLES,
    };
    clear_tables(&transaction, tables)?;
    transaction.commit().map_err(map_io)
}

fn layer_table(layer: UserDictionaryLayer) -> &'static str {
    match layer {
        UserDictionaryLayer::Frequency => "user_entry",
        UserDictionaryLayer::Permanent => "user_permanent_entry",
    }
}

pub(super) fn read_dictionary_page(
    connection: &Connection,
    layer: UserDictionaryLayer,
    offset: u64,
    page_size: u8,
) -> Result<UserDictionaryPage, YivacyError> {
    let offset = i64::try_from(offset).map_err(|_| YivacyError::new(ErrorCode::InvalidInput))?;
    let table = layer_table(layer);
    let total_count: i64 = connection
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .map_err(map_io)?;
    if page_size == 0 {
        return Ok(UserDictionaryPage {
            total_count: total_count as u64,
            entries: Vec::new(),
        });
    }
    let mut statement = connection
        .prepare(&format!(
            "SELECT code, text, frequency FROM {table} ORDER BY code, text LIMIT ?1 OFFSET ?2"
        ))
        .map_err(map_io)?;
    let rows = statement
        .query_map(params![i64::from(page_size), offset], |row| {
            let frequency = row.get::<_, Option<i64>>(2)?.map(|value| value as u64);
            Ok(UserDictionaryRow {
                code: row.get(0)?,
                text: row.get(1)?,
                frequency,
            })
        })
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
    layer: UserDictionaryLayer,
    code: &str,
    text: &str,
) -> Result<(), YivacyError> {
    let table = layer_table(layer);
    let transaction = connection.transaction().map_err(map_io)?;
    transaction
        .execute(
            &format!("DELETE FROM {table} WHERE code = ?1 AND text = ?2"),
            params![code, text],
        )
        .map_err(map_io)?;
    transaction.commit().map_err(map_io)
}

fn source_value(source: CandidateSource) -> i64 {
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

pub(super) fn write_event(
    parameters: &yivacy_rules::LearningParameters,
    connection: &mut Connection,
    event: &LearningEvent,
) -> Result<(), YivacyError> {
    let transaction = connection.transaction().map_err(map_io)?;
    super::policy::apply_event(
        &mut SqlTarget {
            transaction: &transaction,
            context_limit: parameters.max_context_entries as i64,
        },
        parameters,
        event,
    )?;
    transaction.commit().map_err(map_io)
}

/// Applies the shared learning policy inside one SQLite transaction.
struct SqlTarget<'a, 'connection> {
    transaction: &'a Transaction<'connection>,
    context_limit: i64,
}

impl LearningTarget for SqlTarget<'_, '_> {
    fn entry(&self, key: &EntryKey) -> Result<Counters, YivacyError> {
        self.transaction
            .query_row(
                "SELECT frequency, effective_frequency FROM user_entry WHERE code = ?1 AND text = ?2",
                params![key.0, key.1],
                counters_from_row,
            )
            .optional()
            .map_err(map_io)
            .map(|previous| previous.unwrap_or_default())
    }

    fn store_entry(
        &mut self,
        key: &EntryKey,
        plan: &EventPlan<'_>,
        counters: Counters,
    ) -> Result<(), YivacyError> {
        let reading_json = reading_json(&plan.reading)?;
        self.transaction
            .execute(
                UPSERT_ENTRY_PRESERVE_READING_SQL,
                params![
                    key.0,
                    key.1,
                    counters.frequency,
                    counters.effective_frequency,
                    source_value(plan.source),
                    reading_json,
                ],
            )
            .map(|_| ())
            .map_err(map_io)
    }

    fn remove_entry(&mut self, key: &EntryKey) -> Result<(), YivacyError> {
        self.transaction
            .execute(
                "DELETE FROM user_entry WHERE code = ?1 AND text = ?2",
                params![key.0, key.1],
            )
            .map(|_| ())
            .map_err(map_io)
    }

    fn permanent_entry(&self, key: &EntryKey) -> Result<Option<Counters>, YivacyError> {
        self.transaction
            .query_row(
                "SELECT frequency, effective_frequency FROM user_permanent_entry WHERE code = ?1 AND text = ?2",
                params![key.0, key.1],
                counters_from_row,
            )
            .optional()
            .map_err(map_io)
    }

    fn store_permanent(
        &mut self,
        key: &EntryKey,
        plan: &EventPlan<'_>,
        counters: Counters,
    ) -> Result<(), YivacyError> {
        let reading_json = reading_json(&plan.reading)?;
        self.transaction
            .execute(
                UPSERT_PERMANENT_PRESERVE_READING_SQL,
                params![
                    key.0,
                    key.1,
                    counters.frequency,
                    counters.effective_frequency,
                    reading_json,
                ],
            )
            .map(|_| ())
            .map_err(map_io)
    }

    fn context_slot(&self, key: ContextKey<'_>) -> Result<ContextSlot, YivacyError> {
        match key {
            ContextKey::Unigram(word) => {
                let previous = self
                    .transaction
                    .query_row(
                        "SELECT frequency, effective_frequency FROM user_context_unigram WHERE word = ?1",
                        params![word],
                        counters_from_row,
                    )
                    .optional()
                    .map_err(map_io)?;
                self.slot(previous, "user_context_unigram")
            }
            ContextKey::Bigram(previous_word, next_word) => {
                let previous = self
                    .transaction
                    .query_row(
                        "SELECT frequency, effective_frequency FROM user_context_bigram WHERE previous_word = ?1 AND next_word = ?2",
                        params![previous_word, next_word],
                        counters_from_row,
                    )
                    .optional()
                    .map_err(map_io)?;
                self.slot(previous, "user_context_bigram")
            }
        }
    }

    fn store_context(
        &mut self,
        key: ContextKey<'_>,
        counters: Counters,
    ) -> Result<(), YivacyError> {
        let transaction = self.transaction;
        let sql = match key {
            ContextKey::Unigram(_) => UPSERT_CONTEXT_UNIGRAM_SQL,
            ContextKey::Bigram(_, _) => UPSERT_CONTEXT_BIGRAM_SQL,
        };
        let mut statement = transaction.prepare_cached(sql).map_err(map_io)?;
        match key {
            ContextKey::Unigram(word) => statement
                .execute(params![
                    word,
                    counters.frequency,
                    counters.effective_frequency,
                ])
                .map(|_| ()),
            ContextKey::Bigram(previous_word, next_word) => statement
                .execute(params![
                    previous_word,
                    next_word,
                    counters.frequency,
                    counters.effective_frequency,
                ])
                .map(|_| ()),
        }
        .map_err(map_io)
    }
}

impl SqlTarget<'_, '_> {
    /// A new context key is admitted only while the table has room.
    fn slot(&self, previous: Option<Counters>, table: &str) -> Result<ContextSlot, YivacyError> {
        match previous {
            Some(counters) => Ok(ContextSlot::Writable(counters)),
            None => {
                let count: i64 = self
                    .transaction
                    .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                        row.get(0)
                    })
                    .map_err(map_io)?;
                if count >= self.context_limit {
                    Ok(ContextSlot::Full)
                } else {
                    Ok(ContextSlot::Writable(Counters::default()))
                }
            }
        }
    }
}

fn counters_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Counters> {
    Ok(Counters {
        frequency: row.get(0)?,
        effective_frequency: row.get(1)?,
    })
}

fn reading_json(reading: &[String]) -> Result<String, YivacyError> {
    serde_json::to_string(reading).map_err(|_| YivacyError::new(ErrorCode::Parse))
}

fn map_io(error: impl std::fmt::Display) -> YivacyError {
    #[cfg(test)]
    eprintln!("learning write failed: {error}");
    #[cfg(not(test))]
    let _ = error;
    YivacyError::new(ErrorCode::Io)
}
