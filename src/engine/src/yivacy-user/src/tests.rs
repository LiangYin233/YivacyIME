use super::{
    ContextCount, LearningEvent, LearningSinkAdapter, LearningStore, UserContextSnapshot,
    UserDataExport, UserDictionaryClearScope, UserDictionaryLayer, UserOverlay,
    MAX_CONTEXT_ENTRIES, USER_DATA_FORMAT_VERSION,
};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use yivacy_types::{
    CandidateSource, CommitResult, ContextScoreSnapshot, LearningSink, LearningToken,
};

fn path(label: &str) -> std::path::PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    std::env::temp_dir().join(format!(
        "yivacy-user-{label}-{}-{}.db",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn remove_database(path: &std::path::Path) {
    for file in [
        path.to_path_buf(),
        path.with_extension("db-wal"),
        path.with_extension("db-shm"),
    ] {
        let _ = std::fs::remove_file(file);
    }
}

fn event() -> LearningEvent {
    LearningEvent {
        code: "shu".to_owned(),
        text: "数".to_owned(),
        source: CandidateSource::Dictionary,
        token_path: Vec::new(),
        permanent: false,
    }
}

fn event_with_path(tokens: &[(&str, &str)]) -> LearningEvent {
    let mut event = event();
    event.token_path = tokens
        .iter()
        .map(|(code, text)| LearningToken {
            code: (*code).to_owned(),
            text: (*text).to_owned(),
            reading: Vec::new(),
        })
        .collect();
    event
}

#[test]
fn accepted_commits_are_reloaded_from_sqlite() {
    let path = path("reload");
    let store = LearningStore::open(&path).expect("store should open");
    assert!(store.overlay().is_empty());
    assert!(store.record(event()));
    store.flush().expect("writer should flush");
    assert_eq!(store.overlay().frequency("shu", "数"), 1);
    let exported: UserDataExport =
        serde_json::from_slice(&store.export_json().expect("export should work"))
            .expect("export should parse");
    assert_eq!(exported.event_sequence, 1);
    assert_eq!(exported.entries[0].last_sequence, Some(1));
    drop(store);
    let store = LearningStore::open(&path).expect("store should reopen");
    assert_eq!(store.overlay().frequency("shu", "数"), 1);
    assert_eq!(
        store
            .dictionary_page(UserDictionaryLayer::Permanent, 0, 8)
            .expect("permanent page should be queryable")
            .total_count,
        0
    );
    let mut next_event = event();
    next_event.text = "书".to_owned();
    assert!(store.record(next_event));
    store.flush().expect("next event should persist");
    let exported: UserDataExport =
        serde_json::from_slice(&store.export_json().expect("export should work"))
            .expect("export should parse");
    assert_eq!(exported.event_sequence, 2);
    assert_eq!(
        exported
            .entries
            .iter()
            .find(|entry| entry.text == "数")
            .expect("first learning row should remain")
            .last_sequence,
        Some(1)
    );
    assert_eq!(
        exported
            .entries
            .iter()
            .find(|entry| entry.text == "书")
            .expect("second learning row should exist")
            .last_sequence,
        Some(2)
    );
    assert!(
        store.overlay().ranked_frequency("shu", "数")
            < store.overlay().ranked_frequency("shu", "书")
    );
    drop(store);
    remove_database(&path);
}

#[test]
fn authoritative_reading_keys_learned_phrase_across_abbreviations_and_restart() {
    let database_path = path("learned-reading");
    let store = LearningStore::open(&database_path).expect("store should open");
    let mut learned = event_with_path(&[("j", "甲"), ("y", "乙")]);
    learned.code = "jy".to_owned();
    learned.text = "甲乙".to_owned();
    learned.token_path[0].reading = vec!["jia".to_owned()];
    learned.token_path[1].reading = vec!["yi".to_owned()];
    assert!(store.record(learned));
    store.flush().expect("phrase should persist");

    let snapshot = store.overlay().context_snapshot();
    assert_eq!(snapshot.word_preference_q16("甲"), 4_096);
    assert_eq!(snapshot.phrase_bonus_q16("jiayi", "甲乙"), 4_096);
    assert_eq!(snapshot.phrase_bonus_q16("jiayi", "家一"), 0);
    assert_eq!(snapshot.phrase_bonus_q16("jy", "甲乙"), 0);
    assert_eq!(snapshot.learned_words().len(), 1);
    assert_eq!(snapshot.learned_words()[0].code, "jiayi");
    assert_eq!(snapshot.learned_words()[0].reading, ["jia", "yi"]);
    let bytes = store.export_json().expect("export should work");
    let exported: UserDataExport = serde_json::from_slice(&bytes).expect("export should parse");
    assert_eq!(exported.format_version, 1);
    assert_eq!(exported.entries[0].code, "jiayi");
    assert_eq!(exported.entries[0].reading, ["jia", "yi"]);
    drop(store);

    let imported_path = path("learned-reading-import");
    let imported = LearningStore::open(&imported_path).expect("target should open");
    imported
        .import_json(&bytes)
        .expect("v1 export should import");
    assert_eq!(
        imported.overlay().context_snapshot().learned_words()[0].reading,
        ["jia", "yi"]
    );
    drop(imported);
    remove_database(&imported_path);

    let reopened = LearningStore::open(&database_path).expect("store should reopen");
    let snapshot = reopened.overlay().context_snapshot();
    assert_eq!(snapshot.learned_words().len(), 1);
    assert_eq!(snapshot.phrase_bonus_q16("jiayi", "甲乙"), 4_096);
    assert_eq!(snapshot.learned_words()[0].text, "甲乙");
    assert_eq!(snapshot.learned_words()[0].reading, ["jia", "yi"]);
    drop(reopened);
    remove_database(&database_path);
}

#[test]
fn healthy_burst_of_events_is_accepted_and_persisted() {
    let path = path("healthy-burst");
    let store = LearningStore::open(&path).expect("store should open");
    let count = 5_000;
    for _ in 0..count {
        assert!(
            store.record(event()),
            "healthy burst should accept each event"
        );
    }
    store.flush().expect("barrier waits for every event");
    let stats = store.stats();
    assert_eq!(stats.accepted, count);
    assert_eq!(stats.persisted, count);
    assert_eq!(stats.pending, 0);
    assert_eq!(store.overlay().frequency("shu", "数"), count as i64);
    drop(store);
    let _ = LearningStore::open(&path).expect("persisted database should reopen");
    remove_database(&path);
}

#[test]
fn writer_retries_transient_sqlite_failure_and_flush_is_a_barrier() {
    let path = path("retry");
    let adapter = LearningSinkAdapter::new(LearningStore::open(&path).expect("store should open"));
    let connection = rusqlite::Connection::open(&path).expect("test connection should open");
    connection
        .execute_batch(
            "CREATE TRIGGER temporarily_reject_learning BEFORE INSERT ON user_entry \
             BEGIN SELECT RAISE(ABORT, 'temporary write failure'); END;",
        )
        .expect("write blocker should install");
    assert!(yivacy_types::LearningSink::record(
        adapter.as_ref(),
        event()
    ));

    let deadline = Instant::now() + Duration::from_secs(3);
    while adapter.is_available() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !adapter.is_available(),
        "writer should report the blocked store"
    );
    assert_eq!(adapter.stats().unwrap().pending, 1);

    let (flush_sender, flush_receiver) = mpsc::channel();
    let flushing = Arc::clone(&adapter);
    std::thread::spawn(move || {
        flush_sender.send(flushing.flush()).unwrap();
    });
    assert_eq!(
        flush_receiver
            .recv_timeout(Duration::from_millis(150))
            .expect("flush should promptly report the blocked store")
            .err()
            .map(|error| error.code()),
        Some(yivacy_types::ErrorCode::Io)
    );

    connection
        .execute_batch("DROP TRIGGER temporarily_reject_learning;")
        .expect("temporary blocker should be removed");
    let deadline = Instant::now() + Duration::from_secs(5);
    while adapter.stats().unwrap().pending != 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(adapter.stats().unwrap().pending, 0);
    adapter
        .flush()
        .expect("flush should succeed after recovery");
    let stats = adapter.stats().unwrap();
    assert_eq!(stats.accepted, 1);
    assert_eq!(stats.persisted, 1);
    assert_eq!(stats.pending, 0);
    assert!(adapter.is_available());
    drop(connection);
    drop(adapter);
    remove_database(&path);
}

#[test]
fn writer_recovers_multiple_failed_events_in_fifo_order() {
    let path = path("fifo-recovery");
    let adapter = LearningSinkAdapter::new(LearningStore::open(&path).expect("store should open"));
    let connection = rusqlite::Connection::open(&path).expect("test connection should open");
    connection
        .execute_batch(
            "CREATE TRIGGER reject_learning BEFORE INSERT ON user_entry \
             BEGIN SELECT RAISE(ABORT, 'temporary write failure'); END;",
        )
        .expect("write blocker should install");

    let texts = ["甲", "乙", "丙", "丁", "戊"];
    for text in texts {
        let mut event = event();
        event.text = text.to_owned();
        assert!(yivacy_types::LearningSink::record(adapter.as_ref(), event));
    }
    let deadline = Instant::now() + Duration::from_secs(3);
    while adapter.is_available() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !adapter.is_available(),
        "writer should observe write failure"
    );
    assert_eq!(
        adapter.flush().err().map(|error| error.code()),
        Some(yivacy_types::ErrorCode::Io)
    );
    assert_eq!(adapter.stats().unwrap().pending, texts.len() as u64);

    connection
        .execute_batch("DROP TRIGGER reject_learning;")
        .expect("write blocker should be removed");
    let deadline = Instant::now() + Duration::from_secs(5);
    while adapter.stats().unwrap().pending != 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(adapter.stats().unwrap().pending, 0);
    adapter
        .flush()
        .expect("flush should succeed after recovery");
    let stats = adapter.stats().unwrap();
    assert_eq!(stats.accepted, texts.len() as u64);
    assert_eq!(stats.persisted, texts.len() as u64);

    let exported: UserDataExport =
        serde_json::from_slice(&adapter.export_json().expect("export should work"))
            .expect("export should parse");
    assert_eq!(exported.event_sequence, texts.len() as i64);
    for (index, text) in texts.iter().enumerate() {
        let row = exported
            .entries
            .iter()
            .find(|entry| entry.text == *text)
            .expect("each accepted event should persist");
        assert_eq!(row.last_sequence, Some(index as i64 + 1));
    }

    drop(connection);
    drop(adapter);
    let reopened = LearningStore::open(&path).expect("recovered database should reopen");
    assert_eq!(reopened.stats().accepted, 0);
    for text in texts {
        assert_eq!(reopened.overlay().frequency("shu", text), 1);
    }
    let reopened_export: UserDataExport =
        serde_json::from_slice(&reopened.export_json().expect("reopened export should work"))
            .expect("reopened export should parse");
    assert_eq!(reopened_export.event_sequence, texts.len() as i64);
    drop(reopened);
    remove_database(&path);
}

