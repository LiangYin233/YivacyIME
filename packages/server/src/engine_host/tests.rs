//! Flat test suite for the engine host.
//!
//! One file covers the host modules — backend composition, session ownership,
//! and the projection onto the wire contract. They exercise the same fixtures,
//! so the helpers live here once instead of in three per-module test folders.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use yivacy_engine::{
    built_in_entries, Action, Candidate, CandidateSource, ConfigInputMode, ConfigKeyMapping,
    ConfigKeyMappingTrigger, ConfigKeyOutput, ConfigKeyPattern, DictionaryEntry, EmojiTable,
    Engine, ErrorCode, ExtensionConfig, ExtensionResources, KeyStroke, LearningEvent,
    LearningStore, LearningToken, MemoryDictionary, ModeCandidate, ModeProvider, ModeRegistry,
    Modifiers, OpenCcProfile, Snapshot, SnapshotStatus, YivacyError, MAX_COMMIT_UTF16,
    MAX_PREEDIT_UTF16,
};
use yivacy_host::{default_runtime_config, DataRoot, RuntimeConfig as StoredConfig};
use yivacy_ipc::engine::{
    error_code, AttachRequest, EditAction, EditRequest, EngineAction, EngineRequest,
    EngineResponse, ErrorResponse, HelloRequest, InputMode, InputRequest, KeyContext,
    KeyDecisionResponse, KeyDisposition, KeyEventPhase, KeyModifiers, KeyRouteRequest,
    KeyStrokeView, SessionView, UserDataExportRequest, UserDictionaryClearRequest,
    UserDictionaryClearScope, UserDictionaryDeleteRequest, UserDictionaryLayer,
    UserDictionaryPageRequest,
};

use super::backend::{Backend, BackendError, BackendOptions, LearningDrain};
use super::host::EngineHost;
use super::view::session_view;

// ---------------------------------------------------------------------------
// Backend composition
// ---------------------------------------------------------------------------

/// A private directory per call, so parallel tests never share a data root.
fn temp_root(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let path = std::env::temp_dir().join(format!(
        "yivacy-engine-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&path);
    path
}

fn test_parameters() -> yivacy_engine::EngineParameters {
    let mut parameters = yivacy_engine::EngineParameters::default();
    parameters.learning.enabled = false;
    parameters
}

fn fixture_dictionary() -> MemoryDictionary {
    MemoryDictionary::new([
        DictionaryEntry::from_syllables("书", ["shu"], 100),
        DictionaryEntry::from_syllables("树", ["shu"], 80),
    ])
}

fn default_engine_key_mappings() -> Vec<ConfigKeyMapping> {
    default_runtime_config().unwrap().key_mappings
}

fn write_pack(path: &std::path::Path) -> &std::path::Path {
    std::fs::create_dir_all(path.parent().expect("a pack path has a parent"))
        .expect("the pack directory should exist");
    std::fs::write(path, yivacy_dict::pack::encode(&fixture_dictionary()))
        .expect("fixture pack should write");
    path
}

fn write_pack_with_entries(
    path: &std::path::Path,
    entries: impl IntoIterator<Item = DictionaryEntry>,
) {
    std::fs::create_dir_all(path.parent().expect("a pack path has a parent"))
        .expect("the pack directory should exist");
    let dictionary = MemoryDictionary::new(entries);
    std::fs::write(path, yivacy_dict::pack::encode(&dictionary))
        .expect("fixture pack should write");
}

struct AcceptanceModeProvider;

impl ModeProvider for AcceptanceModeProvider {
    fn query(
        &self,
        query: &str,
        cancelled: &AtomicBool,
    ) -> Result<Vec<ModeCandidate>, YivacyError> {
        if cancelled.load(Ordering::Acquire) {
            return Ok(Vec::new());
        }
        Ok(vec![ModeCandidate {
            text: format!("provider:{query}"),
            annotation: Some("test".to_owned()),
        }])
    }
}

fn acceptance_extension_resources(emoji_json: &str) -> Arc<ExtensionResources> {
    let emoji = EmojiTable::from_json(emoji_json, None).unwrap();
    let mut modes = ModeRegistry::new();
    modes
        .register("time", Arc::new(AcceptanceModeProvider))
        .unwrap();
    Arc::new(ExtensionResources::new(emoji, modes))
}

fn write_correction_pack(path: &std::path::Path) -> &std::path::Path {
    std::fs::create_dir_all(path.parent().expect("a pack path has a parent"))
        .expect("the pack directory should exist");
    let dictionary = MemoryDictionary::new([DictionaryEntry::from_syllables("是", ["shi"], 100)]);
    std::fs::write(path, yivacy_dict::pack::encode(&dictionary))
        .expect("correction fixture pack should write");
    path
}

fn write_octagram_fixture(root: &DataRoot, model_id: &str) {
    let path = root
        .octagram_model(model_id)
        .expect("model id should be valid");
    std::fs::create_dir_all(path.parent().expect("model path has a parent"))
        .expect("model directory should exist");
    let mut bytes = vec![0u8; 52];
    const FORMAT: &[u8] = b"Rime::Grammar/1.0";
    bytes[..FORMAT.len()].copy_from_slice(FORMAT);
    bytes[36..40].copy_from_slice(&2u32.to_le_bytes());
    bytes[40..44].copy_from_slice(&4i32.to_le_bytes());
    bytes[48..52].copy_from_slice(&1u32.to_le_bytes());
    std::fs::write(path, bytes).expect("Octagram fixture should be written");
}

fn update(response: EngineResponse) -> SessionView {
    match response {
        EngineResponse::Update(update) => update.view,
        other => panic!("expected an update, got {other:?}"),
    }
}

#[test]
fn default_options_open_the_builtin_dictionary() {
    let mut backend = Backend::open(BackendOptions::new(temp_root("builtin")))
        .expect("the built-in dictionary always loads with a fresh data root");

    assert_eq!(backend.config_generation(), 0);

    let status = backend.status();
    assert_eq!(status.pack_id, None);
    assert_eq!(status.engine_version, yivacy_engine::VERSION);
    assert_eq!(status.engine_commit, env!("YIVACY_ENGINE_COMMIT"));
    assert_eq!(status.dictionary_size, built_in_entries().entries().count());
    assert_eq!(status.session_count, 0);
    assert!(status.clients.is_empty());
    backend.handle(1, hello());
    let reported = match backend.handle(1, EngineRequest::Status) {
        EngineResponse::Status(response) => response.status,
        other => panic!("expected status, got {other:?}"),
    };
    assert_eq!(reported.started_ms, status.started_ms);
    assert_eq!(reported.dictionary_size, status.dictionary_size);
    assert_eq!(reported.engine_version, status.engine_version);
    assert_eq!(reported.engine_commit, status.engine_commit);
}

#[test]
fn default_pack_is_loaded_and_survives_settings_apply() {
    let root = temp_root("default-pack");
    let pack_path = root.join("yivacyime.yvp");
    write_pack(&pack_path);
    let mut backend = Backend::open(BackendOptions {
        default_pack: Some(pack_path),
        ..BackendOptions::new(root.clone())
    })
    .expect("the packaged default dictionary should load");

    assert_eq!(backend.status().pack_id.as_deref(), Some("yivacyime"));
    assert_eq!(backend.status().dictionary_size, 2);
    backend.handle(1, hello());
    assert_eq!(
        backend.handle(1, EngineRequest::Apply(runtime_config(&[]))),
        EngineResponse::Applied { generation: 1 }
    );
    assert_eq!(backend.status().pack_id.as_deref(), Some("yivacyime"));
    assert_eq!(backend.status().dictionary_size, 2);

    drop(backend);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn default_pack_can_be_disabled_persisted_and_reenabled() {
    let root_path = temp_root("default-pack-toggle");
    let pack_path = root_path.join("yivacyime.yvp");
    write_pack(&pack_path);
    let root = DataRoot::from_path(&root_path).unwrap();
    let mut backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        default_pack: Some(pack_path.clone()),
        default_dictionary_enabled: false,
        ..BackendOptions::new(root_path.clone())
    })
    .expect("the engine should run with an empty dictionary");

    assert_eq!(backend.status().pack_id, None);
    assert_eq!(backend.status().dictionary_size, 0);
    backend.handle(1, hello());
    let mut disabled = runtime_config(&[]);
    disabled.default_dictionary_enabled = false;
    assert_eq!(
        backend.handle(1, EngineRequest::Apply(disabled)),
        EngineResponse::Applied { generation: 1 }
    );
    assert!(
        !root
            .read_runtime_config()
            .unwrap()
            .unwrap()
            .default_dictionary_enabled
    );
    drop(backend);

    let stored = root.read_runtime_config().unwrap().unwrap();
    let mut reopened = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        default_pack: Some(pack_path),
        default_dictionary_enabled: stored.default_dictionary_enabled,
        config_generation: stored.generation,
        ..BackendOptions::new(root_path.clone())
    })
    .expect("the disabled state should survive engine restart");
    assert_eq!(reopened.status().dictionary_size, 0);
    reopened.handle(1, hello());
    let mut enabled = runtime_config(&[]);
    enabled.default_dictionary_enabled = true;
    assert_eq!(
        reopened.handle(1, EngineRequest::Apply(enabled)),
        EngineResponse::Applied { generation: 2 }
    );
    assert_eq!(reopened.status().pack_id.as_deref(), Some("yivacyime"));
    assert_eq!(reopened.status().dictionary_size, 2);

    drop(reopened);
    let _ = std::fs::remove_dir_all(root_path);
}

#[test]
fn installed_dictionary_loads_when_default_dictionary_is_disabled() {
    let root_path = temp_root("custom-with-default-disabled");
    let root = DataRoot::from_path(&root_path).unwrap();
    let default_pack = root_path.join("yivacyime.yvp");
    write_pack(&default_pack);
    let custom_pack = root.dictionary_pack("custom").unwrap();
    write_pack_with_entries(
        &custom_pack,
        [DictionaryEntry::from_syllables("额外", ["e"], 10)],
    );

    let backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        default_pack: Some(default_pack),
        default_dictionary_enabled: false,
        dictionary_ids: vec!["custom".to_owned()],
        ..BackendOptions::new(root_path.clone())
    })
    .expect("an installed dictionary should load without the product default");

    assert_eq!(backend.status().pack_id, None);
    assert_eq!(backend.status().dictionary_size, 1);
    drop(backend);
    let _ = std::fs::remove_dir_all(root_path);
}

