//! SQLite schema, dictionary management, and learning transactions.

use super::data::{
    valid_entry, UserContextBigram, UserContextUnigram, UserDataEntry, UserDataExport,
    UserDictionaryClearScope, UserDictionaryLayer, UserDictionaryPage, UserDictionaryRow,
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
        std::fs::create_dir_all(parent).map_err(|_| YivacyError::new(ErrorCode::Io))?;
    }
    let connection = Connection::open(path).map_err(|_| YivacyError::new(ErrorCode::Io))?;
    connection
        .busy_timeout(Duration::from_millis(parameters.sqlite_busy_timeout_ms))
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    create_user_tables(&connection)?;
    connection
        .pragma_update(None, "journal_mode", "WAL")
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    Ok(connection)
}

fn create_user_tables(connection: &Connection) -> Result<(), YivacyError> {
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS user_entry (\
               code TEXT NOT NULL, text TEXT NOT NULL, frequency INTEGER NOT NULL,\
               effective_frequency REAL NOT NULL DEFAULT 0.0,\
               last_sequence INTEGER NOT NULL, source INTEGER NOT NULL,\
               reading_json TEXT NOT NULL DEFAULT '[]', PRIMARY KEY(code, text)\
             );\
             CREATE TABLE IF NOT EXISTS user_permanent_entry (\
               code TEXT NOT NULL, text TEXT NOT NULL, reading_json TEXT NOT NULL,\
               PRIMARY KEY(code, text)\
             );\
             CREATE TABLE IF NOT EXISTS user_context_unigram (\
               word TEXT PRIMARY KEY, frequency INTEGER NOT NULL,\
               effective_frequency REAL NOT NULL DEFAULT 0.0, last_sequence INTEGER NOT NULL\
             );\
             CREATE TABLE IF NOT EXISTS user_context_bigram (\
               previous_word TEXT NOT NULL, next_word TEXT NOT NULL,\
               frequency INTEGER NOT NULL, effective_frequency REAL NOT NULL DEFAULT 0.0,\
               last_sequence INTEGER NOT NULL,\
               PRIMARY KEY(previous_word, next_word)\
             );\
             CREATE TABLE IF NOT EXISTS learning_state (\
               singleton INTEGER PRIMARY KEY CHECK(singleton = 1),\
               event_sequence INTEGER NOT NULL\
             );\
             INSERT OR IGNORE INTO learning_state(singleton, event_sequence) VALUES (1, 0);",
        )
        .map_err(|_| YivacyError::new(ErrorCode::Io))
}

pub(super) fn load_overlay(
    path: &Path,
    parameters: std::sync::Arc<yivacy_rules::LearningParameters>,
) -> Result<UserOverlay, YivacyError> {
    let connection = open_connection(&parameters, path)?;
    let mut entries = read_entries(&connection)?;
    // Apply the entry limit to recall and export while keeping stored rows available for deletion.
    entries.retain(|entry| valid_entry(&entry.code, &entry.text));
    Ok(overlay_from_export(
        &UserDataExport {
            event_sequence: read_event_sequence(&connection)?,
            entries,
            context_unigrams: read_context_unigrams(&connection)?,
            context_bigrams: read_context_bigrams(&connection)?,
        },
        parameters,
    ))
}