#[test]
fn failed_writes_have_bounded_admission_and_shutdown() {
    let path = path("bounded-failure");
    let adapter = LearningSinkAdapter::new(LearningStore::open(&path).expect("store should open"));
    let connection = rusqlite::Connection::open(&path).expect("test connection should open");
    connection
        .execute_batch(
            "CREATE TRIGGER reject_learning BEFORE INSERT ON user_entry \
             BEGIN SELECT RAISE(ABORT, 'write failure'); END;",
        )
        .expect("write blocker should install");
    assert!(yivacy_types::LearningSink::record(
        adapter.as_ref(),
        event()
    ));
    let deadline = Instant::now() + Duration::from_secs(3);
    while adapter.is_available() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        !adapter.is_available(),
        "writer should observe write failure"
    );

    for _ in 1..8_192 {
        assert!(yivacy_types::LearningSink::record(
            adapter.as_ref(),
            event()
        ));
    }
    assert!(!yivacy_types::LearningSink::record(
        adapter.as_ref(),
        event()
    ));
    let stats = adapter.stats().expect("stats should be available");
    assert_eq!(stats.accepted, 8_192);
    assert_eq!(stats.pending, 8_192);
    assert_eq!(stats.persisted, 0);
    assert_eq!(
        adapter.flush().err().map(|error| error.code()),
        Some(yivacy_types::ErrorCode::Io)
    );
    assert_eq!(
        adapter
            .clear_dictionary(UserDictionaryClearScope::All)
            .err()
            .map(|error| error.code()),
        Some(yivacy_types::ErrorCode::Io)
    );
    assert_eq!(adapter.stats().unwrap().pending, 8_192);

    let started = Instant::now();
    drop(adapter);
    assert!(started.elapsed() < Duration::from_secs(2));
    drop(connection);
    remove_database(&path);
}

