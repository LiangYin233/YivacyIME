use super::*;
use rusqlite::{params, Connection, OptionalExtension, Transaction};

pub(super) fn parse_user_export(bytes: &[u8]) -> Result<UserDataExport, YivacyError> {
    let mut export: UserDataExport =
        serde_json::from_slice(bytes).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
    if (export.format_version, export.schema_version)
        == (LEGACY_USER_DATA_FORMAT_VERSION, LEGACY_SCHEMA_VERSION)
    {
        export.format_version = USER_DATA_FORMAT_VERSION;
        export.schema_version = SCHEMA_VERSION;
    }
    Ok(export)
}

pub(super) fn open_connection(path: &Path) -> Result<Connection, YivacyError> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent).map_err(|_| YivacyError::new(ErrorCode::Io))?;
    }
    let connection = Connection::open(path).map_err(|_| YivacyError::new(ErrorCode::Io))?;
    connection
        .busy_timeout(Duration::from_millis(100))
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    connection
        .execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);",
        )
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    let version = connection
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'",
            [],
            |row| row.get::<_, i32>(0),
        )
        .optional()
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    match version {
        None => {
            create_user_tables(&connection)?;
            connection
                .execute(
                    "INSERT INTO schema_meta(key, value) VALUES ('schema_version', ?1)",
                    params![SCHEMA_VERSION],
                )
                .map_err(|_| YivacyError::new(ErrorCode::Io))?;
        }
        Some(SCHEMA_VERSION) => create_user_tables(&connection)?,
        Some(LEGACY_SCHEMA_VERSION) => {
            create_user_tables(&connection)?;
            connection
                .execute(
                    "UPDATE schema_meta SET value = ?1 WHERE key = 'schema_version'",
                    params![SCHEMA_VERSION],
                )
                .map_err(|_| YivacyError::new(ErrorCode::Io))?;
        }
        Some(_) => return Err(YivacyError::new(ErrorCode::UnsupportedPack)),
    }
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
               last_sequence INTEGER NOT NULL, source INTEGER NOT NULL,\
               reading_json TEXT NOT NULL DEFAULT '[]', PRIMARY KEY(code, text)\
             );\
             CREATE TABLE IF NOT EXISTS user_permanent_entry (\
               code TEXT NOT NULL, text TEXT NOT NULL, reading_json TEXT NOT NULL,\
               PRIMARY KEY(code, text)\
             );\
             CREATE TABLE IF NOT EXISTS user_context_unigram (\
               word TEXT PRIMARY KEY, frequency INTEGER NOT NULL, last_sequence INTEGER NOT NULL\
             );\
             CREATE TABLE IF NOT EXISTS user_context_bigram (\
               previous_word TEXT NOT NULL, next_word TEXT NOT NULL,\
               frequency INTEGER NOT NULL, last_sequence INTEGER NOT NULL,\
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

pub(super) fn load_overlay(path: &Path) -> Result<UserOverlay, YivacyError> {
    let connection = open_connection(path)?;
    Ok(overlay_from_export(&UserDataExport {
        format_version: USER_DATA_FORMAT_VERSION,
        schema_version: SCHEMA_VERSION,
        event_sequence: read_event_sequence(&connection)?,
        entries: read_entries(&connection)?,
        context_unigrams: read_context_unigrams(&connection)?,
        context_bigrams: read_context_bigrams(&connection)?,
    }))
}

fn read_entries(connection: &Connection) -> Result<Vec<UserDataEntry>, YivacyError> {
    let mut statement = connection
        .prepare(
            "SELECT layer, code, text, frequency, last_sequence, source, reading_json FROM ( \
               SELECT 0 AS layer, code, text, frequency, last_sequence, source, reading_json FROM user_entry \
               UNION ALL \
               SELECT 1 AS layer, code, text, NULL, NULL, NULL, reading_json FROM user_permanent_entry \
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
            let source = match row.get::<_, Option<i64>>(5)? {
                Some(1) => Some(CandidateSource::Dictionary),
                Some(2) => Some(CandidateSource::Fallback),
                Some(_) => return Err(rusqlite::Error::InvalidQuery),
                None => None,
            };
            let reading_json = row.get::<_, String>(6)?;
            let reading =
                serde_json::from_str(&reading_json).map_err(|_| rusqlite::Error::InvalidQuery)?;
            Ok(UserDataEntry {
                layer,
                code: row.get(1)?,
                text: row.get(2)?,
                reading,
                frequency: row.get(3)?,
                last_sequence: row.get(4)?,
                source,
            })
        })
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    rows.map(|row| row.map_err(|_| YivacyError::new(ErrorCode::Io)))
        .collect()
}