fn read_entries(connection: &Connection) -> Result<Vec<UserDataEntry>, YivacyError> {
    let mut statement = connection
        .prepare(
            "SELECT layer, code, text, frequency, effective_frequency, last_sequence, source, reading_json FROM ( \
               SELECT 0 AS layer, code, text, frequency, effective_frequency, last_sequence, source, reading_json FROM user_entry \
               UNION ALL \
               SELECT 1 AS layer, code, text, NULL, 0.0, NULL, NULL, reading_json FROM user_permanent_entry \
             ) ORDER BY layer, code, text",
        )
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    let rows = statement
        .query_map([], |row| {
            let layer = match row.get::<_, i64>(0)? {
                0 => UserDictionaryLayer::Frequency,
                1 => UserDictionaryLayer::Permanent,
                _ => return Err(rusqlite::Error::InvalidQuery),
            };
            let source = match row.get::<_, Option<i64>>(6)? {
                Some(1) => Some(CandidateSource::Dictionary),
                Some(2) => Some(CandidateSource::Fallback),
                Some(3) => Some(CandidateSource::Generated),
                Some(_) => return Err(rusqlite::Error::InvalidQuery),
                None => None,
            };
            let reading_json = row.get::<_, String>(7)?;
            let reading =
                serde_json::from_str(&reading_json).map_err(|_| rusqlite::Error::InvalidQuery)?;
            Ok(UserDataEntry {
                layer,
                code: row.get(1)?,
                text: row.get(2)?,
                reading,
                frequency: row.get(3)?,
                effective_frequency: row.get::<_, f64>(4)?,
                last_sequence: row.get(5)?,
                source,
            })
        })
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    rows.map(|row| row.map_err(|_| YivacyError::new(ErrorCode::Io)))
        .collect()
}

fn read_context_unigrams(connection: &Connection) -> Result<Vec<UserContextUnigram>, YivacyError> {
    let mut statement = connection
        .prepare("SELECT word, frequency, effective_frequency, last_sequence FROM user_context_unigram ORDER BY word")
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    let rows = statement
        .query_map([], |row| {
            Ok(UserContextUnigram {
                word: row.get(0)?,
                frequency: row.get(1)?,
                effective_frequency: row.get::<_, f64>(2)?,
                last_sequence: row.get(3)?,
            })
        })
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    rows.map(|row| row.map_err(|_| YivacyError::new(ErrorCode::Io)))
        .collect()
}

fn read_context_bigrams(connection: &Connection) -> Result<Vec<UserContextBigram>, YivacyError> {
    let mut statement = connection
        .prepare("SELECT previous_word, next_word, frequency, effective_frequency, last_sequence FROM user_context_bigram ORDER BY previous_word, next_word")
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    let rows = statement
        .query_map([], |row| {
            Ok(UserContextBigram {
                previous_word: row.get(0)?,
                next_word: row.get(1)?,
                frequency: row.get(2)?,
                effective_frequency: row.get::<_, f64>(3)?,
                last_sequence: row.get(4)?,
            })
        })
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    rows.map(|row| row.map_err(|_| YivacyError::new(ErrorCode::Io)))
        .collect()
}

fn read_event_sequence(connection: &Connection) -> Result<i64, YivacyError> {
    connection
        .query_row(
            "SELECT event_sequence FROM learning_state WHERE singleton = 1",
            [],
            |row| row.get(0),
        )
        .map_err(|_| YivacyError::new(ErrorCode::Io))
}

pub(super) fn overlay_from_export(
    export: &UserDataExport,
    parameters: std::sync::Arc<yivacy_rules::LearningParameters>,
) -> UserOverlay {
    let mut overlay = UserOverlay {
        parameters: parameters.clone(),
        event_sequence: export.event_sequence,
        ..UserOverlay::default()
    };
    for entry in &export.entries {
        match entry.layer {
            UserDictionaryLayer::Frequency => {
                overlay.counts.insert(
                    (entry.code.clone(), entry.text.clone()),
                    OverlayEntry {
                        frequency: entry.frequency.unwrap().clamp(0, parameters.count_limit),
                        effective_frequency: entry
                            .effective_frequency
                            .min(parameters.count_limit as f64),
                        last_sequence: entry.last_sequence.unwrap(),
                        source: entry.source.unwrap(),
                        reading: entry.reading.clone(),
                    },
                );
            }
            UserDictionaryLayer::Permanent => {
                overlay.permanent_entries.insert(
                    (entry.code.clone(), entry.text.clone()),
                    PermanentOverlayEntry {
                        reading: entry.reading.clone(),
                    },
                );
            }
        }
    }
    for entry in export
        .context_unigrams
        .iter()
        .take(parameters.max_context_entries)
    {
        overlay.context_unigrams.insert(
            entry.word.clone(),
            Counters {
                frequency: entry.frequency.clamp(0, parameters.count_limit),
                effective_frequency: entry.effective_frequency.min(parameters.count_limit as f64),
                last_sequence: entry.last_sequence,
            },
        );
    }
    for entry in export
        .context_bigrams
        .iter()
        .take(parameters.max_context_entries)
    {
        overlay.context_bigrams.insert(
            (entry.previous_word.clone(), entry.next_word.clone()),
            Counters {
                frequency: entry.frequency.clamp(0, parameters.count_limit),
                effective_frequency: entry.effective_frequency.min(parameters.count_limit as f64),
                last_sequence: entry.last_sequence,
            },
        );
    }
    overlay
}

