use super::{LearningEvent, LearningSinkAdapter, LearningStore, UserDataExport};
use std::sync::atomic::{AtomicU64, Ordering};
use yivacy_types::{CandidateSource, CommitResult, ContextScoreSnapshot, LearningToken};

fn path(label: &str) -> std::path::PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    std::env::temp_dir().join(format!(
        "yivacy-user-{label}-{}-{}.db",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

fn event() -> LearningEvent {
    LearningEvent {
        profile_id: "pinyin".to_owned(),
        code: "shu".to_owned(),
        text: "数".to_owned(),
        source: CandidateSource::Dictionary,
        timestamp_bucket: 42,
        token_path: Vec::new(),
    }
}

fn event_with_path(tokens: &[(&str, &str)], timestamp_bucket: i64) -> LearningEvent {
    let mut event = event();
    event.timestamp_bucket = timestamp_bucket;
    event.token_path = tokens
        .iter()
        .map(|(code, text)| LearningToken {
            code: (*code).to_owned(),
            text: (*text).to_owned(),
        })
        .collect();
    event
}

#[test]
fn only_explicit_commit_events_are_recorded_and_reloaded() {
    let path = path("reload");
    let mut store = LearningStore::open(&path).expect("store should open");
    assert!(store.overlay().is_empty());
    store.record(event());
    store.flush().expect("writer should flush");
    assert_eq!(store.overlay().frequency("pinyin", "shu", "数"), 1);
    drop(store);
    let store = LearningStore::open(&path).expect("store should reopen");
    assert_eq!(store.overlay().frequency("pinyin", "shu", "数"), 1);
    drop(store);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("db-wal"));
    let _ = std::fs::remove_file(path.with_extension("db-shm"));
}

#[test]
fn queue_full_is_non_blocking_and_keeps_overlay_delta() {
    let path = path("full");
    let mut store = LearningStore::open_with_capacity(&path, 1).expect("store should open");
    assert!(store.record(event()));
    let accepted = store.record(event());
    assert!(!accepted);
    assert_eq!(store.overlay().frequency("pinyin", "shu", "数"), 2);
    assert_eq!(store.stats().dropped, 1);
    let exported: super::UserDataExport =
        serde_json::from_slice(&store.export_json().expect("overlay export should work"))
            .expect("export should be valid JSON");
    assert_eq!(exported.entries[0].frequency, 2);
    drop(store);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("db-wal"));
    let _ = std::fs::remove_file(path.with_extension("db-shm"));
}

#[test]
fn commit_conversion_copies_only_committed_text() {
    let commit = CommitResult {
        text: "输入".to_owned(),
        source: CandidateSource::Dictionary,
        candidate_id: 7,
    };
    let event = LearningEvent::from_commit("pinyin", "shuru", &commit, 10);
    assert_eq!(event.text, "输入");
    assert_eq!(event.code, "shuru");
}

#[test]
fn clear_profile_keeps_other_profile_data() {
    let path = path("clear");
    let mut store = LearningStore::open(&path).expect("store should open");
    let local = event_with_path(&[("a", "甲"), ("b", "乙")], 42);
    let mut other = event_with_path(&[("c", "丙"), ("d", "丁")], 42);
    other.profile_id = "alt".to_owned();
    store.record(local);
    store.record(other);
    store.clear_profile("pinyin").expect("profile should clear");
    assert_eq!(store.overlay().frequency("pinyin", "shu", "数"), 0);
    assert_eq!(store.overlay().frequency("alt", "shu", "数"), 1);
    assert!(store
        .overlay()
        .context_unigrams
        .keys()
        .all(|(profile, _)| profile == "alt"));
    assert!(store
        .overlay()
        .context_bigrams
        .keys()
        .all(|(profile, _, _)| profile == "alt"));
    drop(store);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("db-wal"));
    let _ = std::fs::remove_file(path.with_extension("db-shm"));
}

#[test]
fn runtime_sink_adapter_forwards_commit_events_to_store() {
    let path = path("adapter");
    let adapter = LearningSinkAdapter::new(LearningStore::open(&path).expect("store should open"));
    assert!(yivacy_types::LearningSink::record(
        adapter.as_ref(),
        yivacy_types::LearningEvent {
            profile_id: "pinyin".to_owned(),
            code: "shu".to_owned(),
            text: "数".to_owned(),
            source: CandidateSource::Dictionary,
            timestamp_bucket: 1,
            token_path: Vec::new(),
        }
    ));
    adapter.flush().expect("adapter should flush");
    assert_eq!(adapter.stats().expect("stats should work").accepted, 1);
    drop(adapter);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("db-wal"));
    let _ = std::fs::remove_file(path.with_extension("db-shm"));
}