#[test]
fn commit_conversion_copies_only_committed_text() {
    let commit = CommitResult {
        text: "输入".to_owned(),
        source: CandidateSource::Dictionary,
        candidate_id: 7,
    };
    let event = LearningEvent::from_commit("shuru", &commit);
    assert_eq!(event.text, "输入");
    assert_eq!(event.code, "shuru");
}

#[test]
fn clear_removes_all_full_pinyin_learning_rows() {
    let path = path("clear");
    let store = LearningStore::open(&path).expect("store should open");
    store.record(event_with_path(&[("a", "甲"), ("b", "乙")]));
    store.flush().expect("event should persist");
    store.clear().expect("user data should clear");
    assert_eq!(store.overlay().frequency("shu", "数"), 0);
    assert!(store.overlay().context_unigrams.is_empty());
    assert!(store.overlay().context_bigrams.is_empty());
    drop(store);
    remove_database(&path);
}

#[test]
fn runtime_sink_adapter_enqueues_without_store_lock_and_flushes() {
    let path = path("adapter");
    let adapter = LearningSinkAdapter::new(LearningStore::open(&path).expect("store should open"));
    assert!(yivacy_types::LearningSink::record(
        adapter.as_ref(),
        event()
    ));
    adapter.flush().expect("adapter should flush");
    let stats = adapter.stats().expect("stats should work");
    assert_eq!(stats.accepted, 1);
    assert_eq!(stats.persisted, 1);
    assert_eq!(stats.pending, 0);
    drop(adapter);
    remove_database(&path);
}

