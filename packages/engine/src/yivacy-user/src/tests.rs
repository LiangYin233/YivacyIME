use crate::context::UserContextSnapshot;
use crate::data::{UserDataExport, UserDictionaryClearScope, UserDictionaryLayer};
use crate::learning_store::LearningStore;
use crate::overlay::{
    decayed_effective_count_with_parameters, preference_q16_with_parameters, UserOverlay,
};
use crate::policy::Counters;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use yivacy_rules::LearningParameters;
use yivacy_types::LearningEvent;
use yivacy_types::{
    CandidateSource, ContextScoreSnapshot, LearnedWord, LearningSink, LearningToken,
};

fn learning_half_life_events() -> i64 {
    LearningParameters::DEFAULT.half_life_events as i64
}

fn decayed_effective_count(effective: f64, last: i64, current: i64) -> f64 {
    decayed_effective_count_with_parameters(&LearningParameters::DEFAULT, effective, last, current)
}

fn preference_q16(frequency: f64) -> i32 {
    preference_q16_with_parameters(&LearningParameters::DEFAULT, frequency)
}

fn collect_learned_words(snapshot: &dyn ContextScoreSnapshot) -> Vec<&LearnedWord> {
    let index = snapshot.learned_word_index();
    index
        .groups()
        .iter()
        .flat_map(|group| &group.words)
        .collect()
}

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
        selection_signals: Vec::new(),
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
fn merge_unions_rebases_and_is_idempotent_after_restart() {
    let database = path("merge");
    let store = LearningStore::open(&database).unwrap();
    assert!(store.record(event()));
    store.flush().unwrap();
    let mut backup: UserDataExport = serde_json::from_slice(&store.export_json().unwrap()).unwrap();
    backup.event_sequence = 1000;
    backup.entries[0].frequency = Some(20);
    backup.entries[0].effective_frequency = 10.0;
    backup.entries[0].last_sequence = Some(1000);
    backup.entries[0].reading = vec!["shu".into()];
    let mut added = backup.entries[0].clone();
    added.code = "zi".into();
    added.text = "字".into();
    added.reading = vec!["zi".into()];
    backup.entries.push(added);
    let bytes = serde_json::to_vec(&backup).unwrap();
    let report = store.merge_json(&bytes).unwrap();
    assert_eq!(report.frequency.added, 1);
    assert_eq!(report.frequency.updated, 1);
    let first = store.export_json().unwrap();
    let report = store.merge_json(&bytes).unwrap();
    assert_eq!(report.frequency.unchanged, 2);
    assert_eq!(first, store.export_json().unwrap());
    let export: UserDataExport = serde_json::from_slice(&first).unwrap();
    assert_eq!(export.event_sequence, 1);
    assert!(export
        .entries
        .iter()
        .all(|row| row.last_sequence == Some(1)));
    drop(store);
    let store = LearningStore::open(&database).unwrap();
    assert_eq!(first, store.export_json().unwrap());
    assert!(store.record(event()));
    store.flush().unwrap();
    let export: UserDataExport = serde_json::from_slice(&store.export_json().unwrap()).unwrap();
    assert_eq!(export.event_sequence, 2);
    export
        .validate_with_parameters(&Default::default())
        .unwrap();
    drop(store);
    remove_database(&database);
}

#[test]
fn merge_keeps_local_readings_and_rejects_context_union_over_capacity() {
    let database = path("merge-capacity");
    let parameters = yivacy_rules::LearningParameters {
        max_context_entries: 1,
        ..Default::default()
    };
    let store = LearningStore::open_with_parameters(&database, parameters).unwrap();
    assert!(store.record(event_with_path(&[("shu", "数")])));
    store.flush().unwrap();
    let mut backup: UserDataExport = serde_json::from_slice(&store.export_json().unwrap()).unwrap();
    let before = store.export_json().unwrap();
    backup.context_unigrams[0].word = "字".into();
    let error = store
        .merge_json(&serde_json::to_vec(&backup).unwrap())
        .unwrap_err();
    assert_eq!(error.code(), yivacy_types::ErrorCode::ResourceLimit);
    assert_eq!(before, store.export_json().unwrap());
    backup.context_unigrams.clear();
    backup.entries[0].reading = vec!["shu".into()];
    store
        .merge_json(&serde_json::to_vec(&backup).unwrap())
        .unwrap();
    backup.entries[0].reading = vec!["zi".into()];
    let report = store
        .merge_json(&serde_json::to_vec(&backup).unwrap())
        .unwrap();
    assert_eq!(report.reading_conflicts, 1);
    let result: UserDataExport = serde_json::from_slice(&store.export_json().unwrap()).unwrap();
    assert_eq!(result.entries[0].reading, ["shu"]);
    drop(store);
    remove_database(&database);
}