#[test]
fn unavailable_learning_storage_keeps_input_live_and_apply_retries_open() {
    let path = temp_root("learning-recovery");
    std::fs::create_dir_all(&path).expect("data root should be created");
    let database_path = path.join("user.db");
    std::fs::create_dir(&database_path).expect("database path should be unusable");
    let mut backend = Backend::open(BackendOptions::new(path.clone()))
        .expect("learning storage failure must not stop the engine");
    assert!(!backend.status().learning_available);

    backend.handle(1, hello());
    assert!(matches!(
        backend.handle(1, attach()),
        EngineResponse::Update(_)
    ));
    assert!(matches!(
        backend.handle(1, input(EngineAction::Key(KeyStrokeView::text('s')))),
        EngineResponse::Update(_)
    ));

    std::fs::remove_dir(&database_path).expect("database path should be released");
    let mut config = runtime_config(&[]);
    config.learning_enabled = true;
    assert_eq!(
        backend.handle(1, EngineRequest::Apply(config)),
        EngineResponse::Applied { generation: 1 }
    );
    assert!(backend.status().learning_available);

    drop(backend);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn user_dictionary_ipc_manages_both_layers_when_learning_is_disabled() {
    let path = temp_root("user-dictionary-ipc");
    let root = DataRoot::from_path(&path).expect("data root should be valid");
    root.ensure_layout().expect("data layout should exist");
    let store = LearningStore::open(root.user_db()).expect("user dictionary should open");
    let event = LearningEvent {
        code: "nihao".to_owned(),
        text: "你好".to_owned(),
        source: CandidateSource::Dictionary,
        token_path: vec![
            LearningToken {
                code: "ni".to_owned(),
                text: "你".to_owned(),
                reading: vec!["ni".to_owned()],
            },
            LearningToken {
                code: "hao".to_owned(),
                text: "好".to_owned(),
                reading: vec!["hao".to_owned()],
            },
        ],
        selection_signals: Vec::new(),
        permanent: false,
    };
    assert!(store.record(event.clone()));
    let mut permanent_event = event;
    permanent_event.permanent = true;
    assert!(store.record(permanent_event));
    store.flush().expect("both test rows should persist");
    drop(store);

    let mut backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        default_dictionary_enabled: false,
        ..BackendOptions::new(path.clone())
    })
    .expect("backend should open with learning disabled");
    backend.handle(1, hello());
    assert!(!backend.status().learning_available);

    let frequency_page = match backend.handle(
        1,
        EngineRequest::UserDictionaryPage(UserDictionaryPageRequest {
            layer: UserDictionaryLayer::Frequency,
            offset: 0,
            page_size: 8,
        }),
    ) {
        EngineResponse::UserDictionaryPage(page) => page,
        other => panic!("expected frequency page, got {other:?}"),
    };
    assert_eq!(frequency_page.total_count, 1);
    assert_eq!(frequency_page.entries[0].frequency, Some(2));

    let permanent_page = match backend.handle(
        1,
        EngineRequest::UserDictionaryPage(UserDictionaryPageRequest {
            layer: UserDictionaryLayer::Permanent,
            offset: 0,
            page_size: 8,
        }),
    ) {
        EngineResponse::UserDictionaryPage(page) => page,
        other => panic!("expected permanent page, got {other:?}"),
    };
    assert_eq!(permanent_page.total_count, 1);
    assert_eq!(permanent_page.entries[0].frequency, None);

    assert!(matches!(
        backend.handle(1, attach()),
        EngineResponse::Update(_)
    ));
    let mut view = None;
    for key in "nihao".chars() {
        view = Some(update(
            backend.handle(1, input(EngineAction::Key(KeyStrokeView::text(key)))),
        ));
    }
    assert!(view
        .unwrap()
        .candidates
        .iter()
        .all(|candidate| candidate.text != "你好"));
    assert!(matches!(
        backend.handle(1, input(EngineAction::Commit)),
        EngineResponse::Update(_)
    ));
    let frequency_page = match backend.handle(
        1,
        EngineRequest::UserDictionaryPage(UserDictionaryPageRequest {
            layer: UserDictionaryLayer::Frequency,
            offset: 0,
            page_size: 8,
        }),
    ) {
        EngineResponse::UserDictionaryPage(page) => page,
        other => panic!("expected frequency page after disabled commit, got {other:?}"),
    };
    assert_eq!(frequency_page.total_count, 1);
    assert_eq!(frequency_page.entries[0].frequency, Some(2));

    assert_eq!(
        backend.handle(
            1,
            EngineRequest::UserDictionaryDelete(UserDictionaryDeleteRequest {
                layer: UserDictionaryLayer::Permanent,
                code: "nihao".to_owned(),
                text: "你好".to_owned(),
            }),
        ),
        EngineResponse::Ack
    );
    let permanent_page = match backend.handle(
        1,
        EngineRequest::UserDictionaryPage(UserDictionaryPageRequest {
            layer: UserDictionaryLayer::Permanent,
            offset: 0,
            page_size: 8,
        }),
    ) {
        EngineResponse::UserDictionaryPage(page) => page,
        other => panic!("expected permanent page after deletion, got {other:?}"),
    };
    assert_eq!(permanent_page.total_count, 0);

    assert_eq!(
        backend.handle(
            1,
            EngineRequest::UserDictionaryClear(UserDictionaryClearRequest {
                scope: UserDictionaryClearScope::All,
            }),
        ),
        EngineResponse::Ack
    );
    let frequency_page = match backend.handle(
        1,
        EngineRequest::UserDictionaryPage(UserDictionaryPageRequest {
            layer: UserDictionaryLayer::Frequency,
            offset: 0,
            page_size: 8,
        }),
    ) {
        EngineResponse::UserDictionaryPage(page) => page,
        other => panic!("expected empty frequency page, got {other:?}"),
    };
    assert_eq!(frequency_page.total_count, 0);
    drop(backend);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn user_data_export_writes_complete_large_snapshot_and_reports_failures() {
    let path = temp_root("user-data-export");
    let root = DataRoot::from_path(&path).expect("data root should be valid");
    root.ensure_layout().expect("data layout should exist");
    let store = LearningStore::open(root.user_db()).expect("user data should open");
    let event = LearningEvent {
        code: "nihao".to_owned(),
        text: "你好".to_owned(),
        source: CandidateSource::Fallback,
        token_path: vec![
            LearningToken {
                code: "ni".to_owned(),
                text: "你".to_owned(),
                reading: vec!["ni".to_owned()],
            },
            LearningToken {
                code: "hao".to_owned(),
                text: "好".to_owned(),
                reading: vec!["hao".to_owned()],
            },
        ],
        selection_signals: Vec::new(),
        permanent: false,
    };
    assert!(store.record(event.clone()));
    for index in 0..220 {
        let mut large_event = event.clone();
        large_event.text = format!("{}-{index}", "语".repeat(180));
        assert!(store.record(large_event));
    }
    store.flush().expect("large fixture should persist");
    let expected_export = store.export_json().expect("complete export should work");
    assert!(expected_export.len() > 64 * 1024);
    drop(store);

    let mut backend =
        Backend::open(BackendOptions::new(path.clone())).expect("backend should open for export");
    assert_eq!(
        backend.handle(
            1,
            EngineRequest::UserDataExport(UserDataExportRequest {
                path: path.join("backup.json").to_string_lossy().into_owned(),
            }),
        ),
        EngineResponse::Error(ErrorResponse {
            code: error_code::HELLO_REQUIRED,
        })
    );
    backend.handle(1, hello());

    let export_path = path.join("backup.json");
    std::fs::write(&export_path, b"previous backup").unwrap();
    assert_eq!(
        backend.handle(
            1,
            EngineRequest::UserDataExport(UserDataExportRequest {
                path: export_path.to_string_lossy().into_owned(),
            }),
        ),
        EngineResponse::Ack
    );
    assert_eq!(
        std::fs::read(&export_path).expect("export file should be complete"),
        expected_export
    );
    std::fs::write(path.join("blocked-parent"), b"keep").unwrap();
    assert!(matches!(
        backend.handle(
            1,
            EngineRequest::UserDataExport(UserDataExportRequest {
                path: path
                    .join("blocked-parent")
                    .join("backup.json")
                    .to_string_lossy()
                    .into_owned(),
            }),
        ),
        EngineResponse::Error(ErrorResponse {
            code: error_code::INTERNAL
        })
    ));

    drop(backend);
    let _ = std::fs::remove_dir_all(path);
}

#[test]
fn backend_loads_the_configured_octagram_model_and_preserves_it_on_pipe_apply() {
    let path = temp_root("octagram");
    let root = DataRoot::from_path(&path).unwrap();
    root.ensure_layout().unwrap();
    write_octagram_fixture(&root, "import-1");
    let mut parameters = test_parameters();
    parameters.ranking.user_context_weight_percent = 42;
    parameters.ranking.boundary_penalty_units = 12;
    let mut backend = Backend::open(BackendOptions {
        parameters: parameters.into(),
        octagram_model_id: Some("import-1".to_owned()),
        ..BackendOptions::new(path)
    })
    .expect("the selected model should load through the engine facade");

    backend.handle(1, hello());
    assert_eq!(
        backend.handle(1, EngineRequest::Apply(runtime_config(&[]))),
        EngineResponse::Applied { generation: 1 }
    );
    assert_eq!(
        root.read_runtime_config()
            .unwrap()
            .unwrap()
            .octagram_model_id
            .as_deref(),
        Some("import-1"),
        "the unchanged Named Pipe apply shape must preserve the loaded Octagram selection"
    );
    assert_eq!(
        root.read_engine_parameters()
            .unwrap()
            .unwrap()
            .ranking
            .user_context_weight_percent,
        42
    );
    assert_eq!(
        root.read_engine_parameters()
            .unwrap()
            .unwrap()
            .ranking
            .boundary_penalty_units,
        12
    );
}

#[test]
fn a_named_pack_replaces_the_builtin_entries_and_serves_input() {
    let root = temp_root("pack");
    let pack_path = root.join("named.yvp");
    let pack = write_pack(&pack_path);
    let mut backend = Backend::open(BackendOptions {
        pack: Some(pack.to_path_buf()),
        default_pack: Some(root.join("disabled-default.yvp")),
        default_dictionary_enabled: false,
        config_generation: 7,
        ..BackendOptions::new(root)
    })
    .expect("a verified pack loads");

    assert_eq!(backend.config_generation(), 7);
    let status = backend.status();
    assert_eq!(status.pack_id.as_deref(), Some("named"));
    assert_eq!(status.dictionary_size, 2);

    assert!(matches!(
        backend.handle(
            1,
            EngineRequest::Hello(HelloRequest {
                client_id: "client-1".to_owned(),
            })
        ),
        EngineResponse::Hello(_)
    ));
    let attached = update(backend.handle(1, EngineRequest::Attach(AttachRequest {})));
    assert!(!attached.composing);
    let mut view = attached;
    for key in ['s', 'h', 'u'] {
        view = update(backend.handle(
            1,
            EngineRequest::Input(InputRequest {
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
    assert_eq!(backend.status().session_count, 1);
}

#[test]
fn a_missing_pack_reports_the_dictionary_error() {
    let root = temp_root("missing-pack");
    match Backend::open(BackendOptions {
        pack: Some(root.join("absent.yvp")),
        ..BackendOptions::new(root)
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
        dictionary_ids: vec!["not-installed".to_owned()],
        ..BackendOptions::new(temp_root("missing-dict"))
    }) {
        Err(failure) => assert!(
            matches!(failure, BackendError::Dictionary(_)),
            "{failure:?}"
        ),
        Ok(_) => panic!("an uninstalled dictionary id cannot load"),
    }
}

#[test]
fn shutdown_reports_the_sessions_it_released_and_drains_learning() {
    let root = temp_root("shutdown");
    let pack_path = root.join("named.yvp");
    write_pack(&pack_path);
    let mut backend = Backend::open(BackendOptions {
        pack: Some(pack_path),
        ..BackendOptions::new(root)
    })
    .expect("a verified pack loads");
    backend.handle(1, hello());
    update(backend.handle(1, attach()));
    assert_eq!(backend.status().session_count, 1);

    let teardown = backend.shutdown();
    assert_eq!(teardown.sessions_closed, 1);
    assert!(
        !matches!(teardown.learning, LearningDrain::Failed(_)),
        "a healthy store must drain cleanly: {:?}",
        teardown.learning
    );
}

#[test]
fn the_facade_publishes_the_data_and_pack_surface_a_front_end_needs() {
    let root_path = temp_root("facade");
    let root = DataRoot::from_path(&root_path).expect("a path is a data root");
    root.ensure_layout().expect("a fresh data root lays out");

    let path = root_path.join("facade.yvp");
    std::fs::write(&path, yivacy_dict::pack::encode(&fixture_dictionary()))
        .expect("the curated pack should be written");
    let loaded =
        yivacy_engine::load_dictionary_pack(&path).expect("the engine facade loads the pack");
    assert_eq!(loaded.candidate_count(), 2);
    let engine = Engine::with_dictionary(loaded);
    let mut session = engine.new_session().unwrap();
    drop(engine);
    session
        .handle(Action::InsertText("shu".to_owned()))
        .unwrap();
    assert!(session
        .snapshot()
        .candidates
        .iter()
        .any(|row| row.text == "书"));
    drop(session);
    std::fs::remove_dir_all(root_path).unwrap();
}

#[test]
fn default_and_installed_packs_merge_duplicate_entries() {
    let root_path = temp_root("merged-packs");
    let default_pack = root_path.join("yivacyime.yvp");
    write_pack(&default_pack);
    let root = DataRoot::from_path(&root_path).unwrap();
    let custom_pack = root.dictionary_pack("custom").unwrap();
    write_pack_with_entries(
        &custom_pack,
        [
            DictionaryEntry::from_syllables("书", ["shu"], 120),
            DictionaryEntry::from_syllables("额外", ["e"], 10),
        ],
    );

    let backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        default_pack: Some(default_pack),
        dictionary_ids: vec!["custom".to_owned()],
        ..BackendOptions::new(root_path.clone())
    })
    .expect("both packs should load");

    assert_eq!(backend.status().dictionary_size, 3);
    drop(backend);
    let _ = std::fs::remove_dir_all(root_path);
}

#[test]
fn unsupported_version_inputs_fail_for_explicit_and_installed_dictionary_paths() {
    let root_path = temp_root("unsupported-version-inputs");
    let root = DataRoot::from_path(&root_path).unwrap();
    root.ensure_layout().unwrap();
    let path = root.dictionary_pack("import-1").unwrap();
    let mut bytes = yivacy_dict::pack::encode(&fixture_dictionary());
    bytes[4..6].copy_from_slice(&2u16.to_le_bytes());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &bytes).unwrap();

    let explicit = BackendOptions {
        parameters: test_parameters().into(),
        pack: Some(path.clone()),
        ..BackendOptions::new(root_path.clone())
    };
    let installed = BackendOptions {
        parameters: test_parameters().into(),
        dictionary_ids: vec!["import-1".to_owned()],
        default_dictionary_enabled: false,
        ..BackendOptions::new(root_path.clone())
    };
    for options in [explicit, installed] {
        assert!(matches!(
            Backend::open(options),
            Err(BackendError::Dictionary(code)) if code == ErrorCode::UnsupportedPack.as_u32()
        ));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
    }
    std::fs::remove_dir_all(root_path).unwrap();
}

// ---------------------------------------------------------------------------
// Session host
// ---------------------------------------------------------------------------

fn host() -> EngineHost {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("书", ["shu"], 100),
        DictionaryEntry::from_syllables("树", ["shu"], 80),
    ]);
    EngineHost::new(Engine::with_dictionary(dictionary), None, "abcdef0")
        .with_key_mappings(default_engine_key_mappings())
}