#[test]
fn export_import_round_trip_is_v1_and_replaces_rows_transactionally() {
    let source_path = path("export-source");
    let target_path = path("export-target");
    let source = LearningStore::open(&source_path).expect("source should open");
    let mut source_event = event_with_path(&[("jia", "甲"), ("yi", "乙")]);
    source_event.code = "jiayi".to_owned();
    source_event.text = "甲乙".to_owned();
    source_event.permanent = true;
    source.record(source_event);
    source.flush().expect("source should flush");
    let bytes = source.export_json().expect("export should work");
    let exported: UserDataExport = serde_json::from_slice(&bytes).expect("export is JSON");
    assert_eq!(exported.format_version, USER_DATA_FORMAT_VERSION);
    assert_eq!(exported.schema_version, 1);
    assert_eq!(exported.entries.len(), 2);
    assert_eq!(exported.context_unigrams.len(), 2);
    assert_eq!(exported.context_bigrams.len(), 1);

    let target = LearningStore::open(&target_path).expect("target should open");
    target.record(event());
    target
        .import_json(&bytes)
        .expect("import should replace rows");
    assert_eq!(target.overlay().frequency("shu", "数"), 0);
    assert!(target.overlay().context_snapshot().score_q16("甲", "乙") > 0);
    assert_eq!(
        target
            .dictionary_page(UserDictionaryLayer::Permanent, 0, 8)
            .expect("imported permanent page should be queryable")
            .total_count,
        1
    );
    drop(source);
    drop(target);
    remove_database(&source_path);
    remove_database(&target_path);
}

#[test]
fn legacy_v4_export_imports_and_is_reexported_as_v1() {
    let source_path = path("legacy-v4-export-source");
    let target_path = path("legacy-v4-export-target");
    let source = LearningStore::open(&source_path).expect("source should open");
    assert!(source.record(event()));
    source.flush().expect("source should flush");
    let mut legacy_export: serde_json::Value =
        serde_json::from_slice(&source.export_json().expect("export should work"))
            .expect("export should be JSON");
    legacy_export["format_version"] = serde_json::json!(4);
    legacy_export["schema_version"] = serde_json::json!(4);
    let legacy_bytes = serde_json::to_vec(&legacy_export).expect("legacy export should serialize");

    let target = LearningStore::open(&target_path).expect("target should open");
    target
        .import_json(&legacy_bytes)
        .expect("v4 export should import");
    assert_eq!(target.overlay().frequency("shu", "数"), 1);
    let normalized: UserDataExport =
        serde_json::from_slice(&target.export_json().expect("normalized export should work"))
            .expect("normalized export should parse");
    assert_eq!(normalized.format_version, 1);
    assert_eq!(normalized.schema_version, 1);

    drop(source);
    drop(target);
    remove_database(&source_path);
    remove_database(&target_path);
}

#[test]
fn settings_dictionary_export_shape_imports_both_layers_as_v1() {
    let database_path = path("settings-export-shape");
    let store = LearningStore::open(&database_path).expect("store should open");
    let exported = serde_json::json!({
        "format_version": 1,
        "schema_version": 1,
        "event_sequence": 0,
        "entries": [
            {
                "layer": "permanent",
                "code": "jiayi",
                "text": "甲乙",
                "reading": [],
                "frequency": null,
                "last_sequence": null,
                "source": null
            },
            {
                "layer": "frequency",
                "code": "shu",
                "text": "书",
                "reading": [],
                "frequency": 3,
                "last_sequence": 0,
                "source": "dictionary"
            }
        ],
        "context_unigrams": [],
        "context_bigrams": []
    });

    store
        .import_json(exported.to_string().as_bytes())
        .expect("settings export shape should import");
    let permanent = store
        .dictionary_page(UserDictionaryLayer::Permanent, 0, 8)
        .expect("permanent page should load");
    let frequency = store
        .dictionary_page(UserDictionaryLayer::Frequency, 0, 8)
        .expect("frequency page should load");
    assert_eq!(permanent.total_count, 1);
    assert_eq!(frequency.total_count, 1);
    assert_eq!(frequency.entries[0].frequency, Some(3));

    drop(store);
    remove_database(&database_path);
}