pub(super) fn merge_data(
    connection: &mut Connection,
    local: &UserOverlay,
    merged: &UserOverlay,
) -> Result<(), YivacyError> {
    let transaction = connection.transaction().map_err(map_io)?;
    for (key, row) in &merged.counts {
        let (code, text) = key;
        if local.counts.get(key) == Some(row) {
            continue;
        }
        let reading =
            serde_json::to_string(&row.reading).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
        transaction.execute("INSERT INTO user_entry(code, text, frequency, effective_frequency, last_sequence, source, reading_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT(code, text) DO UPDATE SET frequency=excluded.frequency, effective_frequency=excluded.effective_frequency, last_sequence=excluded.last_sequence, source=excluded.source, reading_json=excluded.reading_json", params![code, text, row.frequency, row.effective_frequency, row.last_sequence, source_value(row.source), reading]).map_err(map_io)?;
    }
    for (key, row) in &merged.permanent_entries {
        let (code, text) = key;
        if local.permanent_entries.get(key) == Some(row) {
            continue;
        }
        let reading =
            serde_json::to_string(&row.reading).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
        transaction.execute("INSERT INTO user_permanent_entry(code, text, reading_json) VALUES (?1, ?2, ?3) ON CONFLICT(code, text) DO UPDATE SET reading_json=excluded.reading_json", params![code, text, reading]).map_err(map_io)?;
    }
    for (word, row) in &merged.context_unigrams {
        if local.context_unigrams.get(word) == Some(row) {
            continue;
        }
        transaction.execute("INSERT INTO user_context_unigram(word, frequency, effective_frequency, last_sequence) VALUES (?1, ?2, ?3, ?4) ON CONFLICT(word) DO UPDATE SET frequency=excluded.frequency, effective_frequency=excluded.effective_frequency, last_sequence=excluded.last_sequence", params![word, row.frequency, row.effective_frequency, row.last_sequence]).map_err(map_io)?;
    }
    for (key, row) in &merged.context_bigrams {
        let (previous, next) = key;
        if local.context_bigrams.get(key) == Some(row) {
            continue;
        }
        transaction.execute("INSERT INTO user_context_bigram(previous_word, next_word, frequency, effective_frequency, last_sequence) VALUES (?1, ?2, ?3, ?4, ?5) ON CONFLICT(previous_word, next_word) DO UPDATE SET frequency=excluded.frequency, effective_frequency=excluded.effective_frequency, last_sequence=excluded.last_sequence", params![previous, next, row.frequency, row.effective_frequency, row.last_sequence]).map_err(map_io)?;
    }
    transaction.commit().map_err(map_io)
}

