macro_rules! yivacy_tests {
    (ffi) => {
        use super::*;
        use std::ffi::{c_void, CStr, CString};
        use std::path::PathBuf;
        use std::ptr::{null, null_mut};
        use std::sync::atomic::{AtomicU64, Ordering};
        use yivacy_engine::{DictionaryEntry, MemoryDictionary};
        struct TempDir(PathBuf);
        impl TempDir {
            fn new(tag: &str) -> Self {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let path = std::env::temp_dir().join(format!(
                    "yivacy-ffi-{tag}-{}-{}",
                    std::process::id(),
                    NEXT.fetch_add(1, Ordering::Relaxed)
                ));
                std::fs::create_dir_all(&path).unwrap();
                Self(path)
            }
        }
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        fn test_dictionary_bytes() -> Vec<u8> {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 50_000),
                DictionaryEntry::from_syllables("世界", ["shi", "jie"], 40_000),
                DictionaryEntry::from_syllables("你好世界", ["ni", "hao", "shi", "jie"], 80_000),
                DictionaryEntry::from_syllables("鼻塞", ["bi", "sai"], 5_000)
                    .with_annotation("鼻塞(sè)"),
            ]);
            dict.to_image_bytes().to_vec()
        }
        #[cfg(feature = "dict-compiler")]
        #[test]
        fn compiles_and_validates_an_image_with_bounded_diagnostics() {
            let header = "---\r\nname: test\r\ncolumns: [text, code, weight]\r\n...\r\n";
            let valid_source = format!("{header}test\ttest\t1\r\ntest\ttest\t2");
            let source_name = CString::new("test.dict.yaml").unwrap();
            let compile = |source_bytes: &[u8]| {
                let slice = YivacyDictSourceSlice {
                    name: source_name.as_ptr(),
                    bytes: source_bytes.as_ptr(),
                    len: source_bytes.len(),
                    modified_unix_nanos: 0,
                };
                let mut result = null_mut();
                // SAFETY: Input slice and output slot are valid for the call.
                let status =
                    unsafe { yivacy_dictionary_compile_sources(&slice, 1, 0, &mut result) };
                if result.is_null() {
                    return (status, None, None);
                }
                // SAFETY: `result` is a non-null handle owned by this test.
                let (image, report) = unsafe {
                    let view = &*yivacy_dict_compile_result_view(result);
                    let image = if view.image_data.is_null() {
                        assert_eq!(view.image_len, 0);
                        None
                    } else {
                        Some(std::slice::from_raw_parts(view.image_data, view.image_len).to_vec())
                    };
                    let report = CStr::from_ptr(view.report_json).to_str().unwrap();
                    assert_eq!(report.len(), view.report_json_len);
                    let report: serde_json::Value = serde_json::from_str(report).unwrap();
                    yivacy_dict_compile_result_destroy(result);
                    (image, report)
                };
                (status, image, Some(report))
            };
            let (status, image, report) = compile(valid_source.as_bytes());
            assert_eq!(status, YIVACY_OK);
            let image = image.unwrap();
            let report = report.unwrap();
            assert_eq!(report["manifest"]["total_rows"], 1);
            assert_eq!(report["warning_count"], 1);
            assert_eq!(report["manifest"]["warnings"], serde_json::json!([]));
            // SAFETY: The image byte slice remains valid for the call.
            assert_eq!(
                unsafe { yivacy_dictionary_validate(image.as_ptr(), image.len()) },
                YIVACY_OK
            );
            let in_memory =
                yivacy_dict::importer::build_source("test.dict.yaml", valid_source.as_bytes())
                    .unwrap();
            assert_eq!(in_memory.dictionary.to_image_bytes(), image);
            assert_eq!(
                in_memory.manifest.source_digest,
                yivacy_dict::importer::sources_digest([
                    yivacy_dict::importer::DictionarySourceInput {
                        file: "test.dict.yaml",
                        bytes: valid_source.as_bytes(),
                        modified_unix_nanos: 0,
                    }
                ])
            );
            let invalid_source = format!("{header}test");
            let (status, image, report) = compile(invalid_source.as_bytes());
            assert_eq!(status, ErrorCode::Parse.as_u32());
            assert!(image.is_none());
            let report = report.unwrap();
            assert_eq!(report["error_count"], 1);
            assert_eq!(report["errors"][0]["line"], 5);
        }
        unsafe extern "C" fn fixed_clock(
            user_data: *mut c_void,
            out_time: *mut YivacyLocalDateTime,
        ) -> bool {
            if out_time.is_null() {
                return false;
            }
            let year = if user_data.is_null() {
                2026
            } else {
                // SAFETY: Tests pass a pointer to an `i32` year value.
                unsafe { *user_data.cast::<i32>() }
            };
            // SAFETY: `out_time` is non-null and writable.
            unsafe {
                *out_time = YivacyLocalDateTime {
                    year,
                    month: 12,
                    day: 6,
                    weekday: 0,
                    hour: 9,
                    minute: 30,
                    second: 15,
                    utc_offset_minutes: 480,
                    unix_seconds: 1_796_520_615,
                };
            }
            true
        }
        fn default_open_options() -> YivacyEngineOpenOptions {
            let mut opts = std::mem::MaybeUninit::<YivacyEngineOpenOptions>::uninit();
            // SAFETY: `opts` is writable storage initialized by the init function.
            unsafe {
                yivacy_engine_open_options_init(opts.as_mut_ptr());
                opts.assume_init()
            }
        }
        unsafe extern "C" fn release_boxed_vec(user_data: *mut c_void) {
            if user_data.is_null() {
                return;
            }
            // SAFETY: `user_data` comes from `Box::into_raw(Box::new((Vec<u8>, counter)))`.
            let boxed = unsafe { Box::from_raw(user_data.cast::<(Vec<u8>, *const AtomicU64)>()) };
            if !boxed.1.is_null() {
                // SAFETY: The counter outlives the engine and failure path in the test.
                unsafe {
                    (*boxed.1).fetch_add(1, Ordering::SeqCst);
                }
            }
        }
        fn bytes_view(data: &[u8]) -> YivacyBytesView {
            YivacyBytesView {
                data: data.as_ptr(),
                len: data.len(),
                release: None,
                user_data: null_mut(),
            }
        }
        fn ok(code: u32) {
            assert_eq!(code, YIVACY_OK);
        }
        fn tracked_bytes(bytes: Vec<u8>, released: &AtomicU64) -> YivacyBytesView {
            let boxed = Box::new((bytes, released as *const AtomicU64));
            let (data, len) = (boxed.0.as_ptr(), boxed.0.len());
            YivacyBytesView {
                data,
                len,
                release: Some(release_boxed_vec),
                user_data: Box::into_raw(boxed).cast(),
            }
        }
        fn open_test_engine(
            dict_bytes: &[u8],
            clock: bool,
            year_ctx: *mut i32,
            store: *const YivacyLearningStore,
        ) -> *mut YivacyEngine {
            let mut opts = default_open_options();
            opts.dictionary = bytes_view(dict_bytes);
            opts.learning_store = store;
            if clock {
                opts.clock_fn = Some(fixed_clock);
                opts.clock_user_data = year_ctx.cast();
            }
            let mut engine = null_mut();
            let mut stage = 99;
            // SAFETY: Valid initialized options and writable output pointers.
            unsafe {
                ok(yivacy_engine_open(&opts, &mut engine, &mut stage));
            }
            assert_eq!(stage, YIVACY_OPEN_STAGE_NONE);
            assert!(!engine.is_null());
            engine
        }
        fn close_session(engine: *mut YivacyEngine, session: *mut YivacySession) {
            // SAFETY: Both handles are uniquely owned and no snapshots remain.
            unsafe {
                yivacy_session_destroy(session);
                yivacy_engine_destroy(engine);
            }
        }
        #[cfg(feature = "user-learning")]
        fn close_learning_handles(
            store: *mut YivacyLearningStore,
            engine: *mut YivacyEngine,
            session: *mut YivacySession,
        ) {
            // SAFETY: All handles are uniquely owned and no snapshots remain.
            unsafe {
                yivacy_session_destroy(session);
                yivacy_engine_destroy(engine);
                yivacy_learning_store_destroy(store);
            }
        }
        #[cfg(feature = "user-learning")]
        fn take_buffer_bytes(buffer: *mut YivacyBuffer) -> Vec<u8> {
            // SAFETY: `buffer` is valid and owned; its view lives until destruction below.
            let view = unsafe { &*yivacy_buffer_view(buffer) };
            // SAFETY: `view.data` covers `view.len` readable bytes.
            let bytes = unsafe { std::slice::from_raw_parts(view.data, view.len) }.to_vec();
            // SAFETY: `buffer` is uniquely owned by this helper.
            unsafe {
                yivacy_buffer_destroy(buffer);
            }
            bytes
        }
        #[cfg(feature = "user-learning")]
        fn export_bytes(store: *const YivacyLearningStore) -> Vec<u8> {
            let mut buffer = null_mut();
            // SAFETY: Valid store and writable output slot.
            unsafe {
                ok(yivacy_learning_store_export_json(store, &mut buffer));
            }
            assert!(!buffer.is_null());
            take_buffer_bytes(buffer)
        }
        #[cfg(feature = "user-learning")]
        fn list_frequency(
            store: *const YivacyLearningStore,
            sort: u32,
            search: *const std::ffi::c_char,
        ) -> serde_json::Value {
            let mut buffer = null_mut();
            // SAFETY: Valid store, nullable search, and writable output slot.
            unsafe {
                ok(yivacy_learning_store_list_entries(
                    store,
                    YIVACY_USER_CLEAR_FREQUENCY,
                    0,
                    20,
                    sort,
                    search,
                    &mut buffer,
                ));
            }
            assert!(!buffer.is_null());
            serde_json::from_slice(&take_buffer_bytes(buffer)).unwrap()
        }
        #[cfg(feature = "user-learning")]
        fn list_overrides(store: *const YivacyLearningStore) -> serde_json::Value {
            let mut buffer = null_mut();
            // SAFETY: Valid store and writable output slot.
            unsafe {
                ok(yivacy_learning_store_list_overrides(
                    store, 0, 20, &mut buffer,
                ));
            }
            assert!(!buffer.is_null());
            serde_json::from_slice(&take_buffer_bytes(buffer)).unwrap()
        }
        #[test]
        fn versions_and_engine_open_validation_work() {
            // SAFETY: Static version string returned by FFI.
            let ver = unsafe { CStr::from_ptr(yivacy_ffi_engine_version()) }
                .to_str()
                .unwrap();
            assert_eq!(ver, yivacy_engine::VERSION);
            // SAFETY: Every handle below is created and destroyed in this test; all output slots
            unsafe {
                let mut opts = default_open_options();
                let mut engine = null_mut();
                let mut stage = 0;
                opts.struct_size = 1;
                assert_eq!(
                    yivacy_engine_open(&opts, &mut engine, &mut stage),
                    ErrorCode::InvalidInput.as_u32()
                );
                assert!(engine.is_null());
                let released = AtomicU64::new(0);
                opts = default_open_options();
                opts.dictionary = tracked_bytes(b"bad".to_vec(), &released);
                assert_eq!(
                    yivacy_engine_open(&opts, &mut engine, &mut stage),
                    ErrorCode::CorruptPack.as_u32()
                );
                assert_eq!(stage, YIVACY_OPEN_STAGE_DICTIONARY);
                assert_eq!(released.load(Ordering::SeqCst), 1);
                let dict_released = AtomicU64::new(0);
                opts = default_open_options();
                opts.dictionary = tracked_bytes(test_dictionary_bytes(), &dict_released);
                let bad_params = CString::new("{invalid").unwrap();
                opts.parameters_json = bad_params.as_ptr();
                assert_eq!(
                    yivacy_engine_open(&opts, &mut engine, &mut stage),
                    ErrorCode::Parse.as_u32()
                );
                assert_eq!(stage, YIVACY_OPEN_STAGE_PARAMETERS);
                assert_eq!(dict_released.load(Ordering::SeqCst), 1);
                let retained = AtomicU64::new(0);
                opts = default_open_options();
                opts.dictionary = tracked_bytes(test_dictionary_bytes(), &retained);
                ok(yivacy_engine_open(&opts, &mut engine, &mut stage));
                assert_eq!(retained.load(Ordering::SeqCst), 0);
                assert_eq!(yivacy_engine_dictionary_size(engine), 4);
                yivacy_engine_destroy(engine);
                assert_eq!(retained.load(Ordering::SeqCst), 1);
                opts = default_open_options();
                engine = null_mut();
                ok(yivacy_engine_open(&opts, &mut engine, &mut stage));
                assert_eq!(yivacy_engine_dictionary_size(engine), 0);
                yivacy_engine_destroy(engine);
                #[cfg(not(feature = "neural-reranker"))]
                {
                    let dict_bytes = test_dictionary_bytes();
                    let mut opts = default_open_options();
                    opts.dictionary = bytes_view(&dict_bytes);
                    opts.reranker_onnx = bytes_view(b"dummy");
                    opts.reranker_tokenizer = opts.reranker_onnx;
                    opts.reranker_weights = opts.reranker_onnx;
                    let mut engine = null_mut();
                    let mut stage = YIVACY_OPEN_STAGE_NONE;
                    assert_eq!(
                        yivacy_engine_open(&opts, &mut engine, &mut stage),
                        ErrorCode::UnsupportedPack.as_u32()
                    );
                    assert_eq!(stage, YIVACY_OPEN_STAGE_RERANKER);
                    assert!(engine.is_null());
                }
            }
        }
        #[test]
        fn session_editing_utf8_cursor_partial_selection_and_commit_work() {
            let dict_bytes = test_dictionary_bytes();
            let engine = open_test_engine(&dict_bytes, false, null_mut(), null());
            // SAFETY: Valid engine/session handles and snapshot outputs created and destroyed here.
            unsafe {
                let mut session = null_mut();
                ok(yivacy_session_new(engine, &mut session));
                let input = CString::new("nihaoshijie").unwrap();
                let mut snap = null_mut();
                ok(yivacy_session_edit_insert_text(
                    session,
                    input.as_ptr(),
                    &mut snap,
                ));
                let view = &*yivacy_snapshot_view(snap);
                assert_eq!(view.status, YIVACY_SNAPSHOT_STATUS_COMPOSING);
                assert!(!view.candidates_current);
                assert_eq!((view.cursor_utf16, view.cursor_utf8_bytes), (11, 11));
                yivacy_snapshot_destroy(snap);
                ok(yivacy_session_refresh_candidates(session, &mut snap));
                let view = &*yivacy_snapshot_view(snap);
                assert_eq!(view.status, YIVACY_SNAPSHOT_STATUS_CANDIDATE_VISIBLE);
                assert!(view.candidates_current);
                assert!(view.candidate_count >= 2);
                let cands = std::slice::from_raw_parts(view.candidates, view.candidate_count);
                let partial_id = cands
                    .iter()
                    .find(|c| CStr::from_ptr(c.text).to_str().unwrap() == "你好")
                    .expect("partial candidate 你好 should exist")
                    .id;
                yivacy_snapshot_destroy(snap);
                ok(yivacy_session_select_candidate_deferred(
                    session,
                    partial_id,
                    &mut snap,
                ));
                let view = &*yivacy_snapshot_view(snap);
                let preedit = CStr::from_ptr(view.preedit).to_str().unwrap();
                assert_eq!(preedit, "你好shijie");
                assert_eq!(view.cursor_utf16, 8);
                assert_eq!(view.cursor_utf8_bytes, "你好shijie".len());
                assert!(!view.committed.has_commit);
                yivacy_snapshot_destroy(snap);
                ok(yivacy_session_refresh_candidates(session, &mut snap));
                yivacy_snapshot_destroy(snap);
                ok(yivacy_session_commit(session, &mut snap));
                let view = &*yivacy_snapshot_view(snap);
                assert!(view.committed.has_commit);
                assert_eq!(
                    CStr::from_ptr(view.committed.text).to_str().unwrap(),
                    "你好世界"
                );
                assert_eq!(view.status, YIVACY_SNAPSHOT_STATUS_IDLE);
                yivacy_snapshot_destroy(snap);
                close_session(engine, session);
            }
        }
        #[test]
        fn async_query_cancellation_and_thread_affinity_work() {
            let dict_bytes = test_dictionary_bytes();
            let engine = open_test_engine(&dict_bytes, false, null_mut(), null());
            let mut session = null_mut();
            // SAFETY: Valid engine and writable out pointer.
            unsafe {
                ok(yivacy_session_new(engine, &mut session));
            }
            let session_addr = session as usize;
            let cross_thread_code = std::thread::spawn(move || {
                // SAFETY: Deliberately testing cross-thread rejection while the handle stays alive.
                unsafe {
                    yivacy_session_edit_char(
                        session_addr as *mut YivacySession,
                        'n' as u32,
                        null_mut(),
                    )
                }
            })
            .join()
            .unwrap();
            assert_eq!(cross_thread_code, ErrorCode::InvalidHandle.as_u32());
            let nihao = CString::new("ihao").unwrap();
            let mut query = null_mut();
            // SAFETY: Valid session, UTF-8 string, and writable out pointers.
            unsafe {
                ok(yivacy_session_edit_char(session, 'n' as u32, null_mut()));
                ok(yivacy_session_edit_insert_text(
                    session,
                    nihao.as_ptr(),
                    null_mut(),
                ));
                ok(yivacy_session_prepare_query(session, &mut query));
            }
            assert!(!query.is_null());
            let query_addr = query as usize;
            let result_addr = std::thread::spawn(move || {
                let mut result = null_mut();
                // SAFETY: `query` ownership transfers to `yivacy_query_run`.
                let code = unsafe {
                    yivacy_query_run(query_addr as *mut YivacyCandidateQuery, &mut result)
                };
                ok(code);
                assert!(!result.is_null());
                result as usize
            })
            .join()
            .unwrap();
            let mut applied = false;
            let mut snap = null_mut();
            // SAFETY: `result` ownership transfers to apply; session and output pointers are valid.
            unsafe {
                ok(yivacy_session_apply_query(
                    session,
                    result_addr as *mut YivacyCandidateQueryResult,
                    &mut applied,
                    &mut snap,
                ));
            }
            assert!(applied);
            assert!(!snap.is_null());
            // SAFETY: Valid snapshot pointer.
            unsafe {
                let view = &*yivacy_snapshot_view(snap);
                assert_eq!(view.status, YIVACY_SNAPSHOT_STATUS_CANDIDATE_VISIBLE);
                assert!(view.candidates_current);
                yivacy_snapshot_destroy(snap);
            }
            let mut stale_query = null_mut();
            let mut stale_result = null_mut();
            let mut stale_applied = true;
            let mut stale_snap = null_mut();
            // SAFETY: All handles are valid and owned by this test.
            unsafe {
                ok(yivacy_session_prepare_query(session, &mut stale_query));
                ok(yivacy_query_run(stale_query, &mut stale_result));
                ok(yivacy_session_edit_backspace(session, null_mut()));
                ok(yivacy_session_apply_query(
                    session,
                    stale_result,
                    &mut stale_applied,
                    &mut stale_snap,
                ));
            }
            assert!(!stale_applied);
            assert!(stale_snap.is_null());
            close_session(engine, session);
        }
        #[test]
        fn clock_callback_powers_time_mode() {
            let dict_bytes = test_dictionary_bytes();
            let mut year = 2027i32;
            let engine = open_test_engine(&dict_bytes, true, &mut year, null());
            let mut session = null_mut();
            // SAFETY: All handles, strings, and snapshot outputs stay live for each call below.
            unsafe {
                ok(yivacy_session_new(engine, &mut session));
                let cmd = CString::new("uusj").unwrap();
                ok(yivacy_session_edit_insert_text(
                    session,
                    cmd.as_ptr(),
                    null_mut(),
                ));
                let mut snap = null_mut();
                ok(yivacy_session_refresh_candidates(session, &mut snap));
                let view = &*yivacy_snapshot_view(snap);
                assert!(view.candidate_count > 0);
                let cands =
                    std::slice::from_raw_parts(view.candidates, view.candidate_count);
                assert!(cands.iter().any(|c| CStr::from_ptr(c.text)
                    .to_str()
                    .unwrap()
                    .contains("2027")));
                let ctx_text = CString::new("我们今天去").unwrap();
                ok(yivacy_session_set_left_context(session, ctx_text.as_ptr()));
                let mut cleared = null_mut();
                ok(yivacy_session_cancel(session, &mut cleared));
                assert!((*yivacy_snapshot_view(cleared)).candidates_changed);
                yivacy_snapshot_destroy(cleared);
                ok(yivacy_session_reset(session, &mut cleared));
                assert!(!(*yivacy_snapshot_view(cleared)).candidates_changed);
                yivacy_snapshot_destroy(cleared);
                yivacy_snapshot_destroy(snap);
                close_session(engine, session);
            }
        }
        #[cfg(feature = "user-learning")]
        #[test]
        fn learning_store_lifecycle_queries_export_merge_and_clear_work() {
            let dir = TempDir::new("learning-store");
            let dict_bytes = test_dictionary_bytes();
            let db_path = CString::new(dir.0.join("user.db").to_str().unwrap()).unwrap();
            let mut store = null_mut();
            let mut session = null_mut();
            // SAFETY: All FFI handles, strings, buffers, and view pointers are live and valid below.
            unsafe {
                ok(yivacy_learning_store_open(db_path.as_ptr(), &mut store));
                let engine = open_test_engine(&dict_bytes, false, null_mut(), store);
                ok(yivacy_session_new(engine, &mut session));
                for code in ["shijie", "nihao", "nihao"] {
                    let input = CString::new(code).unwrap();
                    ok(yivacy_session_edit_insert_text(
                        session,
                        input.as_ptr(),
                        null_mut(),
                    ));
                    ok(yivacy_session_refresh_candidates(session, null_mut()));
                    ok(yivacy_session_commit(session, null_mut()));
                }
                ok(yivacy_learning_store_flush(store));
                let texts = |sort: u32, search: *const std::ffi::c_char| -> (String, u64) {
                    let page = list_frequency(store, sort, search);
                    let rows = page["entries"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|row| row["text"].as_str().unwrap())
                        .collect::<Vec<_>>()
                        .join(",");
                    (rows, page["total_count"].as_u64().unwrap())
                };
                assert_eq!(
                    texts(YIVACY_USER_SORT_INSERTION, null()),
                    ("世界,你好".to_owned(), 2)
                );
                assert_eq!(
                    texts(YIVACY_USER_SORT_ALPHABETICAL, null()),
                    ("你好,世界".to_owned(), 2)
                );
                assert_eq!(
                    texts(YIVACY_USER_SORT_FREQUENCY, null()),
                    ("你好,世界".to_owned(), 2)
                );
                let code_needle = CString::new("  SHI  ").unwrap();
                assert_eq!(
                    texts(YIVACY_USER_SORT_ALPHABETICAL, code_needle.as_ptr()),
                    ("世界".to_owned(), 1)
                );
                let text_needle = CString::new("你").unwrap();
                assert_eq!(
                    texts(YIVACY_USER_SORT_ALPHABETICAL, text_needle.as_ptr()),
                    ("你好".to_owned(), 1)
                );
                let missing_needle = CString::new("zzz").unwrap();
                assert_eq!(
                    texts(YIVACY_USER_SORT_ALPHABETICAL, missing_needle.as_ptr()),
                    (String::new(), 0)
                );
                let mut bad_buf = null_mut();
                assert_eq!(
                    yivacy_learning_store_list_entries(
                        store,
                        YIVACY_USER_CLEAR_FREQUENCY,
                        0,
                        8,
                        99,
                        null(),
                        &mut bad_buf,
                    ),
                    ErrorCode::InvalidInput.as_u32()
                );
                assert!(bad_buf.is_null());
                let page = list_frequency(store, YIVACY_USER_SORT_ALPHABETICAL, null());
                let entry_code = CString::new("nihao").unwrap();
                let entry_text = CString::new("你好").unwrap();
                let delete = |rows: &mut u64| {
                    ok(yivacy_learning_store_delete_entry(
                        store,
                        entry_code.as_ptr(),
                        entry_text.as_ptr(),
                        rows,
                    ));
                };
                let mut missing_rows = 7u64;
                delete(&mut missing_rows);
                assert_eq!(missing_rows, 0);
                let permanent = r#"{"entries":[{"layer":"permanent","code":"nihao","text":"你好","reading":["ni","hao"],"frequency":3,"effective_frequency":3.0,"source":null}],"context_bigrams":[{"previous_word":"你","next_word":"好","frequency":3,"effective_frequency":3.0}],"overrides":[]}"#.as_bytes();
                let merge = |bytes: &[u8]| {
                    ok(yivacy_learning_store_merge_json(
                        store,
                        bytes.as_ptr(),
                        bytes.len(),
                    ));
                };
                merge(permanent);
                let mut deleted_rows = 0u64;
                delete(&mut deleted_rows);
                assert_eq!(deleted_rows, 1);
                let mut repeated_rows = 7u64;
                delete(&mut repeated_rows);
                assert_eq!(repeated_rows, 0);
                assert_eq!(
                    list_frequency(store, YIVACY_USER_SORT_ALPHABETICAL, null()),
                    page
                );
                merge(permanent);
                ok(yivacy_learning_store_set_override(
                    store,
                    entry_code.as_ptr(),
                    entry_text.as_ptr(),
                    YIVACY_CANDIDATE_OVERRIDE_PINNED,
                ));
                ok(yivacy_learning_store_flush(store));
                let exported_bytes = export_bytes(store);
                let read_export = || -> serde_json::Value {
                    serde_json::from_slice(&export_bytes(store)).unwrap()
                };
                let exported: serde_json::Value = serde_json::from_slice(&exported_bytes).unwrap();
                assert_eq!(exported["entries"].as_array().unwrap().len(), 3);
                assert_eq!(exported["overrides"].as_array().unwrap().len(), 1);
                assert_eq!(exported["overrides"][0]["kind"], "pinned");
                ok(yivacy_learning_store_clear(
                    store,
                    YIVACY_USER_CLEAR_CONTEXT_BIGRAM,
                ));
                let after_clear = read_export();
                assert_eq!(after_clear["context_bigrams"], serde_json::json!([]));
                assert_eq!(after_clear["entries"].as_array().unwrap().len(), 3);
                assert_eq!(after_clear["overrides"].as_array().unwrap().len(), 1);
                ok(yivacy_learning_store_clear(store, YIVACY_USER_CLEAR_ALL));
                let empty = read_export();
                assert_eq!(empty["entries"], serde_json::json!([]));
                assert_eq!(empty["overrides"], serde_json::json!([]));
                merge(&exported_bytes);
                let restored = read_export();
                let restored_entries = restored["entries"].as_array().unwrap();
                assert_eq!(restored_entries.len(), 3);
                assert!(restored_entries
                    .iter()
                    .any(|row| row["layer"] == "frequency" && row["text"] == "世界"));
                assert!(restored_entries
                    .iter()
                    .any(|row| row["layer"] == "frequency" && row["text"] == "你好"));
                assert!(restored_entries
                    .iter()
                    .any(|row| row["layer"] == "permanent" && row["text"] == "你好"));
                assert_eq!(restored["overrides"], exported["overrides"]);
                assert_eq!(restored["context_bigrams"], exported["context_bigrams"]);
                let overrides = list_overrides(store);
                assert_eq!(
                    (
                        overrides["total_count"].as_u64(),
                        overrides["entries"][0]["code"].as_str(),
                        overrides["entries"][0]["text"].as_str(),
                        overrides["entries"][0]["kind"].as_str(),
                    ),
                    (Some(1), Some("nihao"), Some("你好"), Some("pinned"))
                );
                close_learning_handles(store, engine, session);
            }
        }
        #[cfg(feature = "neural-reranker")]
        fn open_test_engine_with_reranker(
            dict_bytes: &[u8],
            store: *const YivacyLearningStore,
        ) -> *mut YivacyEngine {
            let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
            let dir = root.join("assets/reranker");
            let dylib = std::env::var_os("ORT_DYLIB_PATH")
                .map(PathBuf::from)
                .filter(|path| path.is_file())
                .or_else(|| {
                    let staged = root.join("build/onnxruntime/onnxruntime.dll");
                    staged.is_file().then_some(staged)
                });
            let dylib = dylib.map(|path| CString::new(path.to_str().unwrap()).unwrap());
            let onnx = std::fs::read(dir.join("yivacyime_lm_v6.int8.onnx")).unwrap();
            let tokenizer = std::fs::read(dir.join("tokenizer.json")).unwrap();
            let weights = std::fs::read(root.join("tests/fixtures/reranker-linear.json")).unwrap();
            let mut opts = default_open_options();
            opts.dictionary = bytes_view(dict_bytes);
            opts.learning_store = store;
            opts.reranker_onnx = bytes_view(&onnx);
            opts.reranker_tokenizer = bytes_view(&tokenizer);
            opts.reranker_weights = bytes_view(&weights);
            opts.ort_dylib_path = dylib.as_ref().map_or(null(), |path| path.as_ptr());
            let mut engine = null_mut();
            let mut stage = 99;
            // SAFETY: Valid initialized options and writable output pointers.
            let code = unsafe { yivacy_engine_open(&opts, &mut engine, &mut stage) };
            assert_eq!(code, YIVACY_OK);
            assert_eq!(stage, YIVACY_OPEN_STAGE_NONE);
            assert!(!engine.is_null());
            engine
        }
        #[test]
        fn prediction_round_trips_fuses_sources_and_rejects_invalid_arguments() {
            let dict_bytes = test_dictionary_bytes();
            let engine = open_test_engine(&dict_bytes, false, null_mut(), null());
            let context = CString::new("今天天气").unwrap();
            // SAFETY: Valid engine, strings, and writable output slots; no handle escapes below.
            unsafe {
                assert_eq!(
                    yivacy_engine_predict_next(engine, null(), 4, null_mut()),
                    ErrorCode::InvalidInput.as_u32()
                );
                let mut prediction = std::ptr::dangling_mut::<YivacyPrediction>();
                assert_eq!(
                    yivacy_engine_predict_next(null(), null(), 4, &mut prediction),
                    ErrorCode::InvalidHandle.as_u32()
                );
                assert!(prediction.is_null());
                let invalid = CString::new([0x80u8]).unwrap();
                prediction = std::ptr::dangling_mut::<YivacyPrediction>();
                assert_eq!(
                    yivacy_engine_predict_next(engine, invalid.as_ptr(), 4, &mut prediction),
                    ErrorCode::InvalidInput.as_u32()
                );
                assert!(prediction.is_null());
                prediction = std::ptr::dangling_mut::<YivacyPrediction>();
                assert_eq!(
                    yivacy_engine_predict_next(engine, context.as_ptr(), 4, &mut prediction),
                    ErrorCode::UnsupportedPack.as_u32()
                );
                assert!(prediction.is_null());
                assert!(yivacy_prediction_view(null()).is_null());
                yivacy_prediction_destroy(null_mut());
                yivacy_engine_destroy(engine);
            }
            #[cfg(feature = "neural-reranker")]
            {
                let model = open_test_engine_with_reranker(&dict_bytes, null());
                let mut prediction = null_mut();
                let mut empty = null_mut();
                let mut bare = null_mut();
                // SAFETY: Valid model/context/output pointers and handles created and destroyed here.
                unsafe {
                    ok(yivacy_engine_predict_next(
                        model,
                        context.as_ptr(),
                        5,
                        &mut prediction,
                    ));
                    let list = &*yivacy_prediction_view(prediction);
                    assert!(list.count > 0 && list.count <= 5);
                    let views =
                        std::slice::from_raw_parts(list.predictions, list.count);
                    let logits: Vec<f32> = views
                        .iter()
                        .map(|view| {
                            let text = CStr::from_ptr(view.text).to_str().unwrap();
                            assert_eq!(text.chars().count(), 1);
                            view.logit
                        })
                        .collect();
                    assert!(logits.windows(2).all(|pair| pair[0] >= pair[1]));
                    yivacy_prediction_destroy(prediction);
                    ok(yivacy_engine_predict_next(
                        model,
                        context.as_ptr(),
                        0,
                        &mut empty,
                    ));
                    let list = &*yivacy_prediction_view(empty);
                    assert_eq!(list.count, 0);
                    assert!(list.predictions.is_null());
                    yivacy_prediction_destroy(empty);
                    ok(yivacy_engine_predict_next(model, null(), 3, &mut bare));
                    assert_eq!((*yivacy_prediction_view(bare)).count, 3);
                    yivacy_prediction_destroy(bare);
                    yivacy_engine_destroy(model);
                }
            }
            #[cfg(feature = "user-learning")]
            {
                let dir = TempDir::new("prediction");
                let path = CString::new(dir.0.join("user.db").to_str().unwrap()).unwrap();
                let dict = test_dictionary_bytes();
                let mut store = null_mut();
                // SAFETY: Valid path and writable out store.
                unsafe {
                    ok(yivacy_learning_store_open(path.as_ptr(), &mut store));
                }
                let predict = |engine: *const YivacyEngine| -> Vec<(String, f32)> {
                    let mut handle = null_mut();
                    // SAFETY: Caller passes a live engine; row views are copied before destruction.
                    unsafe {
                        ok(yivacy_engine_predict_next(
                            engine,
                            c"今天天气".as_ptr(),
                            3,
                            &mut handle,
                        ));
                        let list = &*yivacy_prediction_view(handle);
                        assert!(list.count >= 2);
                        let rows = std::slice::from_raw_parts(list.predictions, list.count)
                            .iter()
                            .map(|row| {
                                (
                                    CStr::from_ptr(row.text).to_str().unwrap().to_owned(),
                                    row.logit,
                                )
                            })
                            .collect::<Vec<_>>();
                        yivacy_prediction_destroy(handle);
                        rows
                    }
                };
                #[cfg(feature = "neural-reranker")]
                let model = open_test_engine_with_reranker(&dict, store);
                #[cfg(feature = "neural-reranker")]
                let (character, original) = predict(model)[1].clone();
                #[cfg(not(feature = "neural-reranker"))]
                let character = String::from("很");
                let word = format!("{character}好");
                let data = serde_json::to_vec(&serde_json::json!({
                    "entries": [{"layer":"frequency", "code":"wo", "text":"我", "reading":["wo"],
                        "frequency":10000, "effective_frequency":10000, "source":"dictionary"}],
                    "context_bigrams": [
                        {"previous_word":"天气", "next_word":character, "frequency":10, "effective_frequency":10},
                        {"previous_word":"天气", "next_word":word, "frequency":5, "effective_frequency":5}
                    ]
                }))
                .unwrap();
                // SAFETY: The store and JSON bytes are live throughout the merge.
                unsafe {
                    ok(yivacy_learning_store_merge_json(
                        store,
                        data.as_ptr(),
                        data.len(),
                    ));
                }
                let learned_engine = open_test_engine(&dict, false, null_mut(), store);
                let learned = predict(learned_engine);
                assert_eq!(learned.len(), 2);
                assert_eq!(learned[1].0, word);
                #[cfg(feature = "neural-reranker")]
                {
                    let fused = predict(model);
                    assert_eq!(fused[0].0, character);
                    assert!(fused[0].1 > original);
                    assert_eq!(fused[1].0, word);
                    // SAFETY: Release the model engine once after its last use.
                    unsafe {
                        yivacy_engine_destroy(model);
                    }
                }
                // SAFETY: Remaining handles are owned by this test.
                unsafe {
                    yivacy_engine_destroy(learned_engine);
                    yivacy_learning_store_destroy(store);
                }
            }
        }
        #[cfg(feature = "user-learning")]
        fn open_learning_session(
            dir: &TempDir,
            dict_bytes: &[u8],
        ) -> (*mut YivacyLearningStore, *mut YivacyEngine, *mut YivacySession) {
            let db_path = CString::new(dir.0.join("user.db").to_str().unwrap()).unwrap();
            let mut store = null_mut();
            // SAFETY: Valid path and writable out store.
            assert_eq!(
                unsafe { yivacy_learning_store_open(db_path.as_ptr(), &mut store) },
                YIVACY_OK
            );
            let engine = open_test_engine(dict_bytes, false, null_mut(), store);
            let mut session = null_mut();
            // SAFETY: Valid engine and out session.
            assert_eq!(unsafe { yivacy_session_new(engine, &mut session) }, YIVACY_OK);
            (store, engine, session)
        }
        #[cfg(feature = "user-learning")]
        fn find_nihao(snap: *const YivacySnapshot) -> u32 {
            // SAFETY: `snap` is a valid snapshot for the duration of the call.
            let view = unsafe { &*yivacy_snapshot_view(snap) };
            // SAFETY: `candidates` has `candidate_count` elements.
            let candidates =
                unsafe { std::slice::from_raw_parts(view.candidates, view.candidate_count) };
            candidates
                .iter()
                .find(|candidate| {
                    // SAFETY: Candidate text is NUL-terminated for the snapshot lifetime.
                    unsafe { CStr::from_ptr(candidate.text) }.to_bytes() == "你好".as_bytes()
                })
                .map(|candidate| candidate.id)
                .expect("nihao should recall 你好")
        }
        #[cfg(feature = "user-learning")]
        fn prepare_nihao_candidate(session: *mut YivacySession) -> u32 {
            let input = CString::new("nihao").unwrap();
            // SAFETY: Valid session and C string.
            assert_eq!(
                unsafe { yivacy_session_edit_insert_text(session, input.as_ptr(), null_mut()) },
                YIVACY_OK
            );
            let mut snap = null_mut();
            // SAFETY: Valid session and writable out snapshot.
            assert_eq!(
                unsafe { yivacy_session_refresh_candidates(session, &mut snap) },
                YIVACY_OK
            );
            // SAFETY: The refreshed snapshot remains valid until it is destroyed below.
            let candidate_id = find_nihao(snap);
            // SAFETY: Destroy snapshot before reuse.
            unsafe {
                yivacy_snapshot_destroy(snap);
            }
            candidate_id
        }
        #[test]
        fn candidate_actions_reject_corrections_and_update_pinned_and_frequency_state() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("北", ["bei"], 1_000),
                DictionaryEntry::from_syllables("京", ["jing"], 1_000),
                DictionaryEntry::from_syllables("北京", ["bei", "jing"], 2_000),
            ]);
            let dict_bytes = dict.to_image_bytes().to_vec();
            let engine = open_test_engine(&dict_bytes, false, null_mut(), null());
            let mut session = null_mut();
            // SAFETY: Valid handles, strings, snapshot views, and output slots stay live below.
            unsafe {
                ok(yivacy_session_new(engine, &mut session));
                let input = CString::new("bejiing").unwrap();
                let mut snap = null_mut();
                ok(yivacy_session_edit_insert_text(
                    session,
                    input.as_ptr(),
                    &mut snap,
                ));
                yivacy_snapshot_destroy(snap);
                ok(yivacy_session_refresh_candidates(session, &mut snap));
                let correction_id = {
                    let view = &*yivacy_snapshot_view(snap);
                    let cands = std::slice::from_raw_parts(view.candidates, view.candidate_count);
                    cands
                        .iter()
                        .find(|c| c.attributes_mask & YIVACY_CANDIDATE_ATTR_CORRECTION != 0)
                        .map(|c| c.id)
                        .expect("transposed input should produce a correction candidate")
                };
                yivacy_snapshot_destroy(snap);
                let mut result = null_mut();
                assert_eq!(
                    yivacy_session_candidate_action(
                        session,
                        correction_id,
                        YIVACY_CANDIDATE_ACTION_BLOCK,
                        &mut result,
                    ),
                    ErrorCode::InvalidInput.as_u32()
                );
                assert!(result.is_null());
                close_session(engine, session);
            }
            #[cfg(feature = "user-learning")]
            {
                let dir = TempDir::new("candidate-actions");
                let dict_bytes = test_dictionary_bytes();
                let (store, engine, session) = open_learning_session(&dir, &dict_bytes);
                let candidate_id = prepare_nihao_candidate(session);
                let mut snap = null_mut();
                // SAFETY: Valid handles, strings, snapshot views, and output slots stay live below.
                unsafe {
                    ok(yivacy_session_candidate_action(
                        session,
                        candidate_id,
                        YIVACY_CANDIDATE_ACTION_PIN,
                        null_mut(),
                    ));
                    ok(yivacy_session_refresh_candidates(session, &mut snap));
                    let pinned_id = find_nihao(snap);
                    let view = &*yivacy_snapshot_view(snap);
                    let candidates =
                        std::slice::from_raw_parts(view.candidates, view.candidate_count);
                    assert_eq!(candidates[0].id, pinned_id);
                    assert_ne!(candidates[0].attributes_mask & YIVACY_CANDIDATE_ATTR_PINNED, 0);
                    yivacy_snapshot_destroy(snap);
                    let adjust = |delta: i64| {
                        let mut result = null_mut();
                        ok(yivacy_session_candidate_adjust_count(
                            session,
                            pinned_id,
                            delta,
                            &mut result,
                        ));
                        let view = &*yivacy_candidate_action_result_view(result);
                        assert_eq!(CStr::from_ptr(view.code).to_bytes(), b"nihao");
                        assert_eq!(CStr::from_ptr(view.text).to_bytes(), "你好".as_bytes());
                        assert_eq!(view.deleted_entries, 0);
                        yivacy_candidate_action_result_destroy(result);
                        ok(yivacy_learning_store_flush(store));
                        let search = CString::new("nihao").unwrap();
                        let page = list_frequency(store, YIVACY_USER_SORT_ALPHABETICAL, search.as_ptr());
                        let entries = page["entries"].as_array().unwrap();
                        assert_eq!(entries.len(), 1);
                        assert_eq!(entries[0]["text"], "你好");
                        entries[0]["frequency"].as_u64().unwrap()
                    };
                    assert_eq!(adjust(1), 1);
                    assert_eq!(adjust(-1), 0);
                    close_learning_handles(store, engine, session);
                }
            }
        }
    };
}