#[test]
fn permanent_dictionary_deduplicates_reopens_and_has_no_entry_limit() {
    let database_path = path("permanent-deduplicate");
    let store = LearningStore::open(&database_path).expect("store should open");
    let mut permanent = event_with_path(&[("jia", "甲"), ("yi", "乙")]);
    permanent.code = "jiayi".to_owned();
    permanent.text = "甲乙".to_owned();
    permanent.permanent = true;
    permanent.token_path[0].reading = vec!["jia".to_owned()];
    permanent.token_path[1].reading = vec!["yi".to_owned()];
    assert!(store.record(permanent.clone()));
    assert!(store.record(permanent));
    store.flush().expect("both commits should persist");

    let page = store
        .dictionary_page(UserDictionaryLayer::Permanent, 0, 8)
        .expect("permanent page should be queryable");
    assert_eq!(page.total_count, 1);
    assert_eq!(page.entries.len(), 1);
    assert_eq!(page.entries[0].frequency, None);
    assert_eq!(store.overlay().frequency("jiayi", "甲乙"), 2);
    let exported: UserDataExport =
        serde_json::from_slice(&store.export_json().expect("export should work"))
            .expect("export should parse");
    let permanent_export = exported
        .entries
        .iter()
        .find(|entry| entry.layer == UserDictionaryLayer::Permanent)
        .expect("permanent row should be exported");
    assert_eq!(permanent_export.frequency, None);
    assert_eq!(permanent_export.reading, ["jia", "yi"]);
    drop(store);

    let connection = rusqlite::Connection::open(&database_path)
        .expect("database should be accessible to advance the decay clock");
    connection
        .execute(
            "UPDATE learning_state SET event_sequence = 100000 WHERE singleton = 1",
            [],
        )
        .expect("decay clock should advance");
    drop(connection);

    let reopened = LearningStore::open(&database_path).expect("store should reopen");
    let snapshot = reopened.overlay().context_snapshot();
    assert_eq!(snapshot.learned_words().len(), 1);
    assert_eq!(snapshot.learned_words()[0].text, "甲乙");
    assert_eq!(snapshot.learned_words()[0].reading, ["jia", "yi"]);
    assert_eq!(snapshot.phrase_bonus_q16("jiayi", "甲乙"), 4_096);
    assert_eq!(
        reopened
            .dictionary_page(UserDictionaryLayer::Permanent, 0, 8)
            .expect("reopened permanent page should be queryable")
            .total_count,
        1
    );
    drop(reopened);
    remove_database(&database_path);

    let database_path = path("permanent-unbounded");
    drop(LearningStore::open(&database_path).expect("fresh database should open"));
    let mut connection = rusqlite::Connection::open(&database_path)
        .expect("database should be accessible for a direct fixture write");
    let transaction = connection
        .transaction()
        .expect("bulk insert transaction should start");
    {
        let mut insert = transaction
            .prepare(
                "INSERT INTO user_permanent_entry(code, text, reading_json) VALUES (?1, ?2, '[]')",
            )
            .expect("permanent insert should prepare");
        for index in 0..=MAX_CONTEXT_ENTRIES {
            insert
                .execute(rusqlite::params![
                    format!("code{index}"),
                    format!("word{index}")
                ])
                .expect("permanent rows should have no count limit");
        }
    }
    transaction.commit().expect("bulk insert should commit");
    drop(connection);
    let reopened = LearningStore::open(&database_path).expect("unbounded database should reopen");
    let page = reopened
        .dictionary_page(
            UserDictionaryLayer::Permanent,
            MAX_CONTEXT_ENTRIES as u64,
            8,
        )
        .expect("last permanent page should be queryable");
    assert_eq!(page.total_count, (MAX_CONTEXT_ENTRIES + 1) as u64);
    assert_eq!(page.entries.len(), 1);
    drop(reopened);
    remove_database(&database_path);
}

#[test]
fn dictionary_pages_deletion_and_clear_keep_the_overlay_in_sync() {
    let database_path = path("dictionary-management");
    let store = LearningStore::open(&database_path).expect("store should open");
    let mut permanent = event();
    permanent.code = "permanent".to_owned();
    permanent.text = "永久词".to_owned();
    permanent.permanent = true;
    assert!(store.record(event()));
    assert!(store.record(permanent.clone()));
    store.flush().expect("both layers should persist");

    let frequency_page = store
        .dictionary_page(UserDictionaryLayer::Frequency, 0, 1)
        .expect("frequency page should be queryable");
    assert_eq!(frequency_page.total_count, 2);
    assert_eq!(frequency_page.entries.len(), 1);
    assert_eq!(frequency_page.entries[0].frequency, Some(1));
    let permanent_page = store
        .dictionary_page(UserDictionaryLayer::Permanent, 0, 8)
        .expect("permanent page should be queryable");
    assert_eq!(permanent_page.total_count, 1);
    assert_eq!(permanent_page.entries[0].frequency, None);

    store
        .delete_dictionary_entry(
            UserDictionaryLayer::Permanent,
            "permanent".to_owned(),
            "永久词".to_owned(),
        )
        .expect("one permanent entry should delete");
    assert_eq!(
        store
            .dictionary_page(UserDictionaryLayer::Permanent, 0, 8)
            .unwrap()
            .total_count,
        0
    );
    assert_eq!(store.overlay().context_snapshot().learned_words().len(), 2);

    assert!(store.record(permanent.clone()));
    store.flush().expect("permanent row should return");
    store
        .clear_dictionary(UserDictionaryClearScope::Permanent)
        .expect("permanent layer should clear");
    assert_eq!(store.overlay().frequency("shu", "数"), 1);
    assert_eq!(store.overlay().context_snapshot().learned_words().len(), 2);

    assert!(store.record(permanent));
    store.flush().expect("permanent row should return");
    store
        .clear_dictionary(UserDictionaryClearScope::Frequency)
        .expect("frequency layer should clear");
    assert_eq!(store.overlay().frequency("shu", "数"), 0);
    assert_eq!(
        store
            .dictionary_page(UserDictionaryLayer::Permanent, 0, 8)
            .unwrap()
            .total_count,
        1
    );
    assert_eq!(store.overlay().context_snapshot().learned_words().len(), 1);
    store
        .clear_dictionary(UserDictionaryClearScope::All)
        .expect("both layers should clear");
    assert!(store.overlay().is_empty());
    assert_eq!(
        store
            .dictionary_page(UserDictionaryLayer::Frequency, 0, 8)
            .unwrap()
            .total_count,
        0
    );
    assert_eq!(
        store
            .dictionary_page(UserDictionaryLayer::Permanent, 0, 8)
            .unwrap()
            .total_count,
        0
    );
    drop(store);
    remove_database(&database_path);
}