pub(super) fn replace_data(
    connection: &mut Connection,
    export: &UserDataExport,
) -> Result<(), YivacyError> {
    let transaction = connection
        .transaction()
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    transaction
        .execute("DELETE FROM user_entry", [])
        .map_err(map_io)?;
    transaction
        .execute("DELETE FROM user_permanent_entry", [])
        .map_err(map_io)?;
    transaction
        .execute("DELETE FROM user_context_unigram", [])
        .map_err(map_io)?;
    transaction
        .execute("DELETE FROM user_context_bigram", [])
        .map_err(map_io)?;
    for entry in &export.entries {
        let reading_json = serde_json::to_string(&entry.reading)
            .map_err(|_| YivacyError::new(ErrorCode::Parse))?;
        match entry.layer {
            UserDictionaryLayer::Frequency => {
                transaction
                    .execute(
                        "INSERT INTO user_entry(code, text, frequency, effective_frequency, last_sequence, source, reading_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                        params![
                            entry.code,
                            entry.text,
                            entry.frequency.unwrap(),
                            entry.effective_frequency,
                            entry.last_sequence.unwrap(),
                            source_value(entry.source.unwrap()),
                            reading_json,
                        ],
                    )
                    .map_err(map_io)?;
            }
            UserDictionaryLayer::Permanent => {
                transaction
                    .execute(
                        "INSERT INTO user_permanent_entry(code, text, reading_json) VALUES (?1, ?2, ?3)",
                        params![entry.code, entry.text, reading_json],
                    )
                    .map_err(map_io)?;
            }
        }
    }
    for entry in &export.context_unigrams {
        transaction
            .execute(
                "INSERT INTO user_context_unigram(word, frequency, effective_frequency, last_sequence) VALUES (?1, ?2, ?3, ?4)",
                params![entry.word, entry.frequency, entry.effective_frequency, entry.last_sequence],
            )
            .map_err(map_io)?;
    }
    for entry in &export.context_bigrams {
        transaction
            .execute(
                "INSERT INTO user_context_bigram(previous_word, next_word, frequency, effective_frequency, last_sequence) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    entry.previous_word,
                    entry.next_word,
                    entry.frequency,
                    entry.effective_frequency,
                    entry.last_sequence,
                ],
            )
            .map_err(map_io)?;
    }
    transaction
        .execute(
            "UPDATE learning_state SET event_sequence = ?1 WHERE singleton = 1",
            params![export.event_sequence],
        )
        .map_err(map_io)?;
    transaction.commit().map_err(map_io)
}

pub(super) fn clear_user_rows(
    connection: &mut Connection,
    scope: UserDictionaryClearScope,
) -> Result<(), YivacyError> {
    let transaction = connection
        .transaction()
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    match scope {
        UserDictionaryClearScope::Frequency => {
            transaction
                .execute("DELETE FROM user_entry", [])
                .map_err(map_io)?;
            transaction
                .execute("DELETE FROM user_context_unigram", [])
                .map_err(map_io)?;
            transaction
                .execute("DELETE FROM user_context_bigram", [])
                .map_err(map_io)?;
            transaction
                .execute(
                    "UPDATE learning_state SET event_sequence = 0 WHERE singleton = 1",
                    [],
                )
                .map_err(map_io)?;
        }
        UserDictionaryClearScope::Permanent => {
            transaction
                .execute("DELETE FROM user_permanent_entry", [])
                .map_err(map_io)?;
        }
        UserDictionaryClearScope::All => {
            for table in [
                "user_entry",
                "user_permanent_entry",
                "user_context_unigram",
                "user_context_bigram",
            ] {
                let statement = format!("DELETE FROM {table}");
                transaction.execute(&statement, []).map_err(map_io)?;
            }
            transaction
                .execute(
                    "UPDATE learning_state SET event_sequence = 0 WHERE singleton = 1",
                    [],
                )
                .map_err(map_io)?;
        }
    }
    transaction.commit().map_err(map_io)
}

