use super::{LearningEvent, LearningSinkAdapter, LearningStore, UserDataExport};
use std::sync::atomic::{AtomicU64, Ordering};
use yivacy_types::{CandidateSource, CommitResult};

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
    }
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
    let mut other = event();
    other.profile_id = "alt".to_owned();
    store.record(event());
    store.record(other);
    store.clear_profile("pinyin").expect("profile should clear");
    assert_eq!(store.overlay().frequency("pinyin", "shu", "数"), 0);
    assert_eq!(store.overlay().frequency("alt", "shu", "数"), 1);
    drop(store);
    let _ = std::fs::remove_file(&path);
    let _ = std::fs::remove_file(path.with_extension("db-wal"));
    let _ = std::fs::remove_file(path.with_extension("db-shm"));
}

#[test]
fn runtime_sink_adapter_forwards_commit_events_to_store() {
    let path = path("adapter");
    let adapter =
        LearningSinkAdapter::new(LearningStore::open(&path).expect("store should open"));
    assert!(yivacy_types::LearningSink::record(
        adapter.as_ref(),
        yivacy_types::LearningEvent {
            profile_id: "pinyin".to_owned(),
            code: "shu".to_owned(),
            text: "数".to_owned(),
            source: CandidateSource::Dictionary,
            timestamp_bucket: 1,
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
    source.record(event());
    source.flush().expect("source should flush");
    let bytes = source.export_json().expect("export should work");
    let exported: UserDataExport = serde_json::from_slice(&bytes).expect("export is JSON");
    assert_eq!(exported.format_version, super::USER_DATA_FORMAT_VERSION);
    assert_eq!(exported.entries.len(), 1);

    let mut target = LearningStore::open(&target_path).expect("target should open");
    let mut other = event();
    other.profile_id = "alt".to_owned();
    target.record(other);
    target
        .import_json(&bytes)
        .expect("import should replace rows");
    assert_eq!(target.overlay().frequency("pinyin", "shu", "数"), 1);
    assert_eq!(target.overlay().frequency("alt", "shu", "数"), 0);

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
}

#[test]
fn rank_bonus_is_non_blocking_and_uses_decayed_overlay() {
    let path = path("rank-bonus");
    let adapter =
        LearningSinkAdapter::new(LearningStore::open(&path).expect("store should open"));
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