fn hello() -> EngineRequest {
    EngineRequest::Hello(HelloRequest {
        client_id: "client-1".to_owned(),
    })
}

fn attach() -> EngineRequest {
    EngineRequest::Attach(AttachRequest {})
}

fn input(action: EngineAction) -> EngineRequest {
    EngineRequest::Input(InputRequest { action })
}

fn edit(action: EditAction) -> EngineRequest {
    EngineRequest::Edit(EditRequest { action })
}

fn refresh() -> EngineRequest {
    EngineRequest::RefreshCandidates { refresh_id: 1 }
}

fn code_of(response: EngineResponse) -> u32 {
    match response {
        EngineResponse::Error(ErrorResponse { code }) => code,
        other => panic!("expected an error, got {other:?}"),
    }
}

#[test]
fn hello_registers_the_client_and_reports_identity() {
    let mut host = host();
    match host.handle(1, hello()) {
        EngineResponse::Hello(hello) => assert!(hello.started_ms > 0),
        other => panic!("expected hello, got {other:?}"),
    }
    let status = host.status();
    assert_eq!(status.clients.len(), 1);
    assert_eq!(status.clients[0].client_id, "client-1");
    assert_eq!(status.engine_version, yivacy_engine::VERSION);
    assert_eq!(status.engine_commit, "abcdef0");
    assert!(status.dictionary_size > 0);
}

#[test]
fn edit_retains_disabled_candidates_until_current_input_refreshes() {
    let mut host = host();
    host.handle(1, hello());
    let attached = update(host.handle(1, attach()));
    assert!(attached.candidates_selectable);
    let first = update(host.handle(1, edit(EditAction::Key(KeyStrokeView::text('s')))));
    assert_eq!(first.preedit_utf16, vec![u16::from(b's')]);
    assert!(!first.candidates_selectable);

    let ranked = update(host.handle(1, input(EngineAction::Key(KeyStrokeView::text('h')))));
    assert!(ranked.candidates_selectable);
    let stale_rows = update(host.handle(1, edit(EditAction::Key(KeyStrokeView::text('u')))));
    assert_eq!(
        stale_rows.preedit_utf16,
        "shu".encode_utf16().collect::<Vec<_>>()
    );
    assert!(!ranked.candidates.is_empty());
    assert_eq!(
        stale_rows.candidate_update,
        yivacy_ipc::engine::CandidateUpdateKind::Keep
    );
    assert!(stale_rows.candidates.is_empty());
    assert!(!stale_rows.candidates_selectable);
    assert_eq!(
        code_of(host.handle(1, input(EngineAction::Commit))),
        error_code::CANDIDATE_OUT_OF_RANGE
    );

    let fresh = update(host.handle(1, refresh()));
    assert!(fresh.candidates_selectable);
    assert_eq!(
        fresh.preedit_utf16,
        "shu".encode_utf16().collect::<Vec<_>>()
    );
    assert_eq!(fresh.candidates[0].text, "书");
}

#[test]
fn cancelled_refresh_returns_the_existing_view_as_nonselectable() {
    let mut host = host();
    host.handle(1, hello());
    host.handle(1, attach());
    for ch in ['s', 'h', 'u'] {
        host.handle(1, input(EngineAction::Key(KeyStrokeView::text(ch))));
    }
    let stale = update(host.handle(1, edit(EditAction::Key(KeyStrokeView::text('a')))));
    assert!(!stale.candidates_selectable);
    let cancellation = Arc::new(AtomicBool::new(true));

    let cancelled = update(host.handle_with_refresh_cancellation(
        1,
        EngineRequest::RefreshCandidates { refresh_id: 2 },
        Some(cancellation),
    ));

    assert_eq!(
        cancelled.preedit_utf16,
        "shua".encode_utf16().collect::<Vec<_>>()
    );
    assert_eq!(cancelled.candidates, stale.candidates);
    assert!(!cancelled.candidates_selectable);
}

#[test]
fn attach_then_input_updates_the_current_session() {
    let mut host = host();
    host.handle(1, hello());
    let attached = update(host.handle(1, attach()));
    assert!(!attached.composing);
    assert_eq!(host.session_count(), 1);

    for ch in ['s', 'h', 'u'] {
        let update = update(host.handle(1, input(EngineAction::Key(KeyStrokeView::text(ch)))));
        assert!(update.composing);
    }
    let view = update(host.handle(1, input(EngineAction::Commit)));
    assert!(view.end_composition);
    assert_eq!(
        view.commit_utf16,
        Some("书".encode_utf16().collect::<Vec<_>>())
    );
}

#[test]
fn session_ownership_and_missing_composition_are_reported() {
    let mut host = host();
    host.handle(1, hello());
    host.handle(1, attach());
    host.handle(3, hello());

    assert_eq!(
        code_of(host.handle(3, input(EngineAction::Commit))),
        error_code::NO_ACTIVE_SESSION
    );
    assert_eq!(
        code_of(host.handle(1, input(EngineAction::Commit))),
        error_code::NO_COMPOSITION
    );
    assert_eq!(host.handle(1, EngineRequest::Detach), EngineResponse::Ack);
    assert_eq!(
        code_of(host.handle(1, input(EngineAction::Commit))),
        error_code::NO_ACTIVE_SESSION
    );
}

#[test]
fn reattaching_resets_the_single_active_session() {
    let mut host = host();
    host.handle(1, hello());
    host.handle(1, attach());
    for ch in ['s', 'h', 'u'] {
        let _ = update(host.handle(1, input(EngineAction::Key(KeyStrokeView::text(ch)))));
    }
    let reattached = update(host.handle(1, attach()));
    assert!(!reattached.composing);
    assert_eq!(host.session_count(), 1);
}

#[test]
fn candidate_id_commit_targets_a_candidate_in_the_list() {
    let mut host = host();
    host.handle(1, hello());
    host.handle(1, attach());
    for ch in ['s', 'h', 'u'] {
        let _ = update(host.handle(1, input(EngineAction::Key(KeyStrokeView::text(ch)))));
    }
    let cancelled = update(host.handle(1, input(EngineAction::Cancel)));
    assert!(!cancelled.composing);

    let mut candidates = Vec::new();
    for ch in ['s', 'h', 'u'] {
        let view = update(host.handle(1, input(EngineAction::Key(KeyStrokeView::text(ch)))));
        candidates = view.candidates;
    }
    // The window resolves the highlighted row to a candidate id, and the
    // bridge forwards that id; the engine accepts any candidate in the list.
    let candidate_id = candidates.first().expect("candidate list").id;
    let committed = update(host.handle(1, input(EngineAction::CommitCandidateId { candidate_id })));
    assert!(committed.end_composition);
    assert_eq!(
        code_of(host.handle(
            1,
            input(EngineAction::CommitCandidateId {
                candidate_id: 9_999
            })
        )),
        error_code::CANDIDATE_OUT_OF_RANGE
    );
}

#[test]
fn backend_text_limits_match_ipc_and_bound_full_candidate_commits() {
    assert_eq!(MAX_PREEDIT_UTF16, yivacy_ipc::engine::MAX_PREEDIT_UTF16);
    assert_eq!(MAX_COMMIT_UTF16, yivacy_ipc::engine::MAX_COMMIT_UTF16);

    let root = temp_root("backend-max-commit");
    let pack_path = root.join("dictionary.yvp");
    let text = "a".repeat(MAX_COMMIT_UTF16);
    write_pack_with_entries(
        &pack_path,
        [DictionaryEntry::from_syllables(text.clone(), ["ni"], 100)],
    );
    let mapping = ConfigKeyMapping {
        key: ConfigKeyPattern {
            when_composing: Some(true),
            virtual_key: 0x7c,
            scan_code: None,
            extended: None,
            unicode: None,
            modifiers: yivacy_engine::ConfigKeyModifiers(0),
            input_mode: Some(ConfigInputMode::Chinese),
        },
        trigger: ConfigKeyMappingTrigger::Down,
        output: ConfigKeyOutput::CommitTextAfterComposition {
            text: "😀".repeat(256),
        },
    };
    let mut backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        default_pack: Some(pack_path),
        key_mappings: vec![mapping],
        ..BackendOptions::new(root.clone())
    })
    .expect("the maximum-sized candidate pack should load");
    backend.handle(1, hello());
    backend.handle(1, attach());
    for character in ['n', 'i'] {
        let _ = update(backend.handle(1, input(EngineAction::Key(KeyStrokeView::text(character)))));
    }
    let candidates = update(backend.handle(1, refresh())).candidates;
    let candidate_id = candidates
        .iter()
        .find(|candidate| candidate.text == text)
        .expect("the full-span maximum-sized candidate should be available")
        .id;

    assert_eq!(
        code_of(backend.handle(1, routed_key(0x7c, None, KeyModifiers(0), None),)),
        error_code::RESOURCE_LIMIT
    );

    let response = backend.handle(1, input(EngineAction::CommitCandidateId { candidate_id }));
    let payload = yivacy_ipc::engine::encode_engine_response(&response)
        .expect("the maximum-sized commit should satisfy the wire contract");
    let decoded = yivacy_ipc::engine::decode_engine_response(&payload)
        .expect("the maximum-sized commit should round-trip through IPC");
    let view = update(decoded);
    assert_eq!(view.commit_utf16.as_ref().unwrap().len(), MAX_COMMIT_UTF16);
    assert!(view.validate().is_ok());
    drop(backend);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn partial_candidate_id_keeps_the_composition_open_until_the_suffix_is_selected() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::from_syllables("我们", ["wo", "men"], 100),
        DictionaryEntry::from_syllables("我", ["wo"], 90),
        DictionaryEntry::from_syllables("你", ["ni"], 80),
        DictionaryEntry::from_syllables("我们你", ["wo", "men", "ni"], 1_000),
    ]);
    let mut host = EngineHost::new(Engine::with_dictionary(dictionary), None, "abcdef0");
    host.handle(1, hello());
    host.handle(1, attach());

    let mut keys = "womenni".chars();
    let first = keys.next().expect("the test code is non-empty");
    let mut view = update(host.handle(1, input(EngineAction::Key(KeyStrokeView::text(first)))));
    for ch in keys {
        view = update(host.handle(1, input(EngineAction::Key(KeyStrokeView::text(ch)))));
    }
    let word_id = view
        .candidates
        .iter()
        .find(|candidate| candidate.text == "我们")
        .expect("the full input should include a leading word choice")
        .id;

    let partial = update(host.handle(
        1,
        input(EngineAction::CommitCandidateId {
            candidate_id: word_id,
        }),
    ));
    assert!(partial.composing);
    assert!(!partial.end_composition);
    assert_eq!(partial.commit_utf16, None);
    assert_eq!(
        partial.preedit_utf16,
        "我们ni".encode_utf16().collect::<Vec<_>>()
    );

    assert!(!partial.candidates_selectable);
    let partial = update(host.handle(1, EngineRequest::RefreshCandidates { refresh_id: 1 }));
    let sentence_id = partial
        .candidates
        .iter()
        .find(|candidate| candidate.text == "你")
        .expect("the suffix should be offered as a full-span candidate")
        .id;
    let completed = update(host.handle(
        1,
        input(EngineAction::CommitCandidateId {
            candidate_id: sentence_id,
        }),
    ));
    assert!(!completed.composing);
    assert!(completed.end_composition);
    assert_eq!(
        completed.commit_utf16,
        Some("我们你".encode_utf16().collect())
    );
}