#[test]
fn unsupported_export_shapes_and_versions_are_rejected_without_mutation() {
    let path = path("strict-export");
    let store = LearningStore::open(&path).expect("store should open");
    store.record(event());
    store.flush().expect("baseline event should persist");
    let unknown_field = r#"{
      "format_version": 2,
      "schema_version": 2,
      "event_sequence": 1,
      "entries": [{"code":"ci","text":"词","frequency":3,"last_sequence":1,"source":"dictionary","unexpected":true}],
      "context_unigrams": [],
      "context_bigrams": []
    }"#.as_bytes();
    assert_eq!(
        store
            .import_json(unknown_field)
            .err()
            .map(|error| error.code()),
        Some(yivacy_types::ErrorCode::Parse)
    );
    let unsupported_version = r#"{
      "format_version": 2,
      "schema_version": 999,
      "event_sequence": 0,
      "entries": [],
      "context_unigrams": [],
      "context_bigrams": []
    }"#
    .as_bytes();
    assert_eq!(
        store
            .import_json(unsupported_version)
            .err()
            .map(|error| error.code()),
        Some(yivacy_types::ErrorCode::UnsupportedPack)
    );
    assert_eq!(store.overlay().frequency("shu", "数"), 1);
    drop(store);
    remove_database(&path);
}

#[test]
fn recency_decay_uses_learning_event_order() {
    let mut overlay = UserOverlay::default();
    overlay.increment(&event());
    overlay.increment(&event());
    assert_eq!(overlay.ranked_frequency("shu", "数"), 2.0);
    overlay.event_sequence += super::LEARNING_HALF_LIFE_EVENTS;
    let decayed = overlay.ranked_frequency("shu", "数");
    assert!((decayed - 1.0).abs() < 1e-9);
    assert!(
        (super::event_weighted_count(2, 42, 42 + super::LEARNING_HALF_LIFE_EVENTS) - 1.0).abs()
            < 1e-9
    );
}

#[test]
fn contextual_counts_use_add_one_smoothing() {
    let mut overlay = UserOverlay::default();
    overlay.increment(&event_with_path(&[("a", "甲"), ("b", "乙")]));
    overlay.increment(&event_with_path(&[("a", "甲"), ("b", "乙")]));
    overlay.increment(&event_with_path(&[("c", "丙"), ("b", "乙")]));

    let snapshot = overlay.context_snapshot();
    assert!(snapshot.score_q16("甲", "乙") > 0);
    assert!(snapshot.score_q16("甲", "未见词") > 0);
    assert!(snapshot.score_q16("甲", "丙") < 0);
    assert_eq!(snapshot.score_q16("", "乙"), 0);
}

fn original_context_score_q16(
    snapshot: &UserContextSnapshot,
    previous_word: &str,
    next_word: &str,
) -> i32 {
    if previous_word.is_empty() || snapshot.bigram.is_empty() {
        return 0;
    }
    let Some(outgoing) = snapshot
        .outgoing
        .get(previous_word)
        .map(|outgoing| outgoing.count)
    else {
        return 0;
    };
    let vocabulary = snapshot.unigram.len().max(1) as f64;
    let transition = snapshot
        .bigram
        .get(previous_word)
        .and_then(|next_counts| next_counts.get(next_word))
        .copied()
        .unwrap_or(0.0);
    let unigram = snapshot.unigram.get(next_word).copied().unwrap_or(0.0);
    let conditional_probability = (transition + 1.0) / (outgoing + vocabulary);
    let unigram_probability = (unigram + 1.0) / (snapshot.total_unigrams + vocabulary);
    let score = (conditional_probability / unigram_probability).log2() * 4_096.0;
    if !score.is_finite() {
        return 0;
    }
    score.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32
}