pub(super) fn read_dictionary_page(
    connection: &Connection,
    layer: UserDictionaryLayer,
    offset: u64,
    page_size: u8,
) -> Result<UserDictionaryPage, YivacyError> {
    let offset = i64::try_from(offset).map_err(|_| YivacyError::new(ErrorCode::InvalidInput))?;
    let (table, columns) = match layer {
        UserDictionaryLayer::Frequency => ("user_entry", "code, text, frequency"),
        UserDictionaryLayer::Permanent => ("user_permanent_entry", "code, text, NULL"),
    };
    let total_count: i64 = connection
        .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
            row.get(0)
        })
        .map_err(map_io)?;
    let mut statement = connection
        .prepare(&format!(
            "SELECT {columns} FROM {table} ORDER BY code, text LIMIT ?1 OFFSET ?2"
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
    let table = match layer {
        UserDictionaryLayer::Frequency => "user_entry",
        UserDictionaryLayer::Permanent => "user_permanent_entry",
    };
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

pub(super) fn write_event(
    parameters: &yivacy_rules::LearningParameters,
    connection: &mut Connection,
    event: &LearningEvent,
    event_sequence: i64,
) -> Result<(), YivacyError> {
    let transaction = connection.transaction().map_err(map_io)?;
    super::policy::apply_event(
        &mut SqlTarget {
            transaction: &transaction,
            context_limit: parameters.max_context_entries as i64,
        },
        parameters,
        event,
        event_sequence,
    )?;
    transaction
        .execute(
            "UPDATE learning_state SET event_sequence = ?1 WHERE singleton = 1",
            params![event_sequence],
        )
        .map_err(map_io)?;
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
                "SELECT frequency, effective_frequency, last_sequence FROM user_entry WHERE code = ?1 AND text = ?2",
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
        let reading_json = reading_json(plan)?;
        self.transaction
            .execute(
                "INSERT INTO user_entry(code, text, frequency, effective_frequency, last_sequence, source, reading_json) \
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) \
                 ON CONFLICT(code, text) DO UPDATE SET \
                   frequency = excluded.frequency, effective_frequency = excluded.effective_frequency, \
                   last_sequence = excluded.last_sequence, source = excluded.source, \
                   reading_json = CASE WHEN excluded.reading_json != '[]' \
                                       THEN excluded.reading_json ELSE user_entry.reading_json END",
                params![
                    key.0,
                    key.1,
                    counters.frequency,
                    counters.effective_frequency,
                    counters.last_sequence,
                    source_value(plan.source),
                    reading_json,
                ],
            )
            .map(|_| ())
            .map_err(map_io)
    }

    fn store_permanent(&mut self, key: &EntryKey, plan: &EventPlan<'_>) -> Result<(), YivacyError> {
        self.transaction
            .execute(
                "INSERT INTO user_permanent_entry(code, text, reading_json) \
                 VALUES (?1, ?2, ?3) ON CONFLICT(code, text) DO NOTHING",
                params![key.0, key.1, reading_json(plan)?],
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
                        "SELECT frequency, effective_frequency, last_sequence FROM user_context_unigram WHERE word = ?1",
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
                        "SELECT frequency, effective_frequency, last_sequence FROM user_context_bigram WHERE previous_word = ?1 AND next_word = ?2",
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
            ContextKey::Unigram(_) => {
                "INSERT INTO user_context_unigram(word, frequency, effective_frequency, last_sequence) \
                 VALUES (?1, ?2, ?3, ?4) \
                 ON CONFLICT(word) DO UPDATE SET \
                   frequency = excluded.frequency, effective_frequency = excluded.effective_frequency, \
                   last_sequence = excluded.last_sequence"
            }
            ContextKey::Bigram(_, _) => {
                "INSERT INTO user_context_bigram(previous_word, next_word, frequency, effective_frequency, last_sequence) \
                 VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT(previous_word, next_word) DO UPDATE SET \
                   frequency = excluded.frequency, effective_frequency = excluded.effective_frequency, \
                   last_sequence = excluded.last_sequence"
            }
        };
        let mut statement = transaction.prepare_cached(sql).map_err(map_io)?;
        match key {
            ContextKey::Unigram(word) => statement
                .execute(params![
                    word,
                    counters.frequency,
                    counters.effective_frequency,
                    counters.last_sequence
                ])
                .map(|_| ()),
            ContextKey::Bigram(previous_word, next_word) => statement
                .execute(params![
                    previous_word,
                    next_word,
                    counters.frequency,
                    counters.effective_frequency,
                    counters.last_sequence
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
        last_sequence: row.get(2)?,
    })
}

fn reading_json(plan: &EventPlan<'_>) -> Result<String, YivacyError> {
    serde_json::to_string(&plan.reading).map_err(|_| YivacyError::new(ErrorCode::Parse))
}

fn map_io(error: rusqlite::Error) -> YivacyError {
    #[cfg(test)]
    eprintln!("learning write failed: {error}");
    #[cfg(not(test))]
    let _ = error;
    YivacyError::new(ErrorCode::Io)
}