#[test]
fn backend_partial_selection_respects_preedit_budget_and_recovers_after_overflow() {
    let root = temp_root("backend-partial-preedit-limit");
    let pack_path = root.join("dictionary.yvp");
    write_pack_with_entries(
        &pack_path,
        [
            DictionaryEntry::from_syllables("x".repeat(256), ["ni"], 1_000),
            DictionaryEntry::from_syllables("y".repeat(253), ["ni"], 900),
            DictionaryEntry::from_syllables("好", ["hao"], 100),
        ],
    );
    let mut backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        default_pack: Some(pack_path),
        ..BackendOptions::new(root.clone())
    })
    .expect("the preedit boundary fixture should load");
    backend.handle(1, hello());
    backend.handle(1, attach());
    let mut view = None;
    for character in "nihao".chars() {
        view = Some(update(backend.handle(
            1,
            input(EngineAction::Key(KeyStrokeView::text(character))),
        )));
    }
    let mut view = view.unwrap();
    assert!(!view
        .candidates
        .iter()
        .any(|candidate| candidate.text == "x".repeat(256)));
    let candidate_id = view
        .candidates
        .iter()
        .find(|candidate| candidate.text == "y".repeat(253))
        .expect("a partial choice that reaches the exact preedit limit should remain available")
        .id;

    let partial_response =
        backend.handle(1, input(EngineAction::CommitCandidateId { candidate_id }));
    let partial_bytes = yivacy_ipc::engine::encode_engine_response(&partial_response)
        .expect("a preedit at the limit should satisfy the wire contract");
    view = update(yivacy_ipc::engine::decode_engine_response(&partial_bytes).unwrap());
    assert_eq!(view.preedit_utf16.len(), MAX_PREEDIT_UTF16);
    assert_eq!(
        String::from_utf16(&view.preedit_utf16).unwrap(),
        format!("{}hao", "y".repeat(253))
    );

    assert_eq!(
        code_of(backend.handle(1, input(EngineAction::Key(KeyStrokeView::text('a'))),)),
        error_code::RESOURCE_LIMIT
    );
    let response = backend.handle(1, input(EngineAction::Backspace));
    view = update(response.clone());
    assert_eq!(view.preedit_utf16.len(), MAX_PREEDIT_UTF16 - 1);
    assert_eq!(
        String::from_utf16(&view.preedit_utf16).unwrap(),
        format!("{}ha", "y".repeat(253))
    );
    assert!(yivacy_ipc::engine::encode_engine_response(&response).is_ok());

    drop(backend);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn repeating_hello_releases_only_the_callers_active_session() {
    let mut host = host();
    host.handle(1, hello());
    host.handle(2, hello());
    host.handle(1, attach());
    host.handle(2, attach());
    assert_eq!(host.session_count(), 1);

    // The second client owns the only session. Re-registering the first client
    // must not release another connection's active session.
    host.handle(1, hello());
    assert_eq!(host.session_count(), 1);
    assert_eq!(
        code_of(host.handle(1, input(EngineAction::Commit))),
        error_code::NO_ACTIVE_SESSION
    );
    let view = update(host.handle(2, input(EngineAction::Key(KeyStrokeView::text('a')))));
    assert_eq!(view.preedit_utf16, vec![u16::from(b'a')]);
    assert_eq!(host.status().clients.len(), 2);
}

#[test]
fn attaching_from_another_connection_takes_over_the_single_session() {
    let mut host = host();
    host.handle(1, hello());
    host.handle(2, hello());
    assert!(matches!(
        host.handle(1, attach()),
        EngineResponse::Update(_)
    ));
    assert!(matches!(
        host.handle(2, attach()),
        EngineResponse::Update(_)
    ));
    assert_eq!(host.session_count(), 1);
    assert_eq!(
        code_of(host.handle(1, input(EngineAction::Commit))),
        error_code::NO_ACTIVE_SESSION
    );
    assert!(matches!(
        host.handle(2, input(EngineAction::Key(KeyStrokeView::text('s')))),
        EngineResponse::Update(_)
    ));
}

#[test]
fn detach_removes_the_session_once() {
    let mut host = host();
    host.handle(1, hello());
    host.handle(1, attach());
    assert!(matches!(
        host.handle(1, EngineRequest::Detach),
        EngineResponse::Ack
    ));
    assert_eq!(host.session_count(), 0);
    assert_eq!(host.handle(1, EngineRequest::Detach), EngineResponse::Ack);
}

#[test]
fn backend_rejects_attach_and_shutdown_before_hello() {
    let mut backend = Backend::open(BackendOptions::new(temp_root("hello-gate")))
        .expect("the built-in dictionary should open");
    assert_eq!(
        code_of(backend.handle(1, attach())),
        error_code::HELLO_REQUIRED
    );
    assert_eq!(backend.status().session_count, 0);
    assert_eq!(
        code_of(backend.handle(1, EngineRequest::Shutdown)),
        error_code::HELLO_REQUIRED
    );

    backend.handle(1, hello());
    assert!(matches!(
        backend.handle(1, attach()),
        EngineResponse::Update(_)
    ));
    assert!(matches!(
        backend.handle(1, EngineRequest::Shutdown),
        EngineResponse::Shutdown
    ));
}

fn runtime_config(ids: &[&str]) -> yivacy_ipc::engine::RuntimeConfig {
    yivacy_ipc::engine::RuntimeConfig {
        dictionary_ids: ids.iter().map(|id| (*id).to_owned()).collect(),
        default_dictionary_enabled: true,
        learning_enabled: false,
        max_correction_edits: 1,
        log_level: "warn".to_owned(),
        key_mappings: Vec::new(),
        extensions: ExtensionConfig::default(),
    }
}

fn routed_key(
    virtual_key: u16,
    unicode: Option<char>,
    modifiers: KeyModifiers,
    viewport: Option<yivacy_ipc::engine::KeyCandidateViewport>,
) -> EngineRequest {
    routed_key_phase(
        virtual_key,
        unicode,
        modifiers,
        viewport,
        KeyEventPhase::Down,
    )
}

fn routed_key_phase(
    virtual_key: u16,
    unicode: Option<char>,
    modifiers: KeyModifiers,
    viewport: Option<yivacy_ipc::engine::KeyCandidateViewport>,
    phase: KeyEventPhase,
) -> EngineRequest {
    EngineRequest::RouteKeyEvent(KeyRouteRequest {
        stroke: KeyStrokeView {
            virtual_key,
            scan_code: 0,
            extended: false,
            repeat: false,
            caps_lock: false,
            unicode,
            modifiers,
        },
        phase,
        context: KeyContext {
            input_mode: InputMode::Chinese,
            viewport,
            navigation_pending: false,
        },
    })
}

fn routed_key_up(
    virtual_key: u16,
    unicode: Option<char>,
    modifiers: KeyModifiers,
) -> EngineRequest {
    routed_key_phase(virtual_key, unicode, modifiers, None, KeyEventPhase::Up)
}

fn routed_key_with_mode(
    virtual_key: u16,
    unicode: Option<char>,
    modifiers: KeyModifiers,
    input_mode: InputMode,
) -> EngineRequest {
    let EngineRequest::RouteKeyEvent(mut request) =
        routed_key(virtual_key, unicode, modifiers, None)
    else {
        unreachable!();
    };
    request.context.input_mode = input_mode;
    EngineRequest::RouteKeyEvent(request)
}

fn routed_key_while_navigation_pending(
    virtual_key: u16,
    unicode: Option<char>,
    modifiers: KeyModifiers,
    viewport: Option<yivacy_ipc::engine::KeyCandidateViewport>,
) -> EngineRequest {
    let EngineRequest::RouteKeyEvent(mut request) =
        routed_key(virtual_key, unicode, modifiers, viewport)
    else {
        unreachable!();
    };
    request.context.navigation_pending = true;
    EngineRequest::RouteKeyEvent(request)
}

fn routed_key_with_caps(
    virtual_key: u16,
    unicode: Option<char>,
    modifiers: KeyModifiers,
    caps_lock: bool,
) -> EngineRequest {
    let EngineRequest::RouteKeyEvent(mut request) =
        routed_key(virtual_key, unicode, modifiers, None)
    else {
        unreachable!();
    };
    request.stroke.caps_lock = caps_lock;
    EngineRequest::RouteKeyEvent(request)
}

fn key_decision(response: EngineResponse) -> KeyDecisionResponse {
    match response {
        EngineResponse::KeyDecision(decision) => decision,
        other => panic!("expected a key decision, got {other:?}"),
    }
}

#[test]
fn mapped_abcd_is_applied_immediately_during_pending_navigation() {
    let mut host = host();
    host.handle(1, hello());
    host.handle(1, attach());
    let mut expected = String::new();
    for letter in "abcd".chars() {
        expected.push(letter);
        let down = key_decision(host.handle(
            1,
            routed_key_while_navigation_pending(
                letter.to_ascii_uppercase() as u16,
                Some(letter),
                KeyModifiers(0),
                None,
            ),
        ));
        assert_eq!(down.disposition, KeyDisposition::Consume);
        assert_eq!(
            String::from_utf16(&down.view.unwrap().preedit_utf16).unwrap(),
            expected
        );
        let up = key_decision(host.handle(
            1,
            routed_key_up(
                letter.to_ascii_uppercase() as u16,
                Some(letter),
                KeyModifiers(0),
            ),
        ));
        assert_eq!(up.disposition, KeyDisposition::Consume);
        assert!(up.view.is_none());
    }
}

#[test]
fn candidate_selection_is_consumed_while_its_viewport_is_pending() {
    let mut host = host();
    host.handle(1, hello());
    host.handle(1, attach());
    let view = update(host.handle(1, input(EngineAction::Key(KeyStrokeView::text('s')))));
    assert!(view.composing);
    let ignored = key_decision(host.handle(
        1,
        routed_key_while_navigation_pending(13, Some('\r'), KeyModifiers(0), None),
    ));
    assert_eq!(ignored.disposition, KeyDisposition::Consume);
    assert!(ignored.effect.is_none());
    assert!(ignored.view.is_none());
    let released = key_decision(host.handle(1, routed_key_up(13, Some('\r'), KeyModifiers(0))));
    assert_eq!(released.disposition, KeyDisposition::Consume);
    assert!(released.view.is_none());
    let candidate = view.candidates.first().unwrap();
    let viewport = yivacy_ipc::engine::KeyCandidateViewport {
        visible_ids: vec![candidate.id],
        selected_id: Some(candidate.id),
    };
    let committed = key_decision(host.handle(
        1,
        routed_key(13, Some('\r'), KeyModifiers(0), Some(viewport)),
    ));
    assert_eq!(
        committed.view.unwrap().commit_utf16,
        Some(candidate.text.encode_utf16().collect())
    );
    let committed_key_release =
        key_decision(host.handle(1, routed_key_up(13, Some('\r'), KeyModifiers(0))));
    assert_eq!(committed_key_release.disposition, KeyDisposition::Consume);
    assert!(committed_key_release.view.is_none());
}

#[test]
fn default_page_key_mappings_navigate_on_down_and_pair_up() {
    let mut host = host();
    host.handle(1, hello());
    host.handle(1, attach());
    for letter in "shu".chars() {
        host.handle(1, input(EngineAction::Key(KeyStrokeView::text(letter))));
    }
    for (virtual_key, delta) in [(0x21, -1), (0x22, 1)] {
        for modifiers in [0, KeyModifiers::SHIFT] {
            for pending in [false, true] {
                for phase in [KeyEventPhase::Down, KeyEventPhase::Up] {
                    let mut request =
                        routed_key_phase(virtual_key, None, KeyModifiers(modifiers), None, phase);
                    let EngineRequest::RouteKeyEvent(route) = &mut request else {
                        unreachable!()
                    };
                    route.context.navigation_pending = pending;
                    let decision = key_decision(host.handle(1, request));
                    assert_eq!(decision.disposition, KeyDisposition::Consume);
                    assert_eq!(
                        decision.effect,
                        (phase == KeyEventPhase::Down).then_some(
                            yivacy_ipc::engine::KeyEffect::Navigate {
                                nav: yivacy_ipc::CandidateNav::Page { delta }
                            }
                        )
                    );
                    assert!(decision.view.is_none());
                }
            }
        }
    }
}

#[test]
fn mapped_digit_selects_its_ordinal_from_the_reported_page() {
    let mut host = host();
    host.handle(1, hello());
    host.handle(1, attach());
    let mut view = None;
    for letter in "shu".chars() {
        let EngineResponse::Update(update) =
            host.handle(1, input(EngineAction::Key(KeyStrokeView::text(letter))))
        else {
            panic!("expected input update");
        };
        view = Some(update.view);
    }
    let candidate = &view.as_ref().unwrap().candidates[1];
    let viewport = yivacy_ipc::engine::KeyCandidateViewport {
        visible_ids: vec![candidate.id],
        selected_id: Some(candidate.id),
    };
    let decision = key_decision(host.handle(
        1,
        routed_key(0x31, Some('1'), KeyModifiers(0), Some(viewport)),
    ));
    assert_eq!(decision.disposition, KeyDisposition::Consume);
    assert_eq!(
        String::from_utf16(&decision.view.unwrap().commit_utf16.unwrap()).unwrap(),
        candidate.text
    );
}