#[test]
fn precomputed_missing_context_scores_match_the_original_formula_exactly() {
    let mut overlay = UserOverlay::default();
    overlay.event_sequence = 10;
    overlay.context_bigrams.extend([
        (
            ("甲".to_owned(), "乙".to_owned()),
            ContextCount {
                frequency: 7,
                last_sequence: 10,
            },
        ),
        (
            ("甲".to_owned(), "丙".to_owned()),
            ContextCount {
                frequency: 3,
                last_sequence: 5,
            },
        ),
        (
            ("甲".to_owned(), "零".to_owned()),
            ContextCount {
                frequency: 0,
                last_sequence: 10,
            },
        ),
        (
            ("乙".to_owned(), "甲".to_owned()),
            ContextCount {
                frequency: 4,
                last_sequence: 8,
            },
        ),
    ]);
    overlay.context_unigrams.extend([
        (
            "甲".to_owned(),
            ContextCount {
                frequency: 6,
                last_sequence: 10,
            },
        ),
        (
            "已知".to_owned(),
            ContextCount {
                frequency: 3,
                last_sequence: 7,
            },
        ),
        (
            "零".to_owned(),
            ContextCount {
                frequency: 0,
                last_sequence: 10,
            },
        ),
    ]);
    let snapshot = overlay.context_snapshot();

    for (previous, next) in [
        ("甲", "乙"),
        ("甲", "丙"),
        ("甲", "已知"),
        ("甲", "完全未见"),
        ("甲", "零"),
        ("乙", "甲"),
        ("乙", "完全未见"),
        ("陌生", "甲"),
        ("", "已知"),
    ] {
        assert_eq!(
            snapshot.score_q16(previous, next),
            original_context_score_q16(&snapshot, previous, next),
            "score mismatch for ({previous:?}, {next:?})"
        );
    }
    assert_eq!(
        snapshot.score_q16("甲", "完全未见"),
        snapshot.outgoing["甲"].missing_transition_and_unigram_score_q16
    );
}

#[test]
fn context_snapshot_cache_reuses_and_invalidates_after_learning_changes() {
    let path = path("context-cache");
    let adapter = LearningSinkAdapter::new(LearningStore::open(&path).expect("store should open"));
    let first = adapter
        .context_score_snapshot()
        .expect("empty context snapshot should be available");
    assert!(!first.has_ranking_data());
    assert_eq!(first.context_history_window(&[]), Some(0));
    assert_eq!(first.context_history_window(&["甲".to_owned()]), Some(0));
    let repeated = adapter
        .context_score_snapshot()
        .expect("cached context snapshot should be available");
    assert!(Arc::ptr_eq(&first, &repeated));

    assert!(adapter.record(event_with_path(&[("jia", "甲"), ("yi", "乙")])));
    adapter.flush().expect("learning event should flush");
    let learned = adapter
        .context_score_snapshot()
        .expect("updated context snapshot should be available");
    assert!(learned.has_ranking_data());
    assert!(!Arc::ptr_eq(&first, &learned));
    assert!(learned.score_q16("甲", "乙") > 0);
    let one_word_history = ["甲".to_owned()];
    let longer_history = ["乙".to_owned(), "甲".to_owned()];
    let no_outgoing_history = ["乙".to_owned()];
    assert_eq!(learned.context_history_window(&one_word_history), Some(1));
    assert_eq!(learned.context_history_window(&longer_history), Some(1));
    assert_eq!(
        learned.context_history_window(&no_outgoing_history),
        Some(0)
    );
    assert_eq!(
        learned.score_context_q16(&one_word_history, "乙"),
        learned.score_context_q16(&longer_history, "乙")
    );
    assert_eq!(learned.score_context_q16(&no_outgoing_history, "甲"), 0);
    assert_eq!(learned.score_context_q16(&no_outgoing_history, "乙"), 0);
    assert_eq!(learned.score_context_q16(&[], "乙"), 0);

    let empty_export = UserDataExport {
        format_version: USER_DATA_FORMAT_VERSION,
        schema_version: 1,
        event_sequence: 0,
        entries: Vec::new(),
        context_unigrams: Vec::new(),
        context_bigrams: Vec::new(),
    };
    adapter
        .import_json(&serde_json::to_vec(&empty_export).expect("empty export should serialize"))
        .expect("import should clear learned context");
    let cleared = adapter
        .context_score_snapshot()
        .expect("cleared context snapshot should be available");
    assert!(!cleared.has_ranking_data());
    assert_eq!(cleared.context_history_window(&[]), Some(0));
    assert!(!Arc::ptr_eq(&learned, &cleared));
    assert_eq!(cleared.score_q16("甲", "乙"), 0);

    drop(adapter);
    remove_database(&path);
}