#[test]
fn export_import_round_trip_is_versioned_and_replaces_rows_transactionally() {
    let source_path = path("export-source");
    let target_path = path("export-target");
    let mut source = LearningStore::open(&source_path).expect("source should open");
    source.record(event_with_path(&[("jia", "甲"), ("yi", "乙")], 42));
    source.flush().expect("source should flush");
    let bytes = source.export_json().expect("export should work");
    let exported: UserDataExport = serde_json::from_slice(&bytes).expect("export is JSON");
    assert_eq!(exported.format_version, super::USER_DATA_FORMAT_VERSION);
    assert_eq!(exported.entries.len(), 1);
    assert_eq!(exported.context_unigrams.len(), 2);
    assert_eq!(exported.context_bigrams.len(), 1);

    let mut target = LearningStore::open(&target_path).expect("target should open");
    let mut other = event();
    other.profile_id = "alt".to_owned();
    target.record(other);
    target
        .import_json(&bytes)
        .expect("import should replace rows");
    assert_eq!(target.overlay().frequency("pinyin", "shu", "数"), 1);
    assert_eq!(target.overlay().frequency("alt", "shu", "数"), 0);
    assert!(
        target
            .overlay()
            .context_snapshot("pinyin", 42)
            .score_q16("甲", "乙")
            > 0
    );

    drop(source);
    drop(target);
    for file in [source_path, target_path] {
        let _ = std::fs::remove_file(&file);
        let _ = std::fs::remove_file(file.with_extension("db-wal"));
        let _ = std::fs::remove_file(file.with_extension("db-shm"));
    }
}

#[test]
fn invalid_import_is_rejected_without_mutating_existing_overlay() {
    let path = path("invalid-import");
    let mut store = LearningStore::open(&path).expect("store should open");
    store.record(event());
    let invalid = serde_json::to_vec(&UserDataExport {
        format_version: super::USER_DATA_FORMAT_VERSION,
        schema_version: 999,
        entries: Vec::new(),
        context_unigrams: Vec::new(),
        context_bigrams: Vec::new(),
    })
    .expect("invalid fixture should serialize");
    assert_eq!(
        store.import_json(&invalid).err().map(|error| error.code()),
        Some(yivacy_types::ErrorCode::UnsupportedPack)
    );
    assert_eq!(store.overlay().frequency("pinyin", "shu", "数"), 1);
    drop(store);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("db-wal"));
    let _ = std::fs::remove_file(path.with_extension("db-shm"));
}

#[test]
fn decay_uses_timestamp_buckets_and_half_life() {
    let mut overlay = super::UserOverlay::default();
    overlay.increment(&event());
    overlay.increment(&event());
    assert_eq!(
        overlay.decayed_frequency("pinyin", "shu", "数", 42, 10),
        2.0
    );
    let decayed = overlay.decayed_frequency("pinyin", "shu", "数", 52, 10);
    assert!((decayed - 1.0).abs() < 1e-9);
    assert!((super::decayed_count(2, 42, 1_482) - 1.0).abs() < 1e-9);
}

#[test]
fn contextual_counts_use_add_one_smoothing_and_profile_scoping() {
    let mut overlay = super::UserOverlay::default();
    overlay.increment(&event_with_path(&[("a", "甲"), ("b", "乙")], 42));
    overlay.increment(&event_with_path(&[("a", "甲"), ("b", "乙")], 42));
    overlay.increment(&event_with_path(&[("c", "丙"), ("b", "乙")], 42));
    overlay.increment(&event_with_path(&[("d", "丁")], 42));

    let snapshot = overlay.context_snapshot("pinyin", 42);
    assert!(snapshot.score_q16("甲", "乙") > 0);
    assert!(snapshot.score_q16("甲", "未见词") > 0);
    assert!(snapshot.score_q16("甲", "丙") < 0);
    assert_eq!(
        overlay.context_snapshot("other", 42).score_q16("甲", "乙"),
        0
    );
    assert_eq!(
        overlay.context_snapshot("pinyin", 42).score_q16("", "乙"),
        0
    );
}