#[test]
fn route_key_starts_composition_on_the_first_letter() {
    let mut backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        key_mappings: default_engine_key_mappings(),
        ..BackendOptions::new(temp_root("route-first-letter"))
    })
    .unwrap();
    backend.handle(1, hello());
    backend.handle(1, attach());

    let decision = key_decision(backend.handle(
        1,
        routed_key(u16::from(b'S'), Some('s'), KeyModifiers(0), None),
    ));
    assert_eq!(decision.disposition, KeyDisposition::Consume);
    let view = decision
        .view
        .expect("the first code key updates the composition");
    assert!(view.composing);
    assert_eq!(String::from_utf16(&view.preedit_utf16).unwrap(), "s");
}

#[test]
fn composing_letters_are_normalized_to_lowercase_with_shift_or_caps_lock() {
    let mut backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        key_mappings: default_engine_key_mappings(),
        ..BackendOptions::new(temp_root("route-uppercase"))
    })
    .unwrap();
    backend.handle(1, hello());
    backend.handle(1, attach());
    let _ = backend.handle(
        1,
        routed_key(u16::from(b'S'), Some('s'), KeyModifiers(0), None),
    );

    let shifted = key_decision(backend.handle(
        1,
        routed_key_with_caps(
            u16::from(b'H'),
            Some('H'),
            KeyModifiers(KeyModifiers::SHIFT),
            false,
        ),
    ));
    assert_eq!(shifted.disposition, KeyDisposition::Consume);
    assert_eq!(
        String::from_utf16(&shifted.view.unwrap().preedit_utf16).unwrap(),
        "sh"
    );

    let capped = key_decision(backend.handle(
        1,
        routed_key_with_caps(u16::from(b'U'), Some('U'), KeyModifiers(0), true),
    ));
    assert_eq!(capped.disposition, KeyDisposition::Consume);
    assert_eq!(
        String::from_utf16(&capped.view.unwrap().preedit_utf16).unwrap(),
        "shu"
    );
}

#[test]
fn configured_insert_code_and_commit_text_work_without_an_existing_composition() {
    let map = |virtual_key, output| ConfigKeyMapping {
        key: ConfigKeyPattern {
            when_composing: None,
            virtual_key,
            scan_code: None,
            extended: None,
            unicode: None,
            modifiers: yivacy_engine::ConfigKeyModifiers(0),
            input_mode: Some(ConfigInputMode::Chinese),
        },
        trigger: ConfigKeyMappingTrigger::Down,
        output,
    };
    let mut backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        key_mappings: vec![
            map(0x7c, ConfigKeyOutput::InsertCode { text: "shu".into() }),
            map(
                0x7b,
                ConfigKeyOutput::CommitText {
                    text: "直接文本".into(),
                },
            ),
        ],
        ..BackendOptions::new(temp_root("route-mappings"))
    })
    .unwrap();
    backend.handle(1, hello());
    backend.handle(1, attach());

    let inserted = key_decision(backend.handle(1, routed_key(0x7c, None, KeyModifiers(0), None)));
    assert_eq!(inserted.disposition, KeyDisposition::Consume);
    assert_eq!(
        String::from_utf16(&inserted.view.unwrap().preedit_utf16).unwrap(),
        "shu"
    );

    let committed = key_decision(backend.handle(1, routed_key(0x7b, None, KeyModifiers(0), None)));
    assert_eq!(committed.disposition, KeyDisposition::Consume);
    let view = committed.view.unwrap();
    assert!(!view.composing);
    assert_eq!(
        String::from_utf16(&view.commit_utf16.unwrap()).unwrap(),
        "直接文本"
    );
}

#[test]
fn default_quote_key_mappings_alternate_chinese_single_and_double_quotes() {
    let root = temp_root("mapped-curly-quotes");
    let pack_path = root.join("dictionary.yvp");
    let data_dir = root.join("data");
    write_pack(&pack_path);
    let key_mappings = DataRoot::from_path(&data_dir)
        .unwrap()
        .read_or_create_runtime_config()
        .unwrap()
        .key_mappings;
    let mut backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        pack: Some(pack_path),
        key_mappings,
        ..BackendOptions::new(data_dir)
    })
    .unwrap();
    backend.handle(1, hello());
    backend.handle(1, attach());

    let opening_single = key_decision(backend.handle(
        1,
        routed_key_phase(0xde, Some('\''), KeyModifiers(0), None, KeyEventPhase::Down),
    ));
    assert_eq!(opening_single.disposition, KeyDisposition::Consume);
    assert_eq!(
        String::from_utf16(
            &opening_single
                .view
                .expect("the idle quote inserts the opening single quote")
                .commit_utf16
                .unwrap()
        )
        .unwrap(),
        "‘"
    );
    let opening_single_up = key_decision(backend.handle(
        1,
        routed_key_phase(0xde, Some('\''), KeyModifiers(0), None, KeyEventPhase::Up),
    ));
    assert_eq!(opening_single_up.disposition, KeyDisposition::Consume);

    let closing_single =
        key_decision(backend.handle(1, routed_key(0xde, Some('\''), KeyModifiers(0), None)));
    assert_eq!(closing_single.disposition, KeyDisposition::Consume);
    assert_eq!(
        String::from_utf16(&closing_single.view.unwrap().commit_utf16.unwrap()).unwrap(),
        "’"
    );
    let closing_single_up = key_decision(backend.handle(
        1,
        routed_key_phase(0xde, Some('\''), KeyModifiers(0), None, KeyEventPhase::Up),
    ));
    assert_eq!(closing_single_up.disposition, KeyDisposition::Consume);

    for (virtual_key, character) in [(b'S', 's'), (b'H', 'h'), (b'U', 'u')] {
        let decision = key_decision(backend.handle(
            1,
            routed_key(
                u16::from(virtual_key),
                Some(character),
                KeyModifiers(0),
                None,
            ),
        ));
        assert_eq!(decision.disposition, KeyDisposition::Consume);
    }
    let _ = backend.handle(1, EngineRequest::RefreshCandidates { refresh_id: 2 });

    let shift_down = key_decision(backend.handle(
        1,
        routed_key_phase(
            0x10,
            None,
            KeyModifiers(KeyModifiers::SHIFT),
            None,
            KeyEventPhase::Down,
        ),
    ));
    assert_eq!(shift_down.disposition, KeyDisposition::PassThrough);
    let opening = key_decision(backend.handle(
        1,
        routed_key(0xde, Some('"'), KeyModifiers(KeyModifiers::SHIFT), None),
    ));
    assert_eq!(opening.disposition, KeyDisposition::Consume);
    assert_eq!(
        String::from_utf16(&opening.view.unwrap().commit_utf16.unwrap()).unwrap(),
        "书“"
    );
    let opening_up = key_decision(backend.handle(
        1,
        routed_key_phase(
            0xde,
            Some('"'),
            KeyModifiers(KeyModifiers::SHIFT),
            None,
            KeyEventPhase::Up,
        ),
    ));
    assert_eq!(opening_up.disposition, KeyDisposition::Consume);
    let shift_up = key_decision(backend.handle(
        1,
        routed_key_phase(0x10, None, KeyModifiers(0), None, KeyEventPhase::Up),
    ));
    assert!(shift_up.effect.is_none());

    let shift_down = key_decision(backend.handle(
        1,
        routed_key_phase(
            0x10,
            None,
            KeyModifiers(KeyModifiers::SHIFT),
            None,
            KeyEventPhase::Down,
        ),
    ));
    assert_eq!(shift_down.disposition, KeyDisposition::PassThrough);
    let closing = key_decision(backend.handle(
        1,
        routed_key(0xde, Some('"'), KeyModifiers(KeyModifiers::SHIFT), None),
    ));
    assert_eq!(closing.disposition, KeyDisposition::Consume);
    assert_eq!(
        String::from_utf16(&closing.view.unwrap().commit_utf16.unwrap()).unwrap(),
        "”"
    );
    let closing_up = key_decision(backend.handle(
        1,
        routed_key_phase(
            0xde,
            Some('"'),
            KeyModifiers(KeyModifiers::SHIFT),
            None,
            KeyEventPhase::Up,
        ),
    ));
    assert_eq!(closing_up.disposition, KeyDisposition::Consume);
    let shift_up = key_decision(backend.handle(
        1,
        routed_key_phase(0x10, None, KeyModifiers(0), None, KeyEventPhase::Up),
    ));
    assert!(shift_up.effect.is_none());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn default_apostrophe_mapping_keeps_preedit_and_refreshes_segmented_candidates() {
    let root = temp_root("mapped-apostrophe");
    let pack_path = root.join("dictionary.yvp");
    write_pack_with_entries(
        &pack_path,
        [DictionaryEntry::from_syllables("第二", ["di", "er"], 100)],
    );
    let mut backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        pack: Some(pack_path),
        key_mappings: default_engine_key_mappings(),
        ..BackendOptions::new(root.join("data"))
    })
    .unwrap();
    backend.handle(1, hello());
    backend.handle(1, attach());

    for (virtual_key, character, expected) in
        [(0x44, 'd', "d"), (0xde, '\'', "d'"), (0x45, 'e', "d'e")]
    {
        let decision = key_decision(backend.handle(
            1,
            routed_key(virtual_key, Some(character), KeyModifiers(0), None),
        ));
        assert_eq!(decision.disposition, KeyDisposition::Consume);
        let view = decision.view.unwrap();
        assert!(view.composing);
        assert!(!view.end_composition);
        assert!(view.commit_utf16.is_none());
        assert!(!view.candidates_selectable);
        assert_eq!(String::from_utf16(&view.preedit_utf16).unwrap(), expected);
    }
    let refreshed = update(backend.handle(1, EngineRequest::RefreshCandidates { refresh_id: 1 }));
    assert!(refreshed.composing);
    assert!(refreshed.candidates_selectable);
    assert!(refreshed
        .candidates
        .iter()
        .any(|candidate| candidate.text == "第二"));
    drop(backend);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn reset_key_state_clears_pending_pairs_without_ending_composition() {
    let mut backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        key_mappings: default_engine_key_mappings(),
        ..BackendOptions::new(temp_root("route-reset-key-state"))
    })
    .unwrap();
    backend.handle(1, hello());
    backend.handle(1, attach());
    let first = key_decision(backend.handle(
        1,
        routed_key(u16::from(b'S'), Some('s'), KeyModifiers(0), None),
    ));
    assert_eq!(first.disposition, KeyDisposition::Consume);

    let shift_down = key_decision(backend.handle(
        1,
        routed_key_phase(
            0x10,
            None,
            KeyModifiers(KeyModifiers::SHIFT),
            None,
            KeyEventPhase::Down,
        ),
    ));
    assert_eq!(shift_down.disposition, KeyDisposition::PassThrough);
    assert_eq!(
        backend.handle(1, EngineRequest::ResetKeyState),
        EngineResponse::Ack
    );

    let shift_up = key_decision(backend.handle(1, routed_key_up(0x10, None, KeyModifiers(0))));
    assert_eq!(shift_up.disposition, KeyDisposition::PassThrough);
    assert!(shift_up.effect.is_none());
    let first_up = key_decision(backend.handle(
        1,
        routed_key_up(u16::from(b'S'), Some('s'), KeyModifiers(0)),
    ));
    assert_eq!(first_up.disposition, KeyDisposition::PassThrough);
    assert!(first_up.view.is_none());

    let next = key_decision(backend.handle(
        1,
        routed_key(u16::from(b'H'), Some('h'), KeyModifiers(0), None),
    ));
    assert_eq!(next.disposition, KeyDisposition::Consume);
    assert_eq!(
        String::from_utf16(&next.view.unwrap().preedit_utf16).unwrap(),
        "sh"
    );
}

#[test]
fn unmapped_english_keys_pass_through_without_changing_the_preedit() {
    let mut backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        key_mappings: default_engine_key_mappings(),
        ..BackendOptions::new(temp_root("route-english-mode"))
    })
    .unwrap();
    backend.handle(1, hello());
    backend.handle(1, attach());
    let composing = key_decision(backend.handle(
        1,
        routed_key(u16::from(b'S'), Some('s'), KeyModifiers(0), None),
    ));
    assert_eq!(composing.disposition, KeyDisposition::Consume);

    let english_down = key_decision(backend.handle(
        1,
        routed_key_with_mode(
            u16::from(b'A'),
            Some('a'),
            KeyModifiers(0),
            InputMode::English,
        ),
    ));
    assert_eq!(english_down.disposition, KeyDisposition::PassThrough);
    assert!(english_down.view.is_none());
    assert!(english_down.effect.is_none());

    let english_up = key_decision(backend.handle(
        1,
        routed_key_up(u16::from(b'A'), Some('a'), KeyModifiers(0)),
    ));
    assert_eq!(english_up.disposition, KeyDisposition::PassThrough);
    assert!(english_up.view.is_none());
    assert!(english_up.effect.is_none());
}

