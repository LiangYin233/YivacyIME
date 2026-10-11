use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::*;
use yivacy_dict::{DictionaryEntry, MemoryDictionary};
use yivacy_ipc::engine::{
    AttachRequest, EngineAction, HelloRequest, InputRequest, KeyStrokeView, SessionView,
    ENGINE_PROTOCOL_VERSION,
};

/// A private directory per call, so parallel tests never share a data root.
fn temp_root(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let path = std::env::temp_dir().join(format!(
        "yivacy-core-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&path);
    path
}

fn fixture_dictionary() -> MemoryDictionary {
    MemoryDictionary::new([
        DictionaryEntry::new("书", "shu", 100),
        DictionaryEntry::new("树", "shu", 80),
    ])
}

fn write_pack(path: &std::path::Path) -> &std::path::Path {
    std::fs::create_dir_all(path.parent().expect("a pack path has a parent"))
        .expect("the pack directory should exist");
    yivacy_pack::write_atomic(path, &fixture_dictionary()).expect("fixture pack should write");
    path
}

fn update(response: EngineResponse) -> SessionView {
    match response {
        EngineResponse::Update(update) => update.view,
        other => panic!("expected an update, got {other:?}"),
    }
}

#[test]
fn default_options_open_the_builtin_dictionary() {
    let mut backend = Backend::open(BackendOptions {
        data_dir: Some(temp_root("builtin")),
        ..BackendOptions::default()
    })
    .expect("the built-in dictionary always loads with a fresh data root");

    assert_eq!(backend.profile_id(), "pinyin");
    assert_eq!(backend.pack_id(), None);
    assert_eq!(backend.config_generation(), 0);
    assert_eq!(
        backend.dictionary_size(),
        built_in_entries().entries().count()
    );
    assert_eq!(backend.session_count(), 0);

    let status = backend.status();
    assert_eq!(status.profile_id, "pinyin");
    assert_eq!(status.pack_id, None);
    assert_eq!(status.engine_build, env!("CARGO_PKG_VERSION"));
    assert_eq!(status.protocol_version, ENGINE_PROTOCOL_VERSION);
    assert_eq!(status.dictionary_size, backend.dictionary_size());
    assert_eq!(status.session_count, 0);
    let reported = match backend.handle(1, EngineRequest::Status) {
        EngineResponse::Status(response) => response.status,
        other => panic!("expected status, got {other:?}"),
    };
    assert_eq!(reported.started_ms, status.started_ms);
    assert_eq!(reported.dictionary_size, status.dictionary_size);
    assert_eq!(reported.protocol_version, status.protocol_version);
}

#[test]
fn a_named_pack_replaces_the_builtin_entries_and_serves_input() {
    let root = temp_root("pack");
    let pack_path = root.join("named.yvp");
    let pack = write_pack(&pack_path);
    let mut backend = Backend::open(BackendOptions {
        pack: Some(pack.to_path_buf()),
        data_dir: Some(root),
        config_generation: 7,
        ..BackendOptions::default()
    })
    .expect("a verified pack loads");

    assert_eq!(backend.pack_id(), Some("named"));
    assert_eq!(backend.config_generation(), 7);
    assert_eq!(backend.dictionary_size(), 2);

    assert!(matches!(
        backend.handle(
            1,
            EngineRequest::Hello(HelloRequest {
                protocol_version: ENGINE_PROTOCOL_VERSION,
                client_id: "client-1".to_owned(),
                client_build: "test".to_owned(),
            })
        ),
        EngineResponse::Hello(_)
    ));
    let attached = update(backend.handle(
        1,
        EngineRequest::Attach(AttachRequest {
            context_id: "context-1".to_owned(),
            profile_id: "pinyin".to_owned(),
        }),
    ));
    assert!(!attached.composing);
    let mut view = attached;
    for (revision, key) in ['s', 'h', 'u'].into_iter().enumerate() {
        view = update(backend.handle(
            1,
            EngineRequest::Input(InputRequest {
                context_id: "context-1".to_owned(),
                revision: revision as u64,
                action: EngineAction::Key(KeyStrokeView::text(key)),
            }),
        ));
    }
    assert_eq!(view.preedit_utf16, "shu".encode_utf16().collect::<Vec<_>>());
    assert!(
        view.candidates
            .first()
            .is_some_and(|candidate| candidate.text == "书"),
        "the pack entry ranks first: {view:?}"
    );
    assert_eq!(backend.session_count(), 1);
}

#[test]
fn a_missing_pack_reports_the_dictionary_error() {
    let root = temp_root("missing-pack");
    match Backend::open(BackendOptions {
        pack: Some(root.join("absent.yvp")),
        data_dir: Some(root),
        ..BackendOptions::default()
    }) {
        Err(failure) => assert!(
            matches!(failure, BackendError::Dictionary(_)),
            "{failure:?}"
        ),
        Ok(_) => panic!("an absent pack cannot load"),
    }
}

#[test]
fn an_unknown_dictionary_id_reports_the_dictionary_error() {
    match Backend::open(BackendOptions {
        data_dir: Some(temp_root("missing-dict")),
        dictionary_ids: vec!["not-installed".to_owned()],
        ..BackendOptions::default()
    }) {
        Err(failure) => assert!(
            matches!(failure, BackendError::Dictionary(_)),
            "{failure:?}"
        ),
        Ok(_) => panic!("an uninstalled dictionary id cannot load"),
    }
}