#[test]
fn database_schema_is_v1_and_normalizes_v4_while_rejecting_other_versions() {
    let database_path = path("schema-v1");
    let legacy_path = path("schema-v4");
    let unsupported_path = path("schema-v3");
    let store = LearningStore::open(&database_path).expect("fresh v1 database should open");
    drop(store);
    let connection =
        rusqlite::Connection::open(&database_path).expect("database should remain openable");
    let version: i32 = connection
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .expect("schema version should be queryable");
    assert_eq!(version, 1);
    drop(connection);

    let store = LearningStore::open(&legacy_path).expect("legacy fixture should open");
    assert!(store.record(event()));
    store.flush().expect("legacy fixture row should persist");
    drop(store);
    let connection =
        rusqlite::Connection::open(&legacy_path).expect("legacy database should remain openable");
    connection
        .execute(
            "UPDATE schema_meta SET value = 4 WHERE key = 'schema_version'",
            [],
        )
        .expect("legacy schema marker should be set");
    drop(connection);

    let store = LearningStore::open(&legacy_path).expect("v4 database should normalize and open");
    assert_eq!(store.overlay().frequency("shu", "数"), 1);
    drop(store);
    let connection = rusqlite::Connection::open(&legacy_path)
        .expect("normalized database should remain openable");
    let normalized_version: i32 = connection
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .expect("normalized schema version should be queryable");
    let preserved_frequency: i64 = connection
        .query_row(
            "SELECT frequency FROM user_entry WHERE code = 'shu' AND text = '数'",
            [],
            |row| row.get(0),
        )
        .expect("previous learning row should remain");
    assert_eq!(normalized_version, 1);
    assert_eq!(preserved_frequency, 1);
    drop(connection);

    {
        let connection =
            rusqlite::Connection::open(&unsupported_path).expect("database should open");
        connection
            .execute_batch(
                "CREATE TABLE schema_meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);\
                 INSERT INTO schema_meta(key, value) VALUES ('schema_version', 3);",
            )
            .expect("unsupported schema fixture should be created");
    }
    assert_eq!(
        LearningStore::open(&unsupported_path)
            .err()
            .map(|error| error.code()),
        Some(yivacy_types::ErrorCode::UnsupportedPack)
    );
    remove_database(&database_path);
    remove_database(&legacy_path);
    remove_database(&unsupported_path);

    let database_path = path("schema-v2-unsupported");
    {
        let connection =
            rusqlite::Connection::open(&database_path).expect("v2 database should be creatable");
        connection
            .execute_batch(
                "CREATE TABLE schema_meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);\
                 INSERT INTO schema_meta(key, value) VALUES ('schema_version', 2);\
                 CREATE TABLE user_entry (code TEXT NOT NULL, text TEXT NOT NULL, frequency INTEGER NOT NULL, last_sequence INTEGER NOT NULL, source INTEGER NOT NULL, PRIMARY KEY(code, text));\
                 INSERT INTO user_entry(code, text, frequency, last_sequence, source) VALUES ('jy', '甲乙', 2, 4, 1);",
            )
            .expect("v2 database fixture should be inserted");
    }
    assert_eq!(
        LearningStore::open(&database_path)
            .err()
            .map(|error| error.code()),
        Some(yivacy_types::ErrorCode::UnsupportedPack)
    );
    let connection = rusqlite::Connection::open(&database_path)
        .expect("rejected v2 database should remain intact");
    let schema_version: i32 = connection
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .expect("original schema version should remain");
    let journal_mode: String = connection
        .query_row("PRAGMA journal_mode", [], |row| row.get(0))
        .expect("original journal mode should remain");
    let has_reading_column: bool = connection
        .prepare("PRAGMA table_info(user_entry)")
        .expect("legacy table should remain queryable")
        .query_map([], |row| row.get::<_, String>(1))
        .expect("legacy columns should be queryable")
        .filter_map(Result::ok)
        .any(|column| column == "reading_json");
    assert_eq!(schema_version, 2);
    assert_eq!(journal_mode, "delete");
    assert!(!has_reading_column);
    let saved_frequency: i64 = connection
        .query_row(
            "SELECT frequency FROM user_entry WHERE code = 'jy' AND text = '甲乙'",
            [],
            |row| row.get(0),
        )
        .expect("legacy learning row should remain");
    assert_eq!(saved_frequency, 2);
    drop(connection);

    let imported_path = path("v2-json-unsupported");
    let imported = LearningStore::open(&imported_path).expect("current target store should open");
    imported.record(event());
    imported
        .flush()
        .expect("current learning row should persist");
    let v2_json = r#"{
      "format_version": 2,
      "schema_version": 2,
      "event_sequence": 0,
      "entries": [],
      "context_unigrams": [],
      "context_bigrams": []
    }"#
    .as_bytes();
    assert!(imported.import_json(v2_json).is_err());
    assert_eq!(imported.overlay().frequency("shu", "数"), 1);
    drop(imported);
    remove_database(&database_path);
    remove_database(&imported_path);
}