fn read_context_unigrams(connection: &Connection) -> Result<Vec<UserContextUnigram>, YivacyError> {
    let mut statement = connection
        .prepare("SELECT word, frequency, last_sequence FROM user_context_unigram ORDER BY word")
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    let rows = statement
        .query_map([], |row| {
            Ok(UserContextUnigram {
                word: row.get(0)?,
                frequency: row.get(1)?,
                last_sequence: row.get(2)?,
            })
        })
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    rows.map(|row| row.map_err(|_| YivacyError::new(ErrorCode::Io)))
        .collect()
}

fn read_context_bigrams(connection: &Connection) -> Result<Vec<UserContextBigram>, YivacyError> {
    let mut statement = connection
        .prepare("SELECT previous_word, next_word, frequency, last_sequence FROM user_context_bigram ORDER BY previous_word, next_word")
        .map_err(|_| YivacyError::new(ErrorCode::Io))?;
    let rows = statement
        .query_map([], |row| {
            Ok(UserContextBigram {
                previous_word: row.get(0)?,
                next_word: row.get(1)?,
                frequency: row.get(2)?,
                last_sequence: row.get(3)?,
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

pub(super) fn overlay_from_export(export: &UserDataExport) -> UserOverlay {
    let mut overlay = UserOverlay {
        event_sequence: export.event_sequence,
        ..UserOverlay::default()
    };
    for entry in &export.entries {
        match entry.layer {
            UserDictionaryLayer::Frequency => {
                overlay.counts.insert(
                    (entry.code.clone(), entry.text.clone()),
                    OverlayEntry {
                        frequency: entry.frequency.unwrap().clamp(0, DEFAULT_COUNT_LIMIT),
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
    for entry in export.context_unigrams.iter().take(MAX_CONTEXT_ENTRIES) {
        overlay.context_unigrams.insert(
            entry.word.clone(),
            ContextCount {
                frequency: entry.frequency.clamp(0, DEFAULT_COUNT_LIMIT),
                last_sequence: entry.last_sequence,
            },
        );
    }
    for entry in export.context_bigrams.iter().take(MAX_CONTEXT_ENTRIES) {
        overlay.context_bigrams.insert(
            (entry.previous_word.clone(), entry.next_word.clone()),
            ContextCount {
                frequency: entry.frequency.clamp(0, DEFAULT_COUNT_LIMIT),
                last_sequence: entry.last_sequence,
            },
        );
    }
    overlay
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
                        "INSERT INTO user_entry(code, text, frequency, last_sequence, source, reading_json) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                        params![
                            entry.code,
                            entry.text,
                            entry.frequency.unwrap(),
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
                "INSERT INTO user_context_unigram(word, frequency, last_sequence) VALUES (?1, ?2, ?3)",
                params![entry.word, entry.frequency, entry.last_sequence],
            )
            .map_err(map_io)?;
    }
    for entry in &export.context_bigrams {
        transaction
            .execute(
                "INSERT INTO user_context_bigram(previous_word, next_word, frequency, last_sequence) VALUES (?1, ?2, ?3, ?4)",
                params![
                    entry.previous_word,
                    entry.next_word,
                    entry.frequency,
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
    }
}

pub(super) fn write_event(
    connection: &mut Connection,
    event: &LearningEvent,
    event_sequence: i64,
) -> Result<(), YivacyError> {
    let source = source_value(event.source);
    let transaction = connection.transaction().map_err(map_io)?;
    let tokens: Vec<_> = event
        .token_path
        .iter()
        .filter(|token| {
            !token.code.is_empty()
                && token.code.len() <= 256
                && !token.text.is_empty()
                && token.text.chars().count() <= 256
        })
        .take(32)
        .collect();
    let reading = authoritative_reading(&tokens);
    let code = learning_phrase_code(&event.code, &reading);
    let reading_json =
        serde_json::to_string(&reading).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
    transaction
        .execute(
            "INSERT INTO user_entry(code, text, frequency, last_sequence, source, reading_json) \
             VALUES (?1, ?2, 1, ?3, ?4, ?5) \
             ON CONFLICT(code, text) DO UPDATE SET \
               frequency = MIN(frequency + 1, ?6), \
               last_sequence = excluded.last_sequence, source = excluded.source, \
               reading_json = CASE WHEN excluded.reading_json != '[]' \
                                   THEN excluded.reading_json ELSE user_entry.reading_json END",
            params![
                code,
                event.text,
                event_sequence,
                source,
                reading_json,
                DEFAULT_COUNT_LIMIT,
            ],
        )
        .map_err(map_io)?;
    if event.permanent {
        transaction
            .execute(
                "INSERT INTO user_permanent_entry(code, text, reading_json) \
                 VALUES (?1, ?2, ?3) ON CONFLICT(code, text) DO NOTHING",
                params![code, event.text, reading_json],
            )
            .map_err(map_io)?;
    }
    for token in &tokens {
        write_context_unigram(&transaction, &token.text, event_sequence)?;
    }
    for pair in tokens.windows(2) {
        write_context_bigram(&transaction, &pair[0].text, &pair[1].text, event_sequence)?;
    }
    transaction
        .execute(
            "UPDATE learning_state SET event_sequence = ?1 WHERE singleton = 1",
            params![event_sequence],
        )
        .map_err(map_io)?;
    transaction.commit().map_err(map_io)
}

fn write_context_unigram(
    transaction: &Transaction<'_>,
    word: &str,
    event_sequence: i64,
) -> Result<(), YivacyError> {
    let exists = transaction
        .query_row(
            "SELECT 1 FROM user_context_unigram WHERE word = ?1",
            params![word],
            |_| Ok(()),
        )
        .optional()
        .map_err(map_io)?
        .is_some();
    if !exists {
        let count: i64 = transaction
            .query_row("SELECT COUNT(*) FROM user_context_unigram", [], |row| {
                row.get(0)
            })
            .map_err(map_io)?;
        if count >= MAX_CONTEXT_ENTRIES as i64 {
            return Ok(());
        }
    }
    transaction
        .execute(
            "INSERT INTO user_context_unigram(word, frequency, last_sequence) \
             VALUES (?1, 1, ?2) \
             ON CONFLICT(word) DO UPDATE SET \
               frequency = MIN(frequency + 1, ?3), last_sequence = excluded.last_sequence",
            params![word, event_sequence, DEFAULT_COUNT_LIMIT],
        )
        .map(|_| ())
        .map_err(map_io)
}

fn write_context_bigram(
    transaction: &Transaction<'_>,
    previous_word: &str,
    next_word: &str,
    event_sequence: i64,
) -> Result<(), YivacyError> {
    let exists = transaction
        .query_row(
            "SELECT 1 FROM user_context_bigram WHERE previous_word = ?1 AND next_word = ?2",
            params![previous_word, next_word],
            |_| Ok(()),
        )
        .optional()
        .map_err(map_io)?
        .is_some();
    if !exists {
        let count: i64 = transaction
            .query_row("SELECT COUNT(*) FROM user_context_bigram", [], |row| {
                row.get(0)
            })
            .map_err(map_io)?;
        if count >= MAX_CONTEXT_ENTRIES as i64 {
            return Ok(());
        }
    }
    transaction
        .execute(
            "INSERT INTO user_context_bigram(previous_word, next_word, frequency, last_sequence) \
             VALUES (?1, ?2, 1, ?3) \
             ON CONFLICT(previous_word, next_word) DO UPDATE SET \
               frequency = MIN(frequency + 1, ?4), last_sequence = excluded.last_sequence",
            params![
                previous_word,
                next_word,
                event_sequence,
                DEFAULT_COUNT_LIMIT,
            ],
        )
        .map(|_| ())
        .map_err(map_io)
}

fn map_io(error: rusqlite::Error) -> YivacyError {
    #[cfg(test)]
    eprintln!("learning write failed: {error}");
    #[cfg(not(test))]
    let _ = error;
    YivacyError::new(ErrorCode::Io)
}
