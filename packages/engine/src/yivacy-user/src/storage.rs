//! SQLite schema, dictionary management, and learning transactions.

use super::data::{
    valid_entry, UserDataExport, UserDictionaryClearScope, UserDictionaryLayer, UserDictionaryPage,
    UserDictionaryRow,
};
use super::overlay::{OverlayEntry, PermanentOverlayEntry, UserOverlay};
use super::policy::{
    ContextKey, ContextSlot, Counters, EntryKey, EventPlan, LearningTarget, StoreLimits,
};
use rusqlite::{params, Connection, OptionalExtension, Transaction};
use std::path::Path;
use std::time::Duration;
use yivacy_types::{CandidateSource, ErrorCode, LearningEvent, YivacyError};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct ContextCounts {
    pub(super) unigrams: i64,
    pub(super) bigrams: i64,
}

impl ContextCounts {
    pub(super) fn from_overlay(overlay: &UserOverlay) -> Self {
        Self {
            unigrams: overlay.context_unigrams.len() as i64,
            bigrams: overlay.context_bigrams.len() as i64,
        }
    }
}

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
             );",
        )
        .map_err(map_io)
}

pub(super) fn load_context_counts(connection: &Connection) -> Result<ContextCounts, YivacyError> {
    let unigrams: i64 = connection
        .query_row("SELECT COUNT(*) FROM user_context_unigram", [], |row| {
            row.get(0)
        })
        .map_err(map_io)?;
    let bigrams: i64 = connection
        .query_row("SELECT COUNT(*) FROM user_context_bigram", [], |row| {
            row.get(0)
        })
        .map_err(map_io)?;
    Ok(ContextCounts { unigrams, bigrams })
}