#[test]
fn v1_database_migrates_to_v2_without_losing_frequency_rows() {
    let path = path("v1-migration");
    {
        let connection = rusqlite::Connection::open(&path).expect("database should open");
        connection
            .execute_batch(
                "CREATE TABLE schema_meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);\
                 INSERT INTO schema_meta(key, value) VALUES ('schema_version', 1);\
                 CREATE TABLE user_entry (\
                   profile_id TEXT NOT NULL, code TEXT NOT NULL, text TEXT NOT NULL,\
                   frequency INTEGER NOT NULL, last_used INTEGER NOT NULL, source INTEGER NOT NULL,\
                   PRIMARY KEY(profile_id, code, text)\
                 );\
                 INSERT INTO user_entry VALUES ('pinyin', 'shu', '数', 7, 42, 1);",
            )
            .expect("v1 fixture should be created");
    }
    let store = LearningStore::open(&path).expect("v1 database should migrate");
    assert_eq!(store.overlay().frequency("pinyin", "shu", "数"), 7);
    assert!(store.overlay().context_unigrams.is_empty());
    drop(store);
    let connection = rusqlite::Connection::open(&path).expect("database should remain openable");
    let version: i32 = connection
        .query_row(
            "SELECT value FROM schema_meta WHERE key = 'schema_version'",
            [],
            |row| row.get(0),
        )
        .expect("schema version should be queryable");
    assert_eq!(version, 2);
    drop(connection);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("db-wal"));
    let _ = std::fs::remove_file(path.with_extension("db-shm"));
}

#[test]
fn v1_user_export_import_keeps_word_rows_and_starts_without_context() {
    let path = path("v1-import");
    let mut store = LearningStore::open(&path).expect("store should open");
    let v1 = r#"{
      "format_version": 1,
      "schema_version": 1,
      "entries": [{
        "profile_id": "pinyin",
        "code": "shu",
        "text": "数",
        "frequency": 3,
        "last_used": 42,
        "source": "dictionary"
      }]
    }"#
    .as_bytes();
    store.import_json(v1).expect("v1 export should import");
    assert_eq!(store.overlay().frequency("pinyin", "shu", "数"), 3);
    assert!(store.overlay().context_unigrams.is_empty());
    assert!(store.overlay().context_bigrams.is_empty());
    let current: UserDataExport =
        serde_json::from_slice(&store.export_json().expect("v2 export should work"))
            .expect("v2 export should deserialize");
    assert_eq!(current.format_version, 2);
    assert!(current.context_unigrams.is_empty());
    assert!(current.context_bigrams.is_empty());
    drop(store);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("db-wal"));
    let _ = std::fs::remove_file(path.with_extension("db-shm"));
}

#[test]
fn rank_bonus_is_non_blocking_and_uses_decayed_overlay() {
    let path = path("rank-bonus");
    let adapter = LearningSinkAdapter::new(LearningStore::open(&path).expect("store should open"));
    assert_eq!(
        yivacy_types::LearningSink::rank_bonus_q16(adapter.as_ref(), "pinyin", "shu", "数", 42,),
        0
    );
    assert!(yivacy_types::LearningSink::record(
        adapter.as_ref(),
        yivacy_types::LearningEvent {
            profile_id: "pinyin".to_owned(),
            code: "shu".to_owned(),
            text: "数".to_owned(),
            source: CandidateSource::Dictionary,
            timestamp_bucket: 42,
            token_path: Vec::new(),
        }
    ));
    assert_eq!(
        yivacy_types::LearningSink::rank_bonus_q16(adapter.as_ref(), "pinyin", "shu", "数", 42,),
        4_096
    );
    drop(adapter);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("db-wal"));
    let _ = std::fs::remove_file(path.with_extension("db-shm"));
}

#[cfg(feature = "recovery-tests")]
#[test]
fn recovery_rejects_an_unsupported_schema_version() {
    let path = path("schema-recovery");
    {
        let connection = rusqlite::Connection::open(&path).expect("db should open");
        connection
            .execute_batch(
                "CREATE TABLE schema_meta (key TEXT PRIMARY KEY, value INTEGER NOT NULL);\
                 INSERT INTO schema_meta(key, value) VALUES ('schema_version', 99);",
            )
            .expect("schema fixture should write");
    }
    assert_eq!(
        LearningStore::open(&path).err().map(|error| error.code()),
        Some(yivacy_types::ErrorCode::UnsupportedPack)
    );
    let _ = std::fs::remove_file(&path);
}

#[cfg(feature = "recovery-tests")]
#[test]
fn recovery_reports_database_lock_on_flush() {
    let path = path("database-lock");
    let mut store = LearningStore::open(&path).expect("store should open");
    let connection = rusqlite::Connection::open(&path).expect("lock connection should open");
    connection
        .execute_batch("BEGIN EXCLUSIVE")
        .expect("exclusive lock should start");
    assert!(store.record(event()));
    assert_eq!(
        store.flush().err().map(|error| error.code()),
        Some(yivacy_types::ErrorCode::Io)
    );
    let _ = connection.execute_batch("ROLLBACK");
    drop(connection);
    drop(store);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("db-wal"));
    let _ = std::fs::remove_file(path.with_extension("db-shm"));
}