#[test]
fn route_key_preserves_composition_for_shortcuts_and_flushes_it_for_host_text() {
    let mut mappings = default_engine_key_mappings();
    mappings
        .iter_mut()
        .find(|mapping| mapping.key.virtual_key == 0xbc && mapping.key.modifiers.0 == 0)
        .unwrap()
        .output = ConfigKeyOutput::PassThrough;
    let mut backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        key_mappings: mappings,
        ..BackendOptions::new(temp_root("route-pass-through"))
    })
    .unwrap();
    backend.handle(1, hello());
    backend.handle(1, attach());
    let _ = backend.handle(
        1,
        routed_key(u16::from(b'S'), Some('s'), KeyModifiers(0), None),
    );

    let shortcut = key_decision(backend.handle(
        1,
        routed_key(
            u16::from(b'C'),
            Some('c'),
            KeyModifiers(KeyModifiers::CONTROL),
            None,
        ),
    ));
    assert_eq!(shortcut.disposition, KeyDisposition::PassThrough);
    assert!(
        shortcut.view.is_none(),
        "shortcuts must not commit the pre-edit"
    );

    let text = key_decision(backend.handle(1, routed_key(0xbc, Some(','), KeyModifiers(0), None)));
    assert_eq!(text.disposition, KeyDisposition::PassThrough);
    let view = text.view.expect("host text ends the pre-edit first");
    assert!(!view.composing);
    assert_eq!(
        String::from_utf16(&view.commit_utf16.unwrap()).unwrap(),
        "s"
    );
}

#[test]
fn pending_navigation_routes_non_candidate_keys_and_never_uses_stale_selection() {
    let mut key_mappings = default_engine_key_mappings();
    key_mappings.push(ConfigKeyMapping {
        key: ConfigKeyPattern {
            when_composing: None,
            virtual_key: 0x71,
            scan_code: None,
            extended: None,
            unicode: None,
            modifiers: yivacy_engine::ConfigKeyModifiers(0),
            input_mode: Some(ConfigInputMode::Chinese),
        },
        trigger: ConfigKeyMappingTrigger::Tap,
        output: ConfigKeyOutput::Commit,
    });
    let mut backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        key_mappings,
        ..BackendOptions::new(temp_root("route-pending-keys"))
    })
    .unwrap();
    backend.handle(1, hello());
    backend.handle(1, attach());
    let _ = backend.handle(
        1,
        routed_key(u16::from(b'S'), Some('s'), KeyModifiers(0), None),
    );

    let shortcut = key_decision(backend.handle(
        1,
        routed_key_while_navigation_pending(
            u16::from(b'C'),
            Some('c'),
            KeyModifiers(KeyModifiers::CONTROL),
            None,
        ),
    ));
    assert_eq!(shortcut.disposition, KeyDisposition::PassThrough);
    assert!(shortcut.view.is_none());

    let function_key = key_decision(backend.handle(
        1,
        routed_key_while_navigation_pending(0x70, None, KeyModifiers(0), None),
    ));
    assert_eq!(function_key.disposition, KeyDisposition::PassThrough);
    assert!(
        function_key.view.is_none(),
        "non-text keys leave the composition intact"
    );

    let backspace = key_decision(backend.handle(
        1,
        routed_key_while_navigation_pending(0x08, None, KeyModifiers(0), None),
    ));
    assert_eq!(backspace.disposition, KeyDisposition::Consume);
    assert_eq!(
        String::from_utf16(&backspace.view.unwrap().preedit_utf16).unwrap(),
        ""
    );

    let _ = backend.handle(
        1,
        routed_key(u16::from(b'S'), Some('s'), KeyModifiers(0), None),
    );
    let enter = key_decision(backend.handle(
        1,
        routed_key_while_navigation_pending(0x0d, Some('\r'), KeyModifiers(0), None),
    ));
    assert_eq!(enter.disposition, KeyDisposition::Consume);
    assert!(
        enter.view.is_none(),
        "Enter must not select from an unacknowledged viewport"
    );

    let mut tap_down_request =
        routed_key_phase(0x71, None, KeyModifiers(0), None, KeyEventPhase::Down);
    let EngineRequest::RouteKeyEvent(tap_down_route) = &mut tap_down_request else {
        unreachable!();
    };
    tap_down_route.context.navigation_pending = true;
    let tap_down = key_decision(backend.handle(1, tap_down_request));
    assert_eq!(tap_down.disposition, KeyDisposition::Consume);
    assert!(tap_down.view.is_none());

    let mut tap_up_request = routed_key_phase(0x71, None, KeyModifiers(0), None, KeyEventPhase::Up);
    let EngineRequest::RouteKeyEvent(tap_up_route) = &mut tap_up_request else {
        unreachable!();
    };
    tap_up_route.context.navigation_pending = true;
    let tap_up = key_decision(backend.handle(1, tap_up_request));
    assert_eq!(tap_up.disposition, KeyDisposition::Consume);
    assert!(tap_up.view.is_none());

    let _ = backend.handle(
        1,
        routed_key(u16::from(b'S'), Some('s'), KeyModifiers(0), None),
    );
    let escape = key_decision(backend.handle(
        1,
        routed_key_while_navigation_pending(0x1b, Some('\u{1b}'), KeyModifiers(0), None),
    ));
    assert_eq!(escape.disposition, KeyDisposition::Consume);
    assert!(!escape.view.unwrap().composing);
}

#[test]
fn mapped_shortcuts_obey_the_mapping_in_both_input_modes() {
    for (virtual_key, unicode, modifiers) in [
        (0x20, Some(' '), KeyModifiers::CONTROL),
        (0x41, Some('a'), KeyModifiers::ALT | KeyModifiers::SHIFT),
        (0x7b, None, KeyModifiers::SUPER),
    ] {
        for output in [
            ConfigKeyOutput::ToggleInputMode,
            ConfigKeyOutput::CommitText {
                text: "映射".to_owned(),
            },
            ConfigKeyOutput::PassThrough,
        ] {
            let mapping = ConfigKeyMapping {
                key: ConfigKeyPattern {
                    virtual_key,
                    scan_code: None,
                    extended: None,
                    unicode: None,
                    modifiers: yivacy_engine::ConfigKeyModifiers(modifiers),
                    input_mode: None,
                    when_composing: None,
                },
                trigger: ConfigKeyMappingTrigger::Down,
                output: output.clone(),
            };
            for enabled in [false, true] {
                let mappings = if enabled {
                    vec![mapping.clone()]
                } else {
                    Vec::new()
                };
                let mut host = host().with_key_mappings(mappings);
                host.handle(1, hello());
                host.handle(1, attach());
                for mode in [InputMode::Chinese, InputMode::English] {
                    let decision = key_decision(host.handle(
                        1,
                        routed_key_with_mode(virtual_key, unicode, KeyModifiers(modifiers), mode),
                    ));
                    assert_eq!(
                        decision.disposition,
                        if enabled && !matches!(output, ConfigKeyOutput::PassThrough) {
                            KeyDisposition::Consume
                        } else {
                            KeyDisposition::PassThrough
                        }
                    );
                    assert_eq!(
                        decision.effect,
                        (enabled && matches!(output, ConfigKeyOutput::ToggleInputMode))
                            .then_some(yivacy_ipc::engine::KeyEffect::ToggleInputMode)
                    );
                    if enabled && matches!(output, ConfigKeyOutput::CommitText { .. }) {
                        assert_eq!(
                            decision.view.unwrap().commit_utf16,
                            Some("映射".encode_utf16().collect())
                        );
                    }
                }
            }
        }
    }
}

#[test]
fn pending_navigation_still_allows_input_mode_and_candidate_navigation_effects() {
    let data_dir = temp_root("route-pending-effects");
    let key_mappings = DataRoot::from_path(&data_dir)
        .unwrap()
        .read_or_create_runtime_config()
        .unwrap()
        .key_mappings;
    let mut backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        key_mappings,
        ..BackendOptions::new(data_dir)
    })
    .unwrap();
    backend.handle(1, hello());
    backend.handle(1, attach());
    let _ = backend.handle(
        1,
        routed_key(u16::from(b'S'), Some('s'), KeyModifiers(0), None),
    );
    let _ = backend.handle(
        1,
        routed_key(u16::from(b'H'), Some('h'), KeyModifiers(0), None),
    );
    let _ = backend.handle(
        1,
        routed_key(u16::from(b'U'), Some('u'), KeyModifiers(0), None),
    );
    let _ = backend.handle(1, refresh());

    let shifted_down = key_decision(backend.handle(
        1,
        routed_key_while_navigation_pending(0x10, None, KeyModifiers(KeyModifiers::SHIFT), None),
    ));
    assert_eq!(shifted_down.disposition, KeyDisposition::PassThrough);
    assert!(shifted_down.effect.is_none());
    let shifted_up = key_decision(backend.handle(
        1,
        routed_key_phase(0x10, None, KeyModifiers(0), None, KeyEventPhase::Up),
    ));
    assert_eq!(shifted_up.disposition, KeyDisposition::Consume);
    assert!(matches!(
        shifted_up.effect,
        Some(yivacy_ipc::engine::KeyEffect::ToggleInputMode)
    ));

    let navigation = key_decision(backend.handle(
        1,
        routed_key_while_navigation_pending(0x28, None, KeyModifiers(0), None),
    ));
    assert_eq!(
        navigation.disposition,
        KeyDisposition::Consume,
        "{navigation:?}"
    );
    assert!(matches!(
        navigation.effect,
        Some(yivacy_ipc::engine::KeyEffect::Navigate { .. })
    ));
}

#[test]
fn candidate_navigation_stays_an_intent_and_numbered_selection_uses_the_acknowledged_page() {
    let data_dir = temp_root("route-viewport");
    let pack_path = data_dir.join("fixture.yvp");
    write_pack(&pack_path);
    let key_mappings = DataRoot::from_path(&data_dir)
        .unwrap()
        .read_or_create_runtime_config()
        .unwrap()
        .key_mappings;
    let mut backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        key_mappings,
        pack: Some(pack_path),
        ..BackendOptions::new(data_dir)
    })
    .unwrap();
    backend.handle(1, hello());
    backend.handle(1, attach());
    let _ = backend.handle(
        1,
        routed_key(u16::from(b'S'), Some('s'), KeyModifiers(0), None),
    );
    let _ = backend.handle(
        1,
        routed_key(u16::from(b'H'), Some('h'), KeyModifiers(0), None),
    );
    let _ = backend.handle(
        1,
        routed_key(u16::from(b'U'), Some('u'), KeyModifiers(0), None),
    );
    let _ = backend.handle(1, refresh());
    let viewport = yivacy_ipc::engine::KeyCandidateViewport {
        visible_ids: vec![2],
        selected_id: Some(2),
    };

    let navigation = key_decision(backend.handle(
        1,
        routed_key(0x28, None, KeyModifiers(0), Some(viewport.clone())),
    ));
    assert_eq!(navigation.disposition, KeyDisposition::Consume);
    assert!(matches!(
        navigation.effect,
        Some(yivacy_ipc::engine::KeyEffect::Navigate {
            nav: yivacy_ipc::CandidateNav::Move { delta: 1 }
        })
    ));

    for pending in [false, true] {
        let request = if pending {
            routed_key_while_navigation_pending(
                u16::from(b'0'),
                Some('0'),
                KeyModifiers(0),
                Some(viewport.clone()),
            )
        } else {
            routed_key(
                u16::from(b'0'),
                Some('0'),
                KeyModifiers(0),
                Some(viewport.clone()),
            )
        };
        let ignored = key_decision(backend.handle(1, request));
        assert_eq!(ignored.disposition, KeyDisposition::Consume);
        assert!(ignored.effect.is_none());
        assert!(ignored.view.is_none());
    }

    let selected = key_decision(backend.handle(
        1,
        routed_key(u16::from(b'1'), Some('1'), KeyModifiers(0), Some(viewport)),
    ));
    assert_eq!(
        selected.disposition,
        KeyDisposition::Consume,
        "{selected:?}"
    );
    assert_eq!(
        String::from_utf16(&selected.view.unwrap().commit_utf16.unwrap()).unwrap(),
        "树"
    );
}

#[test]
fn pipe_apply_preserves_pending_expert_parameters() {
    let path = temp_root("apply-expert-parameters");
    let root = DataRoot::from_path(&path).unwrap();
    let mut backend = Backend::open(BackendOptions::new(path)).unwrap();
    let mut parameters = yivacy_engine::EngineParameters::default();
    parameters.learning.enabled = false;
    parameters.pinyin.max_correction_edits = 2;
    parameters.ranking.user_context_weight_percent = 43;
    parameters.ranking.boundary_penalty_units = 45;
    parameters.decoder.beam_width = 17;
    root.write_engine_parameters(&parameters).unwrap();

    backend.handle(1, hello());
    let config = runtime_config(&[]);
    parameters.learning.enabled = config.learning_enabled;
    parameters.pinyin.max_correction_edits = config.max_correction_edits;
    assert_eq!(
        backend.handle(1, EngineRequest::Apply(config)),
        EngineResponse::Applied { generation: 1 }
    );
    assert_eq!(root.read_engine_parameters().unwrap().unwrap(), parameters);
}