pub(super) fn load_overlay(
    connection: &Connection,
    limits: StoreLimits,
) -> Result<UserOverlay, YivacyError> {
    let mut overlay = UserOverlay {
        limits,
        ..UserOverlay::default()
    };
    {
        let mut statement = connection
            .prepare(
                "SELECT code, text, frequency, effective_frequency, source, reading \
                 FROM user_entry ORDER BY code, text",
            )
            .map_err(map_io)?;
        let rows = statement
            .query_map([], |row| {
                let raw_reading = row.get::<_, String>(5)?;
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, f64>(3)?,
                    source_from_i64(row.get::<_, Option<i64>>(4)?)?,
                    decode_reading(&raw_reading),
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
                        counters: Counters::from_raw(frequency, effective_frequency, &limits),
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
                "SELECT code, text, frequency, effective_frequency, reading \
                 FROM user_permanent_entry ORDER BY code, text",
            )
            .map_err(map_io)?;
        let rows = statement
            .query_map([], |row| {
                let raw_reading = row.get::<_, String>(4)?;
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, f64>(3)?,
                    decode_reading(&raw_reading),
                ))
            })
            .map_err(map_io)?;
        for row in rows {
            let (code, text, frequency, effective_frequency, reading) = row.map_err(map_io)?;
            if valid_entry(&code, &text) {
                overlay.permanent_entries.insert(
                    (code, text),
                    PermanentOverlayEntry {
                        counters: Counters::from_raw(frequency, effective_frequency, &limits),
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
        let limit = i64::try_from(limits.max_context_entries).unwrap_or(i64::MAX);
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
                Counters::from_raw(frequency, effective_frequency, &limits),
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
        let limit = i64::try_from(limits.max_context_entries).unwrap_or(i64::MAX);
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
                Counters::from_raw(frequency, effective_frequency, &limits),
            );
        }
    }
    Ok(overlay)
}

pub(super) fn overlay_from_export(export: UserDataExport, limits: StoreLimits) -> UserOverlay {
    let mut overlay = UserOverlay {
        limits,
        ..UserOverlay::default()
    };
    for entry in export.entries {
        let counters = Counters::from_raw(entry.frequency, entry.effective_frequency, &limits);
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
        .take(limits.max_context_entries)
    {
        overlay.context_unigrams.insert(
            entry.word,
            Counters::from_raw(entry.frequency, entry.effective_frequency, &limits),
        );
    }
    for entry in export
        .context_bigrams
        .into_iter()
        .take(limits.max_context_entries)
    {
        overlay.context_bigrams.insert(
            (entry.previous_word, entry.next_word),
            Counters::from_raw(entry.frequency, entry.effective_frequency, &limits),
        );
    }
    overlay
}

const UPSERT_ENTRY_OVERWRITE_SQL: &str = "\
    INSERT INTO user_entry(code, text, frequency, effective_frequency, source, reading) \
    VALUES (?1, ?2, ?3, ?4, ?5, ?6) \
    ON CONFLICT(code, text) DO UPDATE SET \
      frequency = excluded.frequency, effective_frequency = excluded.effective_frequency, \
      source = excluded.source, reading = excluded.reading";

const UPSERT_PERMANENT_OVERWRITE_SQL: &str = "\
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

const SELECT_ENTRY_COUNTERS_SQL: &str =
    "SELECT frequency, effective_frequency FROM user_entry WHERE code = ?1 AND text = ?2";
const DELETE_ENTRY_SQL: &str = "DELETE FROM user_entry WHERE code = ?1 AND text = ?2";
const SELECT_PERMANENT_COUNTERS_SQL: &str =
    "SELECT frequency, effective_frequency FROM user_permanent_entry WHERE code = ?1 AND text = ?2";
const SELECT_UNIGRAM_COUNTERS_SQL: &str =
    "SELECT frequency, effective_frequency FROM user_context_unigram WHERE word = ?1";
const SELECT_BIGRAM_COUNTERS_SQL: &str =
    "SELECT frequency, effective_frequency FROM user_context_bigram WHERE previous_word = ?1 AND next_word = ?2";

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
            let reading = encode_reading(&row.reading);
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
            let reading = encode_reading(&row.reading);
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
            let reading = encode_reading(&entry.reading);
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
                            reading,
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
                            reading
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

pub(super) fn write_events(
    limits: &StoreLimits,
    connection: &mut Connection,
    context_counts: &mut ContextCounts,
    events: &[LearningEvent],
) -> Result<(), YivacyError> {
    let transaction = connection.transaction().map_err(map_io)?;
    let mut staged_counts = *context_counts;
    let mut target = SqlTarget {
        transaction: &transaction,
        context_limit: limits.max_context_entries as i64,
        context_counts: &mut staged_counts,
        pending_new_context: false,
    };
    for event in events {
        super::policy::apply_event(&mut target, limits, event)?;
    }
    transaction.commit().map_err(map_io)?;
    *context_counts = staged_counts;
    Ok(())
}

/// Applies the shared learning policy inside one SQLite transaction.
struct SqlTarget<'a, 'connection> {
    transaction: &'a Transaction<'connection>,
    context_limit: i64,
    context_counts: &'a mut ContextCounts,
    pending_new_context: bool,
}

impl SqlTarget<'_, '_> {
    fn resolve_context_slot(
        &mut self,
        previous: Option<Counters>,
        current_count: i64,
    ) -> ContextSlot {
        match previous {
            Some(counters) => ContextSlot::Writable(counters),
            None if current_count >= self.context_limit => ContextSlot::Full,
            None => {
                self.pending_new_context = true;
                ContextSlot::Writable(Counters::default())
            }
        }
    }
}

impl LearningTarget for SqlTarget<'_, '_> {
    fn entry(&self, key: &EntryKey) -> Result<Counters, YivacyError> {
        let mut stmt = self
            .transaction
            .prepare_cached(SELECT_ENTRY_COUNTERS_SQL)
            .map_err(map_io)?;
        stmt.query_row(params![key.0, key.1], counters_from_row)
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
        let reading = encode_reading(&plan.reading);
        let mut stmt = self
            .transaction
            .prepare_cached(UPSERT_ENTRY_PRESERVE_READING_SQL)
            .map_err(map_io)?;
        stmt.execute(params![
            key.0,
            key.1,
            counters.frequency,
            counters.effective_frequency,
            source_value(plan.source),
            reading,
        ])
        .map(|_| ())
        .map_err(map_io)
    }

    fn remove_entry(&mut self, key: &EntryKey) -> Result<(), YivacyError> {
        let mut stmt = self
            .transaction
            .prepare_cached(DELETE_ENTRY_SQL)
            .map_err(map_io)?;
        stmt.execute(params![key.0, key.1])
            .map(|_| ())
            .map_err(map_io)
    }

    fn permanent_entry(&self, key: &EntryKey) -> Result<Option<Counters>, YivacyError> {
        let mut stmt = self
            .transaction
            .prepare_cached(SELECT_PERMANENT_COUNTERS_SQL)
            .map_err(map_io)?;
        stmt.query_row(params![key.0, key.1], counters_from_row)
            .optional()
            .map_err(map_io)
    }

    fn store_permanent(
        &mut self,
        key: &EntryKey,
        plan: &EventPlan<'_>,
        counters: Counters,
    ) -> Result<(), YivacyError> {
        let reading = encode_reading(&plan.reading);
        let mut stmt = self
            .transaction
            .prepare_cached(UPSERT_PERMANENT_PRESERVE_READING_SQL)
            .map_err(map_io)?;
        stmt.execute(params![
            key.0,
            key.1,
            counters.frequency,
            counters.effective_frequency,
            reading,
        ])
        .map(|_| ())
        .map_err(map_io)
    }

    fn context_slot(&mut self, key: ContextKey<'_>) -> Result<ContextSlot, YivacyError> {
        self.pending_new_context = false;
        match key {
            ContextKey::Unigram(word) => {
                let mut stmt = self
                    .transaction
                    .prepare_cached(SELECT_UNIGRAM_COUNTERS_SQL)
                    .map_err(map_io)?;
                let previous = stmt
                    .query_row(params![word], counters_from_row)
                    .optional()
                    .map_err(map_io)?;
                Ok(self.resolve_context_slot(previous, self.context_counts.unigrams))
            }
            ContextKey::Bigram(previous_word, next_word) => {
                let mut stmt = self
                    .transaction
                    .prepare_cached(SELECT_BIGRAM_COUNTERS_SQL)
                    .map_err(map_io)?;
                let previous = stmt
                    .query_row(params![previous_word, next_word], counters_from_row)
                    .optional()
                    .map_err(map_io)?;
                Ok(self.resolve_context_slot(previous, self.context_counts.bigrams))
            }
        }
    }

    fn store_context(
        &mut self,
        key: ContextKey<'_>,
        counters: Counters,
    ) -> Result<(), YivacyError> {
        let sql = match key {
            ContextKey::Unigram(_) => UPSERT_CONTEXT_UNIGRAM_SQL,
            ContextKey::Bigram(_, _) => UPSERT_CONTEXT_BIGRAM_SQL,
        };
        let mut statement = self.transaction.prepare_cached(sql).map_err(map_io)?;
        match key {
            ContextKey::Unigram(word) => {
                statement
                    .execute(params![
                        word,
                        counters.frequency,
                        counters.effective_frequency,
                    ])
                    .map_err(map_io)?;
                if self.pending_new_context {
                    self.context_counts.unigrams += 1;
                    self.pending_new_context = false;
                }
            }
            ContextKey::Bigram(previous_word, next_word) => {
                statement
                    .execute(params![
                        previous_word,
                        next_word,
                        counters.frequency,
                        counters.effective_frequency,
                    ])
                    .map_err(map_io)?;
                if self.pending_new_context {
                    self.context_counts.bigrams += 1;
                    self.pending_new_context = false;
                }
            }
        }
        Ok(())
    }
}

fn counters_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Counters> {
    Ok(Counters {
        frequency: row.get(0)?,
        effective_frequency: row.get(1)?,
    })
}

fn encode_reading(reading: &[String]) -> String {
    reading.join(" ")
}

fn decode_reading(raw: &str) -> Vec<String> {
    if raw.is_empty() {
        Vec::new()
    } else {
        raw.split(' ').map(str::to_owned).collect()
    }
}

fn map_io(error: impl std::fmt::Display) -> YivacyError {
    #[cfg(test)]
    eprintln!("learning write failed: {error}");
    #[cfg(not(test))]
    let _ = error;
    YivacyError::new(ErrorCode::Io)
}