#[test]
fn failed_merge_transaction_leaves_overlay_and_database_unchanged() {
    let database = path("merge-rollback");
    let store = LearningStore::open(&database).unwrap();
    assert!(store.record(event()));
    store.flush().unwrap();
    let before = store.export_json().unwrap();
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection.execute_batch("CREATE TRIGGER reject_merge BEFORE INSERT ON user_entry BEGIN SELECT RAISE(ABORT, 'test'); END;").unwrap();
    let mut incoming: UserDataExport = serde_json::from_slice(&before).unwrap();
    incoming.entries[0].frequency = Some(5);
    assert!(store
        .merge_json(&serde_json::to_vec(&incoming).unwrap())
        .is_err());
    assert_eq!(before, store.export_json().unwrap());
    connection
        .execute_batch("DROP TRIGGER reject_merge;")
        .unwrap();
    drop(connection);
    drop(store);
    let store = LearningStore::open(&database).unwrap();
    assert_eq!(before, store.export_json().unwrap());
    drop(store);
    remove_database(&database);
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
fn generated_candidate_source_roundtrips_through_the_existing_sqlite_integer_column() {
    let path = path("generated-source");
    let store = LearningStore::open(&path).expect("store should open");
    let mut generated = event();
    generated.source = CandidateSource::Generated;
    assert!(store.record(generated));
    store.flush().expect("generated source should persist");
    let exported: UserDataExport =
        serde_json::from_slice(&store.export_json().expect("export should work"))
            .expect("export should parse");
    assert_eq!(exported.entries[0].source, Some(CandidateSource::Generated));
    drop(store);

    let reopened = LearningStore::open(&path).expect("store should reopen");
    let exported: UserDataExport =
        serde_json::from_slice(&reopened.export_json().expect("export should work"))
            .expect("export should parse");
    assert_eq!(exported.entries[0].source, Some(CandidateSource::Generated));
    drop(reopened);
    remove_database(&path);
}

#[test]
fn changed_default_selection_uses_stronger_effective_weight_and_round_trips() {
    let database_path = path("selection-weight");
    let store = LearningStore::open(&database_path).expect("store should open");
    let mut selected = event();
    selected
        .selection_signals
        .push(yivacy_types::LearningSelectionSignal {
            rank: 2,
            changed_default: true,
        });
    assert!(store.record(selected));
    store.flush().expect("strong selection should persist");
    assert_eq!(store.overlay().frequency("shu", "数"), 1);
    assert!((store.overlay().ranked_frequency("shu", "数") - 2.0).abs() < 1e-9);
    assert_eq!(
        store
            .overlay()
            .context_snapshot()
            .phrase_bonus_q16("shu", "数"),
        (3.0_f64.log2() * 4_096.0).round() as i32
    );
    let exported: UserDataExport =
        serde_json::from_slice(&store.export_json().expect("export should work"))
            .expect("export should parse");
    assert_eq!(exported.entries[0].frequency, Some(1));
    assert_eq!(exported.entries[0].effective_frequency, 2.0);
    drop(store);

    let reopened = LearningStore::open(&database_path).expect("database should reopen");
    assert!((reopened.overlay().ranked_frequency("shu", "数") - 2.0).abs() < 1e-9);
    drop(reopened);
    remove_database(&database_path);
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
    let learned_words = collect_learned_words(&snapshot);
    assert_eq!(learned_words.len(), 1);
    assert_eq!(learned_words[0].code, "jiayi");
    assert_eq!(learned_words[0].reading, ["jia", "yi"]);
    let bytes = store.export_json().expect("export should work");
    let exported: UserDataExport = serde_json::from_slice(&bytes).expect("export should parse");
    assert_eq!(exported.entries[0].code, "jiayi");
    assert_eq!(exported.entries[0].reading, ["jia", "yi"]);
    drop(store);

    let imported_path = path("learned-reading-import");
    let imported = LearningStore::open(&imported_path).expect("target should open");
    imported.import_json(&bytes).expect("export should import");
    assert_eq!(
        collect_learned_words(&imported.overlay().context_snapshot())[0].reading,
        ["jia", "yi"]
    );
    drop(imported);
    remove_database(&imported_path);

    let reopened = LearningStore::open(&database_path).expect("store should reopen");
    let snapshot = reopened.overlay().context_snapshot();
    let learned_words = collect_learned_words(&snapshot);
    assert_eq!(learned_words.len(), 1);
    assert_eq!(snapshot.phrase_bonus_q16("jiayi", "甲乙"), 4_096);
    assert_eq!(learned_words[0].text, "甲乙");
    assert_eq!(learned_words[0].reading, ["jia", "yi"]);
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
    let adapter = Arc::new(LearningStore::open(&path).expect("store should open"));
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
    assert_eq!(adapter.stats().pending, 1);
    let published_while_retrying = adapter
        .context_score_snapshot()
        .expect("accepted event should be published while persistence retries");
    assert!(published_while_retrying.phrase_bonus_q16("shu", "数") > 0);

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
    assert_eq!(
        adapter
            .dictionary_page(UserDictionaryLayer::Frequency, 0, 8)
            .unwrap_err()
            .code(),
        yivacy_types::ErrorCode::Io
    );
    assert_eq!(
        adapter
            .clear_dictionary(UserDictionaryClearScope::All)
            .unwrap_err()
            .code(),
        yivacy_types::ErrorCode::Io
    );

    connection
        .execute_batch("DROP TRIGGER temporarily_reject_learning;")
        .expect("temporary blocker should be removed");
    let deadline = Instant::now() + Duration::from_secs(5);
    while adapter.stats().pending != 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(adapter.stats().pending, 0);
    adapter
        .flush()
        .expect("flush should succeed after recovery");
    let stats = adapter.stats();
    assert_eq!(stats.accepted, 1);
    assert_eq!(stats.persisted, 1);
    assert_eq!(stats.pending, 0);
    assert!(adapter.is_available());
    let recovered = adapter
        .context_score_snapshot()
        .expect("recovered store should retain its published event");
    assert!(Arc::ptr_eq(&published_while_retrying, &recovered));
    drop(connection);
    drop(adapter);
    remove_database(&path);
}

#[test]
fn writer_recovers_multiple_failed_events_in_fifo_order() {
    let path = path("fifo-recovery");
    let adapter = Arc::new(LearningStore::open(&path).expect("store should open"));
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
    assert_eq!(adapter.stats().pending, texts.len() as u64);

    connection
        .execute_batch("DROP TRIGGER reject_learning;")
        .expect("write blocker should be removed");
    let deadline = Instant::now() + Duration::from_secs(5);
    while adapter.stats().pending != 0 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(adapter.stats().pending, 0);
    adapter
        .flush()
        .expect("flush should succeed after recovery");
    let stats = adapter.stats();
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
    let adapter = Arc::new(LearningStore::open(&path).expect("store should open"));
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
    let stats = adapter.stats();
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
    assert_eq!(adapter.stats().pending, 8_192);

    let started = Instant::now();
    drop(adapter);
    assert!(started.elapsed() < Duration::from_secs(2));
    drop(connection);
    remove_database(&path);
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
fn runtime_learning_sink_records_flushes_and_reports_stats() {
    let path = path("adapter");
    let adapter = Arc::new(LearningStore::open(&path).expect("store should open"));
    assert!(yivacy_types::LearningSink::record(
        adapter.as_ref(),
        event()
    ));
    adapter.flush().expect("adapter should flush");
    let stats = adapter.stats();
    assert_eq!(stats.accepted, 1);
    assert_eq!(stats.persisted, 1);
    assert_eq!(stats.pending, 0);
    drop(adapter);
    remove_database(&path);
}

#[test]
fn export_import_round_trip_replaces_rows_transactionally() {
    let source_path = path("export-source");
    let target_path = path("export-target");
    let source = LearningStore::open(&source_path).expect("source should open");
    let mut source_event = event_with_path(&[("jia", "甲"), ("yi", "乙")]);
    source_event.code = "jiayi".to_owned();
    source_event.text = "甲乙".repeat(128);
    source_event.permanent = true;
    let mut oversized = source_event.clone();
    oversized.text.push('丙');
    assert!(!source.record(oversized));
    assert!(source.record(source_event.clone()));
    source.flush().expect("source should flush");
    let bytes = source.export_json().expect("export should work");
    let exported: UserDataExport = serde_json::from_slice(&bytes).expect("export is JSON");
    assert_eq!(exported.entries.len(), 2);
    assert!(exported
        .entries
        .iter()
        .all(|entry| entry.text == source_event.text));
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
fn opening_a_database_excludes_oversized_rows_from_recall_and_export() {
    let database = path("oversized-stored-word");
    let text = "字".repeat(257);
    let connection = crate::storage::open_connection(&Default::default(), &database).unwrap();
    connection
        .execute(
            "INSERT INTO user_permanent_entry(code, text, reading_json) VALUES ('zi', ?1, '[\"zi\"]')",
            [&text],
        )
        .unwrap();
    drop(connection);

    let store = LearningStore::open(&database).unwrap();
    assert!(store.overlay().is_empty());
    let backup: UserDataExport = serde_json::from_slice(&store.export_json().unwrap()).unwrap();
    assert!(backup.entries.is_empty());
    let page = store
        .dictionary_page(UserDictionaryLayer::Permanent, 0, 8)
        .unwrap();
    assert_eq!(page.entries[0].text, text);
    drop(store);
    remove_database(&database);
}

#[test]
fn settings_dictionary_export_shape_imports_both_layers() {
    let database_path = path("settings-export-shape");
    let store = LearningStore::open(&database_path).expect("store should open");
    let exported = serde_json::json!({
        "event_sequence": 0,
        "entries": [
            {
                "layer": "permanent",
                "code": "jiayi",
                "text": "甲乙",
                "reading": [],
                "frequency": null,
                "effective_frequency": 0.0,
                "last_sequence": null,
                "source": null
            },
            {
                "layer": "frequency",
                "code": "shu",
                "text": "书",
                "reading": [],
                "frequency": 3,
                "effective_frequency": 3.0,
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
    let learned_words = collect_learned_words(&snapshot);
    assert_eq!(learned_words.len(), 1);
    assert_eq!(learned_words[0].text, "甲乙");
    assert_eq!(learned_words[0].reading, ["jia", "yi"]);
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
        for index in 0..=LearningParameters::DEFAULT.max_context_entries {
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
            LearningParameters::DEFAULT.max_context_entries as u64,
            8,
        )
        .expect("last permanent page should be queryable");
    assert_eq!(
        page.total_count,
        (LearningParameters::DEFAULT.max_context_entries + 1) as u64
    );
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
    assert_eq!(
        store
            .overlay()
            .context_snapshot()
            .phrase_preference
            .values()
            .map(|bucket| bucket.len())
            .sum::<usize>(),
        2
    );

    assert!(store.record(permanent.clone()));
    store
        .clear_dictionary(UserDictionaryClearScope::Permanent)
        .expect("permanent layer should clear");
    assert_eq!(store.overlay().frequency("shu", "数"), 1);
    assert_eq!(
        store
            .overlay()
            .context_snapshot()
            .phrase_preference
            .values()
            .map(|bucket| bucket.len())
            .sum::<usize>(),
        2
    );

    assert!(store.record(permanent));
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
    assert_eq!(
        store
            .overlay()
            .context_snapshot()
            .phrase_preference
            .values()
            .map(|bucket| bucket.len())
            .sum::<usize>(),
        1
    );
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
fn malformed_export_shapes_are_rejected_without_mutation() {
    let path = path("strict-export");
    let store = LearningStore::open(&path).expect("store should open");
    store.record(event());
    store.flush().expect("baseline event should persist");
    let unknown_field = r#"{
      "event_sequence": 1,
      "entries": [{"layer":"frequency","code":"ci","text":"词","reading":[],"frequency":3,"effective_frequency":3.0,"last_sequence":1,"source":"dictionary","unexpected":true}],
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
    assert_eq!(store.overlay().frequency("shu", "数"), 1);
    drop(store);
    remove_database(&path);
}

#[test]
fn recency_decay_uses_learning_event_order_and_reselection_does_not_revive_history() {
    let mut overlay = UserOverlay::default();
    overlay.increment(&event());
    overlay.increment(&event());
    let after_two_consecutive_observations =
        1.0 + 2.0_f64.powf(-1.0 / learning_half_life_events() as f64);
    assert!(
        (overlay.ranked_frequency("shu", "数") - after_two_consecutive_observations).abs() < 1e-12
    );
    overlay.event_sequence += learning_half_life_events();
    let decayed = overlay.ranked_frequency("shu", "数");
    assert!((decayed - after_two_consecutive_observations * 0.5).abs() < 1e-12);
    assert!(
        (decayed_effective_count(2.0, 42, 42 + learning_half_life_events()) - 1.0).abs() < 1e-12
    );

    let mut overlay = UserOverlay::default();
    overlay.increment(&event_with_path(&[("a", "甲"), ("b", "乙")]));
    overlay.increment(&event_with_path(&[("a", "甲"), ("b", "乙")]));
    overlay.event_sequence += learning_half_life_events() - 1;
    let mut selected_again = event_with_path(&[("a", "甲"), ("b", "乙")]);
    selected_again
        .selection_signals
        .push(yivacy_types::LearningSelectionSignal {
            rank: 2,
            changed_default: true,
        });
    overlay.increment(&selected_again);

    assert_eq!(overlay.frequency("shu", "数"), 3);
    let after_half_life_and_strong_reselection = after_two_consecutive_observations * 0.5 + 2.0;
    assert!(
        (overlay.ranked_frequency("shu", "数") - after_half_life_and_strong_reselection).abs()
            < 1e-12
    );
    let snapshot = overlay.context_snapshot();
    assert!((snapshot.unigram["甲"] - after_half_life_and_strong_reselection).abs() < 1e-12);
    assert!(
        (snapshot.outgoing["甲"].transitions["乙"] - after_half_life_and_strong_reselection).abs()
            < 1e-12
    );
    assert_eq!(overlay.event_sequence, 1 + 1 + learning_half_life_events());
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
    overlay: &UserOverlay,
    snapshot: &UserContextSnapshot,
    previous_word: &str,
    next_word: &str,
) -> i32 {
    if previous_word.is_empty() {
        return 0;
    }
    let mut bigrams = overlay
        .context_bigrams
        .iter()
        .filter(|((previous, _), _)| previous == previous_word)
        .peekable();
    if bigrams.peek().is_none() {
        return 0;
    }
    let decay = |count: &Counters| {
        crate::overlay::decayed_effective_count_with_parameters(
            &overlay.parameters,
            count.effective_frequency,
            count.last_sequence,
            overlay.event_sequence,
        )
    };
    let outgoing: f64 = bigrams.map(|(_, count)| decay(count)).sum();
    let vocabulary = snapshot.unigram.len().max(1) as f64;
    let transition = overlay
        .context_bigrams
        .get(&(previous_word.to_owned(), next_word.to_owned()))
        .map_or(0.0, decay);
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
    let mut overlay = UserOverlay {
        event_sequence: 10,
        ..UserOverlay::default()
    };
    overlay.context_bigrams.extend([
        (
            ("甲".to_owned(), "乙".to_owned()),
            Counters {
                frequency: 7,
                effective_frequency: 7.0,
                last_sequence: 10,
            },
        ),
        (
            ("甲".to_owned(), "丙".to_owned()),
            Counters {
                frequency: 3,
                effective_frequency: 3.0,
                last_sequence: 5,
            },
        ),
        (
            ("甲".to_owned(), "零".to_owned()),
            Counters {
                frequency: 0,
                effective_frequency: 0.0,
                last_sequence: 10,
            },
        ),
        (
            ("乙".to_owned(), "甲".to_owned()),
            Counters {
                frequency: 4,
                effective_frequency: 4.0,
                last_sequence: 8,
            },
        ),
    ]);
    overlay.context_unigrams.extend([
        (
            "甲".to_owned(),
            Counters {
                frequency: 6,
                effective_frequency: 6.0,
                last_sequence: 10,
            },
        ),
        (
            "已知".to_owned(),
            Counters {
                frequency: 3,
                effective_frequency: 3.0,
                last_sequence: 7,
            },
        ),
        (
            "零".to_owned(),
            Counters {
                frequency: 0,
                effective_frequency: 0.0,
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
            original_context_score_q16(&overlay, &snapshot, previous, next),
            "score mismatch for ({previous:?}, {next:?})"
        );
    }
    assert_eq!(
        snapshot.score_q16("甲", "完全未见"),
        snapshot.outgoing["甲"].missing_transition_and_unigram_score_q16
    );
}

#[test]
fn prefix_user_bound_covers_context_and_both_preference_sources() {
    let mut overlay = UserOverlay::default();
    let mut phrase = event_with_path(&[("zhong", "中"), ("guo", "国")]);
    phrase.code = "zhongguo".into();
    phrase.text = "中国".into();
    for _ in 0..24 {
        overlay.increment(&phrase);
    }
    overlay.increment(&event_with_path(&[("shu", "数"), ("zi", "字")]));
    let snapshot = overlay.context_snapshot();

    for history in [vec![], vec!["中".into()], vec!["陌生".into()]] {
        for prefix in ["zh", "gu", "sh", "x"] {
            for weight in [0, 20, 50] {
                let bound = snapshot
                    .prefix_user_score_upper_bound_q16(&history, prefix, weight)
                    .unwrap();
                for (code, text) in [
                    ("zhongguo", "中国"),
                    ("zhong", "中"),
                    ("guo", "国"),
                    ("shu", "数"),
                    ("x", "未见"),
                ] {
                    if code.starts_with(prefix) {
                        let context = snapshot
                            .score_context_q16(&history, text)
                            .saturating_mul(i32::from(weight))
                            / 100;
                        let preference = snapshot
                            .word_preference_q16(text)
                            .max(snapshot.phrase_bonus_q16(code, text));
                        assert!(context.saturating_add(preference) <= bound);
                    }
                }
            }
        }
    }
}

#[test]
fn context_snapshot_publication_reuses_and_replaces_after_learning_changes() {
    let path = path("context-cache");
    let store = LearningStore::open(&path).expect("store should open");
    let adapter = Arc::new(store);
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
    assert!(!first.has_ranking_data(), "retained Arc stays immutable");
    adapter.flush().expect("empty barrier should succeed");
    let after_empty_flush = adapter
        .context_score_snapshot()
        .expect("published context snapshot should remain available");
    assert!(Arc::ptr_eq(&learned, &after_empty_flush));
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
fn writer_publishes_queued_batches_before_following_flush() {
    let path = path("snapshot-batch-barrier");
    let adapter = Arc::new(LearningStore::open(&path).expect("store should open"));
    let mut expected_overlay = crate::overlay::UserOverlay::default();
    let queued_event_count = LearningParameters::DEFAULT.event_publication_batch * 2 + 7;
    for _ in 0..queued_event_count {
        let event = event();
        assert!(adapter.record(event.clone()));
        expected_overlay.increment(&event);
    }

    adapter
        .flush()
        .expect("flush follows and waits for queued batches");
    let published = adapter
        .context_score_snapshot()
        .expect("all queued batches should be published before flush returns");
    assert_eq!(
        published.phrase_bonus_q16("shu", "数"),
        preference_q16(expected_overlay.ranked_frequency("shu", "数"))
    );
    assert_eq!(adapter.stats().persisted, queued_event_count as u64);
    drop(adapter);
    remove_database(&path);
}

#[test]
fn current_schema_keeps_learning_data_across_reopen() {
    let database_path = path("current-schema");
    let store = LearningStore::open(&database_path).expect("current database should open");
    assert!(store.record(event()));
    store.flush().expect("current learning row should persist");
    assert_eq!(store.overlay().frequency("shu", "数"), 1);
    drop(store);

    let reopened =
        Arc::new(LearningStore::open(&database_path).expect("current database should reopen"));
    let startup_snapshot = reopened
        .context_score_snapshot()
        .expect("reopened store should publish its loaded snapshot before returning");
    assert!(startup_snapshot.phrase_bonus_q16("shu", "数") > 0);
    assert!(startup_snapshot.learned_word_index().is_empty());
    drop(reopened);
    remove_database(&database_path);
}

#[test]
fn published_snapshot_uses_loaded_sequence_and_management_ack_publishes_changes() {
    let database_path = path("published-sequence-management");
    drop(LearningStore::open(&database_path).expect("database should be initialized"));
    let connection = rusqlite::Connection::open(&database_path).expect("fixture should open");
    connection
        .execute_batch(&format!(
            "UPDATE learning_state SET event_sequence = {} WHERE singleton = 1;\
             INSERT INTO user_entry(code, text, frequency, effective_frequency, last_sequence, source, reading_json) VALUES ('shu', '数', 1, 1.0, 0, 1, '[]');",
            learning_half_life_events() - 1
        ))
        .expect("sequence fixture should be seeded");
    drop(connection);

    let adapter =
        Arc::new(LearningStore::open(&database_path).expect("seeded database should open"));
    let loaded = adapter
        .context_score_snapshot()
        .expect("loaded snapshot should be present at startup");
    let first_decay = decayed_effective_count(1.0, 0, learning_half_life_events() - 1);
    assert_eq!(
        loaded.phrase_bonus_q16("shu", "数"),
        preference_q16(first_decay)
    );
    assert!(!loaded.is_permanent_phrase("shu", "数"));

    assert!(adapter.record(event()));
    adapter
        .flush()
        .expect("event should persist before barrier returns");
    let after_event = adapter
        .context_score_snapshot()
        .expect("event snapshot should be published");
    let after_one_event = decayed_effective_count(1.0, 0, learning_half_life_events()) + 1.0;
    assert_eq!(
        after_event.phrase_bonus_q16("shu", "数"),
        preference_q16(after_one_event)
    );
    assert!(!Arc::ptr_eq(&loaded, &after_event));
    assert_eq!(
        loaded.phrase_bonus_q16("shu", "数"),
        preference_q16(first_decay),
        "retained startup snapshot stays unchanged"
    );

    let permanent_export = UserDataExport {
        event_sequence: 0,
        entries: vec![crate::data::UserDataEntry {
            layer: UserDictionaryLayer::Permanent,
            code: "other".to_owned(),
            text: "词".to_owned(),
            reading: Vec::new(),
            frequency: None,
            effective_frequency: 0.0,
            last_sequence: None,
            source: None,
        }],
        context_unigrams: Vec::new(),
        context_bigrams: Vec::new(),
    };
    adapter
        .import_json(&serde_json::to_vec(&permanent_export).expect("export should serialize"))
        .expect("import should acknowledge after replacement publication");
    let after_import = adapter
        .context_score_snapshot()
        .expect("import should publish before returning");
    assert!(after_import.is_permanent_phrase("other", "词"));
    assert!(!after_import.is_permanent_phrase("shu", "数"));

    adapter
        .delete_dictionary_entry(
            UserDictionaryLayer::Permanent,
            "other".to_owned(),
            "词".to_owned(),
        )
        .expect("delete should acknowledge after publication");
    let after_delete = adapter
        .context_score_snapshot()
        .expect("delete should publish before returning");
    assert!(!after_delete.is_permanent_phrase("other", "词"));
    assert!(after_import.is_permanent_phrase("other", "词"));

    adapter
        .clear_dictionary(UserDictionaryClearScope::All)
        .expect("clear should acknowledge after publication");
    let after_clear = adapter
        .context_score_snapshot()
        .expect("clear should publish before returning");
    assert!(after_clear.learned_word_index().is_empty());
    drop(adapter);
    remove_database(&database_path);
}

#[test]
fn current_effective_counts_reselection_persists_across_restart() {
    let database_path = path("current-effective-reselection");
    {
        let store = LearningStore::open(&database_path).expect("current schema should be created");
        drop(store);
        let connection = rusqlite::Connection::open(&database_path).expect("fixture should open");
        connection
            .execute_batch(
                "UPDATE learning_state SET event_sequence = 1442 WHERE singleton = 1;\
                 INSERT INTO user_entry(code, text, frequency, effective_frequency, last_sequence, source, reading_json) VALUES ('shu', '数', 2, 1.0, 1442, 1, '[]');\
                 INSERT INTO user_permanent_entry(code, text, reading_json) VALUES ('shu', '数', '[]');\
                 INSERT INTO user_context_unigram(word, frequency, effective_frequency, last_sequence) VALUES ('甲', 2, 1.0, 1442);\
                 INSERT INTO user_context_bigram(previous_word, next_word, frequency, effective_frequency, last_sequence) VALUES ('甲', '乙', 2, 1.0, 1442);",
            )
            .expect("current schema fixture should be seeded");
    }

    let store = LearningStore::open(&database_path).expect("current database should open");
    assert_eq!(store.overlay().frequency("shu", "数"), 2);
    assert!((store.overlay().ranked_frequency("shu", "数") - 1.0).abs() < 1e-9);
    let snapshot = store.overlay().context_snapshot();
    assert!(snapshot.learned_word_index().is_empty());
    assert!(snapshot.is_permanent_phrase("shu", "数"));
    assert!((snapshot.unigram["甲"] - 1.0).abs() < 1e-9);
    assert!((snapshot.outgoing["甲"].transitions["乙"] - 1.0).abs() < 1e-9);
    let decay = 2.0_f64.powf(-1.0 / learning_half_life_events() as f64);
    let expected_after_reselection = decay + 1.0;
    let mut reselection = event_with_path(&[("a", "甲"), ("b", "乙")]);
    reselection.code = "shu".to_owned();
    assert!(store.record(reselection));
    store.flush().expect("reselection should persist");
    let updated = store.overlay();
    assert_eq!(updated.frequency("shu", "数"), 3);
    assert!((updated.ranked_frequency("shu", "数") - expected_after_reselection).abs() < 1e-12);
    let updated_snapshot = updated.context_snapshot();
    assert!((updated_snapshot.unigram["甲"] - expected_after_reselection).abs() < 1e-12);
    assert!(
        (updated_snapshot.outgoing["甲"].transitions["乙"] - expected_after_reselection).abs()
            < 1e-12
    );
    let exported: UserDataExport =
        serde_json::from_slice(&store.export_json().expect("updated export should work"))
            .expect("updated export should parse");
    let entry = exported
        .entries
        .iter()
        .find(|entry| entry.layer == UserDictionaryLayer::Frequency)
        .expect("frequency row should remain exported");
    assert_eq!(entry.frequency, Some(3));
    assert!((entry.effective_frequency - expected_after_reselection).abs() < 1e-12);
    let exported_unigram = exported
        .context_unigrams
        .iter()
        .find(|entry| entry.word == "甲")
        .expect("seeded unigram should remain exported");
    assert!((exported_unigram.effective_frequency - expected_after_reselection).abs() < 1e-12);
    let exported_bigram = exported
        .context_bigrams
        .iter()
        .find(|entry| entry.previous_word == "甲" && entry.next_word == "乙")
        .expect("seeded bigram should remain exported");
    assert!((exported_bigram.effective_frequency - expected_after_reselection).abs() < 1e-12);
    drop(store);

    let reopened = LearningStore::open(&database_path).expect("current database should reopen");
    let reopened_overlay = reopened.overlay();
    assert_eq!(reopened_overlay.frequency("shu", "数"), 3);
    assert!(
        (reopened_overlay.ranked_frequency("shu", "数") - expected_after_reselection).abs() < 1e-12
    );
    let reopened_snapshot = reopened_overlay.context_snapshot();
    assert!((reopened_snapshot.unigram["甲"] - expected_after_reselection).abs() < 1e-12);
    assert!(
        (reopened_snapshot.outgoing["甲"].transitions["乙"] - expected_after_reselection).abs()
            < 1e-12
    );
    drop(reopened);
    remove_database(&database_path);
}

#[test]
fn overlay_context_snapshot_preserves_captured_ranking_state() {
    let mut overlay = UserOverlay::default();
    overlay.increment(&event_with_path(&[("jia", "甲"), ("yi", "乙")]));
    let snapshot = overlay.context_score_snapshot();
    let history = ["甲".to_owned()];
    let score = snapshot.score_context_q16(&history, "乙");
    assert!(snapshot.has_ranking_data());
    assert!(score > 0);

    overlay.clear();
    assert!(!overlay.context_score_snapshot().has_ranking_data());
    assert!(snapshot.has_ranking_data());
    assert_eq!(snapshot.score_context_q16(&history, "乙"), score);
}

#[test]
fn custom_learning_policy_agrees_in_memory_after_reopen_and_import() {
    let path = path("configured-learning");
    let parameters = yivacy_rules::LearningParameters {
        count_limit: 3,
        half_life_events: 2.0,
        default_selection_weight: 0.25,
        max_pending_events: 8,
        event_publication_batch: 2,
        ..Default::default()
    };
    let store = LearningStore::open_with_parameters(&path, parameters).unwrap();
    for _ in 0..6 {
        assert!(store.record(event()));
        store.flush().unwrap();
    }
    // A path event exercises the context layers, which the plain event skips.
    for _ in 0..3 {
        assert!(store.record(event_with_path(&[("shu", "数"), ("ru", "入")])));
        store.flush().unwrap();
    }
    let unigrams = store.overlay().to_context_unigrams();
    let bigrams = store.overlay().to_context_bigrams();
    assert_eq!(unigrams.len(), 2, "one row per token");
    assert_eq!(bigrams.len(), 1, "one row per transition");
    assert!(
        unigrams.iter().all(|row| row.frequency == 3),
        "each token should count once per event: {unigrams:?}"
    );
    assert_eq!(bigrams[0].frequency, 3, "the transition counts per event");
    let overlay = store.overlay();
    assert_eq!(overlay.frequency("shu", "数"), 3);
    let effective = overlay.ranked_frequency("shu", "数");
    let exported = store.export_json().unwrap();
    drop(store);
    let reopened = LearningStore::open_with_parameters(&path, parameters).unwrap();
    assert_eq!(reopened.overlay().frequency("shu", "数"), 3);
    assert_eq!(reopened.overlay().ranked_frequency("shu", "数"), effective);
    assert_eq!(reopened.overlay().to_context_unigrams(), unigrams);
    assert_eq!(reopened.overlay().to_context_bigrams(), bigrams);
    reopened.clear().unwrap();
    reopened.import_json(&exported).unwrap();
    assert_eq!(reopened.overlay().ranked_frequency("shu", "数"), effective);
    assert_eq!(reopened.overlay().to_context_unigrams(), unigrams);
    assert_eq!(reopened.overlay().to_context_bigrams(), bigrams);
    drop(reopened);
    remove_database(&path);
}

#[test]
fn reducing_count_limit_applies_to_loaded_snapshot_and_exports() {
    let database = path("lower-count-limit");
    let store = LearningStore::open(&database).unwrap();
    for _ in 0..5 {
        assert!(store.record(event()));
        store.flush().unwrap();
    }
    drop(store);
    let parameters = yivacy_rules::LearningParameters {
        count_limit: 1,
        ..Default::default()
    };
    let store = LearningStore::open_with_parameters(&database, parameters).unwrap();
    assert_eq!(store.overlay().frequency("shu", "数"), 1);
    assert_eq!(store.overlay().ranked_frequency("shu", "数"), 1.0);
    let export = store.export_json().unwrap();
    store.import_json(&export).unwrap();
    assert!(store.record(event()));
    store.flush().unwrap();
    assert_eq!(store.overlay().ranked_frequency("shu", "数"), 1.0);
    drop(store);
    remove_database(&database);
}