#[test]
fn applying_settings_advances_generation_and_invalidates_old_connections() {
    let path = temp_root("apply");
    let root = DataRoot::from_path(&path).unwrap();
    write_correction_pack(&root.dictionary_pack("custom").unwrap());
    // Seed an engine config so Apply rewrites an existing file, and put a
    // UI-owned file beside it: applying must leave that one byte for byte
    // untouched.
    root.write_runtime_config(&StoredConfig::default()).unwrap();
    let ui_preferences = br#"{"schema_version":1,"candidate_ui":{"theme":"ocean","enter_ms":120,"exit_ms":400,"highlight_ms":90}}"#;
    std::fs::write(root.ui_preferences_path(), ui_preferences).unwrap();
    let mut backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        ..BackendOptions::new(path)
    })
    .unwrap();
    backend.handle(1, hello());
    backend.handle(2, hello());
    update(backend.handle(1, attach()));
    update(backend.handle(1, input(EngineAction::Key(KeyStrokeView::text('s')))));
    let mut config = yivacy_ipc::engine::RuntimeConfig {
        max_correction_edits: 2,
        ..runtime_config(&["custom"])
    };
    config.extensions = ExtensionConfig {
        emoji_enabled: false,
        opencc_profile: OpenCcProfile::S2t,
    };
    let expected_extensions = config.extensions;
    assert_eq!(
        backend.handle(2, EngineRequest::Apply(config)),
        EngineResponse::Applied { generation: 1 }
    );
    assert_eq!(backend.status().session_count, 0);
    assert_eq!(backend.status().config_generation, 1);
    assert_eq!(
        backend.status().dictionary_size,
        built_in_entries().entries().count() + 1
    );
    assert_eq!(
        code_of(backend.handle(1, EngineRequest::Status)),
        error_code::HELLO_REQUIRED
    );
    let stored = root.read_runtime_config().unwrap().unwrap();
    assert_eq!(stored.generation, 1);
    assert_eq!(stored.extensions, expected_extensions);
    assert!(
        !root
            .read_engine_parameters()
            .unwrap()
            .unwrap()
            .learning
            .enabled
    );
    assert_eq!(
        root.read_engine_parameters()
            .unwrap()
            .unwrap()
            .pinyin
            .max_correction_edits,
        2
    );
    assert_eq!(stored.dictionary_ids, vec!["custom"]);
    backend.handle(2, hello());
    let mut view = update(backend.handle(2, attach()));
    for ch in "dji".chars() {
        view = update(backend.handle(2, input(EngineAction::Key(KeyStrokeView::text(ch)))));
    }
    let candidate_id = view
        .candidates
        .iter()
        .find(|candidate| candidate.annotation.as_deref() == Some("纠错"))
        .map(|candidate| candidate.id)
        .expect("applied correction setting should publish a corrected candidate");
    let corrected =
        update(backend.handle(2, input(EngineAction::CommitCandidateId { candidate_id })));
    assert_eq!(corrected.commit_utf16, Some("是".encode_utf16().collect()));
    backend.handle(2, EngineRequest::Detach);
    backend.handle(2, hello());
    assert_eq!(
        backend.handle(2, EngineRequest::Apply(runtime_config(&[]))),
        EngineResponse::Applied { generation: 2 }
    );
    let stored = root.read_runtime_config().unwrap().unwrap();
    assert_eq!(stored.generation, 2);
    assert_eq!(
        std::fs::read(root.ui_preferences_path()).unwrap(),
        ui_preferences
    );
}

#[test]
fn apply_preserves_extension_resources_and_persists_extension_options() {
    let path = temp_root("extension-apply");
    let root = DataRoot::from_path(&path).unwrap();
    root.ensure_layout().unwrap();
    write_pack_with_entries(
        &root.dictionary_pack("extensions").unwrap(),
        [DictionaryEntry::from_syllables("开心", ["kai", "xin"], 100)],
    );
    let resources =
        acceptance_extension_resources(r#"[{"codes":["kaixin"],"emoji":"😁","label":"开心"}]"#);
    let mut options = BackendOptions::new(path);
    options.parameters = test_parameters().into();
    options.extension_resources = Arc::clone(&resources);
    let mut backend = Backend::open(options).expect("backend should load the test resources");
    backend.handle(1, hello());

    let mut simplified_output = runtime_config(&["extensions"]);
    simplified_output.key_mappings = default_engine_key_mappings();
    simplified_output.extensions = ExtensionConfig {
        emoji_enabled: false,
        opencc_profile: OpenCcProfile::S2t,
    };
    assert_eq!(
        backend.handle(1, EngineRequest::Apply(simplified_output)),
        EngineResponse::Applied { generation: 1 }
    );
    backend.handle(1, hello());
    let stored = root.read_runtime_config().unwrap().unwrap();
    assert_eq!(
        stored.extensions,
        ExtensionConfig {
            emoji_enabled: false,
            opencc_profile: OpenCcProfile::S2t,
        }
    );

    update(backend.handle(1, attach()));
    for character in "kaixin".chars() {
        update(backend.handle(1, input(EngineAction::Key(KeyStrokeView::text(character)))));
    }
    let simplified = update(backend.handle(1, EngineRequest::RefreshCandidates { refresh_id: 1 }));
    assert!(simplified
        .candidates
        .iter()
        .any(|candidate| candidate.text == "開心"));
    assert!(!simplified
        .candidates
        .iter()
        .any(|candidate| candidate.text == "😁"));

    let mut original_output = runtime_config(&["extensions"]);
    original_output.key_mappings = default_engine_key_mappings();
    original_output.extensions = ExtensionConfig {
        emoji_enabled: true,
        opencc_profile: OpenCcProfile::Unchanged,
    };
    assert_eq!(
        backend.handle(1, EngineRequest::Apply(original_output)),
        EngineResponse::Applied { generation: 2 }
    );
    backend.handle(1, hello());
    assert_eq!(
        root.read_runtime_config().unwrap().unwrap().extensions,
        ExtensionConfig::default()
    );

    update(backend.handle(1, attach()));
    for character in "kaixin".chars() {
        update(backend.handle(1, input(EngineAction::Key(KeyStrokeView::text(character)))));
    }
    let candidates = update(backend.handle(1, EngineRequest::RefreshCandidates { refresh_id: 2 }));
    assert!(candidates
        .candidates
        .iter()
        .any(|candidate| candidate.text == "开心"));
    assert!(candidates
        .candidates
        .iter()
        .any(|candidate| candidate.text == "😁"));

    backend.handle(
        1,
        EngineRequest::Input(InputRequest {
            action: EngineAction::Cancel,
        }),
    );
    for character in "time".chars() {
        update(backend.handle(1, input(EngineAction::Key(KeyStrokeView::text(character)))));
    }
    let EngineResponse::KeyDecision(entry) =
        backend.handle(1, routed_key(0xdc, Some('\\'), KeyModifiers(0), None))
    else {
        panic!("extension separator should be routed");
    };
    assert_eq!(
        entry.view.unwrap().teardown_policy,
        yivacy_ipc::engine::TeardownPolicy::CancelComposition
    );
    let provider = update(backend.handle(1, EngineRequest::RefreshCandidates { refresh_id: 3 }));
    assert_eq!(provider.candidates[0].text, "provider:");
}

#[test]
fn a_failed_configuration_keeps_live_sessions_and_persisted_settings() {
    let path = temp_root("apply-failure");
    let root = DataRoot::from_path(&path).unwrap();
    let mut backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        ..BackendOptions::new(path)
    })
    .unwrap();
    backend.handle(1, hello());
    update(backend.handle(1, attach()));
    assert!(matches!(
        backend.handle(1, EngineRequest::Apply(runtime_config(&["missing"]))),
        EngineResponse::Error(_)
    ));
    assert_eq!(backend.status().config_generation, 0);
    assert_eq!(backend.status().session_count, 1);
    assert!(root.read_runtime_config().unwrap().is_none());
    assert!(
        update(backend.handle(1, input(EngineAction::Key(KeyStrokeView::text('s'))))).composing
    );
    backend.handle(2, hello());
    assert_eq!(
        backend.handle(2, EngineRequest::Apply(runtime_config(&[]))),
        EngineResponse::Applied { generation: 1 }
    );
    backend.handle(2, hello());
    let stored = root.read_runtime_config().unwrap();
    assert!(matches!(
        backend.handle(2, EngineRequest::Apply(runtime_config(&["missing"]))),
        EngineResponse::Error(_)
    ));
    assert_eq!(root.read_runtime_config().unwrap(), stored);
}

#[test]
#[cfg(windows)]
fn failed_runtime_write_restores_engine_parameters_and_live_sessions() {
    use std::os::windows::fs::OpenOptionsExt;

    for existing_engine_file in [false, true] {
        let root = DataRoot::from_path(temp_root("apply-write-failure")).unwrap();
        root.write_runtime_config(&StoredConfig::default()).unwrap();
        let engine_bytes = serde_json::to_vec(&test_parameters()).unwrap();
        if existing_engine_file {
            std::fs::write(root.engine_parameters_path(), &engine_bytes).unwrap();
        }
        let config_bytes = std::fs::read(root.desired_config_path()).unwrap();
        let mut backend = Backend::open(BackendOptions {
            parameters: test_parameters().into(),
            ..BackendOptions::new(root.path().to_owned())
        })
        .unwrap();
        backend.handle(1, hello());
        update(backend.handle(1, attach()));
        let locked = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(root.desired_config_path())
            .unwrap();
        let mut config = runtime_config(&[]);
        config.max_correction_edits = 2;

        assert_eq!(
            code_of(backend.handle(1, EngineRequest::Apply(config.clone()))),
            error_code::INTERNAL
        );
        assert_eq!(
            std::fs::read(root.desired_config_path()).unwrap(),
            config_bytes
        );
        if existing_engine_file {
            assert_eq!(
                std::fs::read(root.engine_parameters_path()).unwrap(),
                engine_bytes
            );
        } else {
            assert!(!root.engine_parameters_path().exists());
        }
        assert_eq!(backend.status().config_generation, 0);
        assert_eq!(backend.status().session_count, 1);
        assert!(
            update(backend.handle(1, input(EngineAction::Key(KeyStrokeView::text('s'))))).composing
        );
        drop(locked);
        assert_eq!(
            backend.handle(1, EngineRequest::Apply(config)),
            EngineResponse::Applied { generation: 1 }
        );
        assert_eq!(
            root.read_engine_parameters()
                .unwrap()
                .unwrap()
                .pinyin
                .max_correction_edits,
            2
        );
    }
}

#[test]
fn settings_require_hello_and_learning_can_be_disabled_at_startup() {
    let mut backend = Backend::open(BackendOptions {
        parameters: test_parameters().into(),
        ..BackendOptions::new(temp_root("apply-auth"))
    })
    .unwrap();
    assert_eq!(
        code_of(backend.handle(1, EngineRequest::Apply(runtime_config(&[])))),
        error_code::HELLO_REQUIRED
    );
    assert_eq!(backend.shutdown().learning, LearningDrain::Drained);
}

// ---------------------------------------------------------------------------
// Wire projection
// ---------------------------------------------------------------------------

fn test_engine() -> Engine {
    Engine::with_dictionary(MemoryDictionary::new([
        DictionaryEntry::from_syllables("书", ["shu"], 100),
        DictionaryEntry::from_syllables("树", ["shu"], 80),
    ]))
}

#[test]
fn internal_error_codes_match_the_wire_mirror() {
    assert_eq!(
        ErrorCode::NoComposition.as_u32(),
        error_code::NO_COMPOSITION
    );
    assert_eq!(
        ErrorCode::CandidateOutOfRange.as_u32(),
        error_code::CANDIDATE_OUT_OF_RANGE
    );
    assert_eq!(ErrorCode::InvalidInput.as_u32(), error_code::INVALID_INPUT);
    assert_eq!(
        ErrorCode::InvalidHandle.as_u32(),
        error_code::NO_ACTIVE_SESSION
    );
    assert_eq!(
        ErrorCode::ResourceLimit.as_u32(),
        error_code::RESOURCE_LIMIT
    );
    assert_eq!(ErrorCode::Internal.as_u32(), error_code::INTERNAL);
}

#[test]
fn modifier_bits_match_the_internal_model() {
    assert_eq!(KeyModifiers::SHIFT, Modifiers::SHIFT);
    assert_eq!(KeyModifiers::CONTROL, Modifiers::CONTROL);
    assert_eq!(KeyModifiers::ALT, Modifiers::ALT);
    assert_eq!(KeyModifiers::SUPER, Modifiers::SUPER);
    assert!(KeyModifiers(Modifiers::CONTROL).has_host_shortcut());
}

#[test]
fn composed_session_projects_preedit_candidates_and_cursor() {
    let engine = test_engine();
    let mut session = engine.new_session().expect("session should create");
    for ch in ['s', 'h', 'u'] {
        session
            .handle(Action::Key(KeyStroke::text(ch)))
            .expect("key should be accepted");
    }
    let view = session_view(
        session.snapshot(),
        session.candidates_current(),
        yivacy_engine::TeardownPolicy::CommitPreedit,
    );
    assert!(view.validate().is_ok());
    assert!(view.composing);
    assert_eq!(view.preedit_utf16, "shu".encode_utf16().collect::<Vec<_>>());
    assert_eq!(view.cursor_utf16, 3);
    assert!(!view.end_composition);
    assert!(!view.candidates.is_empty());
    assert_eq!(view.candidates[0].ordinal, 1);
}

#[test]
fn extension_teardown_policy_is_projected_to_the_session_view() {
    let engine = Engine::with_dictionary(MemoryDictionary::new(std::iter::empty()))
        .with_extension_resources(
            acceptance_extension_resources("[]"),
            ExtensionConfig::default(),
        );
    let mut host =
        EngineHost::new(engine, None, "abcdef0").with_key_mappings(default_engine_key_mappings());
    host.handle(1, hello());
    update(host.handle(1, attach()));
    for character in "time".chars() {
        update(host.handle(1, input(EngineAction::Key(KeyStrokeView::text(character)))));
    }

    let EngineResponse::KeyDecision(entered) =
        host.handle(1, routed_key(0xdc, Some('\\'), KeyModifiers(0), None))
    else {
        panic!("extension entry should be routed as a key decision");
    };
    let entry_view = entered.view.unwrap();
    assert_eq!(
        entry_view.preedit_utf16,
        "time\\".encode_utf16().collect::<Vec<_>>()
    );
    assert!(entry_view.candidates.is_empty());
    assert!(!entry_view.candidates_selectable);
    assert_eq!(
        entry_view.candidate_update,
        yivacy_ipc::engine::CandidateUpdateKind::Replace
    );
    assert_eq!(
        entry_view.teardown_policy,
        yivacy_ipc::engine::TeardownPolicy::CancelComposition
    );

    let EngineResponse::KeyDecision(edited) =
        host.handle(1, routed_key(0x41, Some('a'), KeyModifiers(0), None))
    else {
        panic!("extension query edit should be routed as a key decision");
    };
    let edit_view = edited.view.unwrap();
    assert_eq!(
        edit_view.preedit_utf16,
        "time\\a".encode_utf16().collect::<Vec<_>>()
    );
    assert_eq!(
        edit_view.candidate_update,
        yivacy_ipc::engine::CandidateUpdateKind::Keep
    );
    assert_eq!(
        edit_view.teardown_policy,
        yivacy_ipc::engine::TeardownPolicy::CancelComposition
    );

    let EngineResponse::KeyDecision(query_cleared) =
        host.handle(1, routed_key(0x08, None, KeyModifiers(0), None))
    else {
        panic!("query backspace should be routed as a key decision");
    };
    let query_view = query_cleared.view.unwrap();
    assert_eq!(
        query_view.preedit_utf16,
        "time\\".encode_utf16().collect::<Vec<_>>()
    );
    assert_eq!(
        query_view.candidate_update,
        yivacy_ipc::engine::CandidateUpdateKind::Keep
    );
    assert_eq!(
        query_view.teardown_policy,
        yivacy_ipc::engine::TeardownPolicy::CancelComposition
    );
    let EngineResponse::KeyDecision(exited) =
        host.handle(1, routed_key(0x08, None, KeyModifiers(0), None))
    else {
        panic!("empty-query backspace should be routed as a key decision");
    };
    let exit_view = exited.view.unwrap();
    assert_eq!(
        exit_view.preedit_utf16,
        "time".encode_utf16().collect::<Vec<_>>()
    );
    assert!(exit_view.candidates.is_empty());
    assert!(!exit_view.candidates_selectable);
    assert_eq!(
        exit_view.candidate_update,
        yivacy_ipc::engine::CandidateUpdateKind::Replace
    );
    assert_eq!(
        exit_view.teardown_policy,
        yivacy_ipc::engine::TeardownPolicy::CommitPreedit
    );
}

#[test]
fn edit_backspace_exiting_an_empty_extension_query_replaces_provider_candidates() {
    let engine = Engine::with_dictionary(MemoryDictionary::new(std::iter::empty()))
        .with_extension_resources(
            acceptance_extension_resources("[]"),
            ExtensionConfig::default(),
        );
    let mut host =
        EngineHost::new(engine, None, "abcdef0").with_key_mappings(default_engine_key_mappings());
    host.handle(1, hello());
    update(host.handle(1, attach()));
    for character in "time".chars() {
        update(host.handle(1, input(EngineAction::Key(KeyStrokeView::text(character)))));
    }
    let EngineResponse::KeyDecision(entered) =
        host.handle(1, routed_key(0xdc, Some('\\'), KeyModifiers(0), None))
    else {
        panic!("extension separator should be routed");
    };
    assert!(entered.view.unwrap().candidates.is_empty());

    let candidates = update(host.handle(1, refresh()));
    assert!(!candidates.candidates.is_empty());
    assert!(candidates.candidates_selectable);

    let exited = update(host.handle(1, edit(EditAction::Backspace)));

    assert_eq!(
        exited.candidate_update,
        yivacy_ipc::engine::CandidateUpdateKind::Replace
    );
    assert!(exited.candidates.is_empty());
    assert!(!exited.candidates_selectable);
    assert_eq!(
        exited.teardown_policy,
        yivacy_ipc::engine::TeardownPolicy::CommitPreedit
    );
}

#[test]
fn candidate_items_project_without_engine_kind_metadata() {
    let texts = ["一个句子", "一个词语", "字"];
    let snapshot = Snapshot {
        preedit: "abc".to_owned(),
        cursor_utf16: 3,
        segments: Vec::new(),
        candidates: texts
            .into_iter()
            .enumerate()
            .map(|(index, text)| Candidate {
                id: index as u32 + 1,
                text: text.to_owned(),
                consumed_code_len: 1,
                code: "a".to_owned(),
                source: CandidateSource::Dictionary,
                score_q16: 0,
                annotation: None,
            })
            .collect(),
        status: SnapshotStatus::CandidateVisible,
        committed: None,
    };
    let view = session_view(
        &snapshot,
        true,
        yivacy_engine::TeardownPolicy::CommitPreedit,
    );
    assert_eq!(
        view.candidates,
        vec![
            yivacy_ipc::CandidateItem {
                id: 1,
                ordinal: 1,
                text: "一个句子".to_owned(),
                annotation: None,
            },
            yivacy_ipc::CandidateItem {
                id: 2,
                ordinal: 2,
                text: "一个词语".to_owned(),
                annotation: None,
            },
            yivacy_ipc::CandidateItem {
                id: 3,
                ordinal: 3,
                text: "字".to_owned(),
                annotation: None,
            },
        ]
    );
    assert!(view.validate().is_ok());
}

#[test]
fn ranked_mixed_candidates_project_to_a_valid_wire_view() {
    let engine = Engine::with_dictionary(MemoryDictionary::new([
        DictionaryEntry::from_syllables("高分词", ["shu", "fu"], 100_000),
        DictionaryEntry::from_syllables("低分词", ["shu", "fu"], 1),
        DictionaryEntry::from_syllables("前导语境", ["shu"], 90_000),
        DictionaryEntry::from_syllables("书", ["shu"], 30_000),
        DictionaryEntry::from_syllables("服", ["fu"], 100),
    ]))
    .with_max_correction_edits(0);
    let mut session = engine.new_session().expect("session should create");
    for ch in "shufu".chars() {
        session
            .handle(Action::Key(KeyStroke::text(ch)))
            .expect("key should be accepted");
    }

    let snapshot = session.snapshot();
    assert!(!snapshot.candidates.is_empty());
    let expected_texts = snapshot
        .candidates
        .iter()
        .map(|candidate| candidate.text.as_str())
        .collect::<Vec<_>>();
    let view = session_view(
        snapshot,
        session.candidates_current(),
        yivacy_engine::TeardownPolicy::CommitPreedit,
    );
    assert_eq!(
        view.candidates
            .iter()
            .map(|candidate| candidate.text.as_str())
            .collect::<Vec<_>>(),
        expected_texts
    );
    assert!(view.validate().is_ok());
}

#[test]
fn commit_projects_utf16_and_ends_the_composition() {
    let engine = test_engine();
    let mut session = engine.new_session().expect("session should create");
    for ch in ['s', 'h', 'u'] {
        session
            .handle(Action::Key(KeyStroke::text(ch)))
            .expect("key should be accepted");
    }
    let result = session
        .handle(Action::Commit)
        .expect("commit should be accepted");
    let view = session_view(
        &result.snapshot,
        session.candidates_current(),
        yivacy_engine::TeardownPolicy::CommitPreedit,
    );
    assert!(view.validate().is_ok());
    assert!(!view.composing);
    assert!(view.end_composition);
    assert_eq!(
        view.commit_utf16,
        Some("书".encode_utf16().collect::<Vec<_>>())
    );
    assert!(view.candidates.is_empty());
}

#[test]
fn emoji_preedit_uses_utf16_code_units() {
    let engine = test_engine();
    let mut session = engine.new_session().expect("session should create");
    session
        .handle(Action::Key(KeyStroke::text('😀')))
        .expect("emoji should be accepted");
    let view = session_view(
        session.snapshot(),
        session.candidates_current(),
        yivacy_engine::TeardownPolicy::CommitPreedit,
    );
    assert_eq!(view.preedit_utf16, vec![0xd83d, 0xde00]);
    assert_eq!(view.cursor_utf16, 2);
    assert!(view.validate().is_ok());
}

#[test]
fn wire_actions_map_onto_internal_actions() {
    assert_eq!(
        super::view::edit_action(EditAction::Backspace),
        Action::Backspace
    );
    let stroke = KeyStrokeView::text('a');
    match super::view::edit_action(EditAction::Key(stroke)) {
        Action::Key(mapped) => {
            assert_eq!(mapped.unicode, Some('a'));
            assert_eq!(mapped.modifiers, Modifiers(0));
        }
        other => panic!("unexpected action {other:?}"),
    }
}

#[test]
fn edits_publish_metadata_without_retransmitting_retained_candidates() {
    use yivacy_ipc::engine::CandidateUpdateKind;
    let mut host = host();
    host.handle(1, hello());
    let initial = update(host.handle(1, attach()));
    assert_eq!(initial.candidate_update, CandidateUpdateKind::Replace);
    for ch in "shu".chars() {
        let decision = key_decision(host.handle(
            1,
            routed_key(
                ch.to_ascii_uppercase() as u16,
                Some(ch),
                KeyModifiers(0),
                None,
            ),
        ));
        let view = decision.view.unwrap();
        assert_eq!(view.candidate_update, CandidateUpdateKind::Keep);
        assert!(view.candidates.is_empty());
    }
    let candidates = update(host.handle(1, refresh()));
    assert_eq!(candidates.candidate_update, CandidateUpdateKind::Replace);
    assert!(!candidates.candidates.is_empty());
    let edited = key_decision(host.handle(1, routed_key(0x49, Some('i'), KeyModifiers(0), None)))
        .view
        .unwrap();
    assert_eq!(edited.candidate_update, CandidateUpdateKind::Keep);
    assert!(!edited.candidates_selectable);
    assert!(edited.candidates.is_empty());
    let cancelled = key_decision(host.handle(1, routed_key(0x1b, None, KeyModifiers(0), None)))
        .view
        .unwrap();
    assert_eq!(cancelled.candidate_update, CandidateUpdateKind::Replace);
    assert!(!cancelled.composing);
    assert!(cancelled.candidates.is_empty());
}

#[test]
fn candidate_dependent_keys_wait_until_the_view_matches_the_current_edit() {
    let mut host = host();
    host.handle(1, hello());
    host.handle(1, attach());
    for ch in "shu".chars() {
        host.handle(1, edit(EditAction::Key(KeyStrokeView::text(ch))));
    }
    let EngineRequest::RouteKeyEvent(route) = routed_key(32, Some(' '), KeyModifiers(0), None)
    else {
        unreachable!();
    };

    assert!(host.key_requires_candidates(1, &route));
    let refreshed = update(host.handle(1, refresh()));
    assert!(refreshed.candidates_selectable);
    assert!(!host.key_requires_candidates(1, &route));
}
