macro_rules! yivacy_tests {
    (snapshot) => {
        use super::*;

        #[test]
        fn embedded_nuls_do_not_truncate_text_or_overwrite_the_next_string() {
            let mut storage = [0u8; 12];
            let mut remaining = storage.as_mut_slice();
            let first = write_cstr(&mut remaining, "\0你\0好");
            let next = write_cstr(&mut remaining, "ni");
            assert!(remaining.is_empty());
            // SAFETY: Both strings occupy distinct NUL-terminated slots in storage.
            unsafe {
                assert_eq!(std::ffi::CStr::from_ptr(first), c"你好");
                assert_eq!(std::ffi::CStr::from_ptr(next), c"ni");
            }
        }
    };
    (prediction) => {
        use super::*;

        #[test]
        fn empty_list_and_embedded_nul_are_distinct() {
            let empty = YivacyPrediction::from_predictions(&[]).unwrap();
            assert!(empty.view.predictions.is_null());
            assert_eq!(empty.view.count, 0);
            let invalid = NextPrediction {
                text: "你\0好".into(),
                logit: 0.0,
            };
            let result = YivacyPrediction::from_predictions(&[invalid]);
            assert!(matches!(result, Err(err) if err.code() == ErrorCode::Internal));
        }
    };
    (ffi) => {
        use super::*;
        use std::ffi::CStr;
        #[cfg(any(feature = "engine", feature = "user-learning", feature = "dict-compiler"))]
        use std::ffi::CString;
        #[cfg(feature = "engine")]
        use std::ffi::c_void;
        #[cfg(any(feature = "engine", feature = "user-learning"))]
        use std::path::PathBuf;
        #[cfg(feature = "engine")]
        use std::ptr::null;
        use std::ptr::null_mut;
        #[cfg(any(feature = "engine", feature = "user-learning"))]
        use std::sync::atomic::{AtomicU64, Ordering};
        #[cfg(feature = "engine")]
        use yivacy_engine::{DictionaryEntry, MemoryDictionary};

        #[cfg(feature = "user-learning")]
        struct TempDir(PathBuf);
        #[cfg(feature = "user-learning")]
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
        #[cfg(feature = "user-learning")]
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        #[cfg(feature = "engine")]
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

        #[cfg(any(feature = "engine", feature = "user-learning", feature = "dict-compiler"))]
        fn ok(code: u32) {
            assert_eq!(code, YIVACY_OK);
        }

        #[cfg(feature = "engine")]
        fn op(kind: u32, arg: i64, text: *const std::ffi::c_char) -> YivacySessionOp {
            YivacySessionOp {
                kind,
                flags: 0,
                arg,
                text,
            }
        }

        #[cfg(feature = "engine")]
        fn op_with_flags(
            kind: u32,
            flags: u32,
            arg: i64,
            text: *const std::ffi::c_char,
        ) -> YivacySessionOp {
            YivacySessionOp {
                kind,
                flags,
                arg,
                text,
            }
        }

        #[cfg(feature = "engine")]
        unsafe fn apply_op(
            session: *mut YivacySession,
            session_op: YivacySessionOp,
            out_snap: *mut *mut YivacySnapshot,
        ) {
            let mode = if session_op.kind == YIVACY_SESSION_OP_REFRESH_CANDIDATES {
                YIVACY_QUERY_SYNC
            } else {
                YIVACY_QUERY_ASYNC
            };
            let mut update = YivacyUpdate::default();
            // SAFETY: Forwarded from test caller. Both returned handles belong to this call.
            unsafe {
                ok(yivacy_session_update(session, &session_op, mode, &mut update));
                yivacy_query_destroy(update.query);
                if out_snap.is_null() {
                    yivacy_snapshot_destroy(update.snapshot);
                } else {
                    out_snap.write(update.snapshot);
                }
            }
        }

        #[cfg(feature = "engine")]
        unsafe fn start_query(session: *mut YivacySession, op: YivacySessionOp) -> *mut YivacyCandidateQuery {
            let mut update = YivacyUpdate::default();
            // SAFETY: Valid operation and live session supplied by the test.
            unsafe {
                ok(yivacy_session_update(session, &op, YIVACY_QUERY_ASYNC, &mut update));
                yivacy_snapshot_destroy(update.snapshot);
            }
            assert!(!update.query.is_null());
            update.query
        }

        #[cfg(feature = "engine")]
        unsafe fn insert_text(
            session: *mut YivacySession,
            text: &str,
            out_snap: *mut *mut YivacySnapshot,
        ) {
            let cstr = CString::new(text).unwrap();
            // SAFETY: `cstr` stays alive across the synchronous call.
            unsafe {
                apply_op(
                    session,
                    op(YIVACY_SESSION_OP_EDIT_INSERT_TEXT, 0, cstr.as_ptr()),
                    out_snap,
                );
            }
        }

        #[cfg(any(feature = "engine", feature = "user-learning", feature = "dict-compiler"))]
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
        fn exec_store(
            store: *const YivacyLearningStore,
            req: &serde_json::Value,
        ) -> serde_json::Value {
            let payload = serde_json::to_vec(req).unwrap();
            let mut buffer = null_mut();
            // SAFETY: Valid store, request bytes, and writable output slot.
            unsafe {
                ok(yivacy_learning_store_exec(
                    store,
                    payload.as_ptr(),
                    payload.len(),
                    &mut buffer,
                ));
            }
            assert!(!buffer.is_null());
            serde_json::from_slice(&take_buffer_bytes(buffer)).unwrap()
        }

        #[cfg(feature = "engine")]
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

        #[cfg(feature = "engine")]
        fn default_open_options() -> YivacyEngineOpenOptions {
            let mut opts = std::mem::MaybeUninit::<YivacyEngineOpenOptions>::uninit();
            // SAFETY: `opts` is writable storage initialized by the init function.
            unsafe {
                yivacy_engine_open_options_init(opts.as_mut_ptr());
                opts.assume_init()
            }
        }

        #[cfg(feature = "engine")]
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

        #[cfg(feature = "engine")]
        fn bytes_view(data: &[u8]) -> YivacyBytesView {
            YivacyBytesView {
                data: data.as_ptr(),
                len: data.len(),
                release: None,
                user_data: null_mut(),
            }
        }

        #[cfg(feature = "engine")]
        fn tracked_bytes(bytes: Vec<u8>, released: &AtomicU64) -> YivacyBytesView {
            let boxed = Box::new((bytes, std::ptr::from_ref::<AtomicU64>(released)));
            let (data, len) = (boxed.0.as_ptr(), boxed.0.len());
            YivacyBytesView {
                data,
                len,
                release: Some(release_boxed_vec),
                user_data: Box::into_raw(boxed).cast(),
            }
        }

        #[cfg(feature = "engine")]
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

        #[cfg(feature = "engine")]
        fn close_session(engine: *mut YivacyEngine, session: *mut YivacySession) {
            // SAFETY: Both handles are uniquely owned and no snapshots remain.
            unsafe {
                yivacy_session_destroy(session);
                yivacy_engine_destroy(engine);
            }
        }

        #[cfg(all(feature = "engine", feature = "user-learning"))]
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

        #[test]
        fn version_and_last_error_message_work() {
            // SAFETY: Static version string returned by FFI.
            let ver = unsafe { CStr::from_ptr(yivacy_ffi_engine_version()) }
                .to_str()
                .unwrap();
            assert_eq!(ver, VERSION);
            // SAFETY: Null learning store open triggers InvalidInput and records last error.
            unsafe {
                let mut store = std::ptr::dangling_mut::<YivacyLearningStore>();
                assert_eq!(
                    yivacy_learning_store_open(std::ptr::null(), &mut store),
                    ErrorCode::InvalidInput.as_u32()
                );
                assert!(store.is_null());
                yivacy_learning_store_destroy(null_mut());
                assert!(yivacy_buffer_view(std::ptr::null()).is_null());
                let msg = CStr::from_ptr(yivacy_last_error_message()).to_str().unwrap();
                assert!(!msg.is_empty());
            }
        }

        #[cfg(feature = "user-learning")]
        #[test]
        fn learning_store_standalone_round_trips() {
            let dir = TempDir::new("learning-standalone");
            let db_path = CString::new(dir.0.join("user.db").to_str().unwrap()).unwrap();
            let mut store = null_mut();
            // SAFETY: Valid path and writable output slot.
            unsafe {
                ok(yivacy_learning_store_open(db_path.as_ptr(), &mut store));
                let stats = exec_store(store, &serde_json::json!({"op": "stats"}));
                assert_eq!(stats["available"], true);
                exec_store(
                    store,
                    &serde_json::json!({
                        "op": "set_override",
                        "code": "nihao",
                        "text": "你好",
                        "kind": "pinned"
                    }),
                );
                let overrides = exec_store(
                    store,
                    &serde_json::json!({"op": "list_overrides", "page_size": 10}),
                );
                assert_eq!(overrides["total_count"], 1);
                ok(yivacy_learning_store_flush(store));
                yivacy_learning_store_destroy(store);
            }
        }

        #[cfg(feature = "dict-compiler")]
        #[test]
        fn compiles_digests_and_validates_dictionary_sources() {
            let header = "---\r\nname: test\r\ncolumns: [text, code, weight]\r\n...\r\n";
            let valid_source = format!("{header}test\ttest\t1\r\ntest\ttest\t2");
            let source_name = CString::new("test.dict.yaml").unwrap();
            let compile = |source_bytes: &[u8], max_warnings: usize, max_errors: usize| {
                let slice = YivacyDictSourceSlice {
                    name: source_name.as_ptr(),
                    bytes: source_bytes.as_ptr(),
                    len: source_bytes.len(),
                    modified_unix_nanos: 0,
                };
                let mut result = null_mut();
                // SAFETY: Input slice and output slot are valid for the call.
                let status = unsafe {
                    yivacy_dictionary_compile_sources(
                        &slice,
                        1,
                        max_warnings,
                        max_errors,
                        &mut result,
                    )
                };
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
            let (status, image, report) = compile(valid_source.as_bytes(), 0, 128);
            assert_eq!(status, YIVACY_OK);
            let image = image.unwrap();
            let report = report.unwrap();
            assert_eq!(report["manifest"]["total_rows"], 1);
            assert_eq!(report["warning_count"], 1);
            assert_eq!(report["manifest"]["warnings"], serde_json::json!([]));
            // SAFETY: Image bytes remain valid for the call.
            assert_eq!(
                unsafe { yivacy_dictionary_validate(image.as_ptr(), image.len()) },
                YIVACY_OK
            );
            let in_memory =
                yivacy_dict::importer::build_source("test.dict.yaml", valid_source.as_bytes())
                    .unwrap();
            assert_eq!(in_memory.dictionary.to_image_bytes(), image);
            let expected_digest = yivacy_dict::importer::sources_digest([
                yivacy_dict::importer::DictionarySourceInput {
                    file: "test.dict.yaml",
                    bytes: valid_source.as_bytes(),
                    modified_unix_nanos: 0,
                },
            ]);
            // SAFETY: Source slice and output pointer remain valid for the call.
            unsafe {
                let slice = YivacyDictSourceSlice {
                    name: source_name.as_ptr(),
                    bytes: valid_source.as_bytes().as_ptr(),
                    len: valid_source.len(),
                    modified_unix_nanos: 0,
                };
                let mut digest_buf = null_mut();
                ok(yivacy_dictionary_sources_digest(&slice, 1, &mut digest_buf));
                let digest = String::from_utf8(take_buffer_bytes(digest_buf)).unwrap();
                assert_eq!(digest, expected_digest);
            }
            let invalid_source = format!("{header}test\r\nbad");
            let (status, image, report) = compile(invalid_source.as_bytes(), 0, 1);
            assert_eq!(status, ErrorCode::Parse.as_u32());
            assert!(image.is_none());
            let report = report.unwrap();
            assert_eq!(report["error_count"], 2);
            assert_eq!(report["errors"].as_array().unwrap().len(), 1);
            assert_eq!(report["errors"][0]["line"], 5);
        }

        #[cfg(feature = "engine")]
        #[test]
        fn open_releases_later_views_even_when_the_first_view_is_invalid() {
            let released = AtomicU64::new(0);
            let mut opts = default_open_options();
            opts.dictionary = tracked_bytes(vec![1], &released);
            opts.dictionary.data = null();
            opts.symbol_overrides_json = tracked_bytes(b"{}".to_vec(), &released);
            let mut engine = std::ptr::dangling_mut();
            let mut stage = YIVACY_OPEN_STAGE_NONE;
            // SAFETY: Both callbacks own their buffers. The invalid null/length pair is rejected.
            let code = unsafe { yivacy_engine_open(&opts, &mut engine, &mut stage) };
            assert_eq!(code, ErrorCode::InvalidInput.as_u32());
            assert_eq!(stage, YIVACY_OPEN_STAGE_DICTIONARY);
            assert!(engine.is_null());
            assert_eq!(released.load(Ordering::SeqCst), 2);
        }

        #[cfg(feature = "engine")]
        #[test]
        fn versions_and_engine_open_validation_work() {
            // SAFETY: Static version string returned by FFI.
            let ver = unsafe { CStr::from_ptr(yivacy_ffi_engine_version()) }
                .to_str()
                .unwrap();
            assert_eq!(ver, yivacy_engine::VERSION);
            // SAFETY: Every handle below is created and destroyed in this test.
            unsafe {
                let mut opts = default_open_options();
                let mut engine = null_mut();
                let mut stage = 0;
                let released = AtomicU64::new(0);
                opts.dictionary = tracked_bytes(b"bad".to_vec(), &released);
                let size = opts.struct_size;
                opts.struct_size = 1;
                assert_eq!(
                    yivacy_engine_open(&opts, &mut engine, &mut stage),
                    ErrorCode::InvalidInput.as_u32()
                );
                assert!(engine.is_null());
                opts.struct_size = size;
                assert_eq!(
                    yivacy_engine_open(&opts, null_mut(), &mut stage),
                    ErrorCode::InvalidInput.as_u32()
                );
                assert_eq!(released.load(Ordering::SeqCst), 0);
                assert_eq!(
                    yivacy_engine_open(&opts, &mut engine, &mut stage),
                    ErrorCode::CorruptPack.as_u32()
                );
                assert_eq!(stage, YIVACY_OPEN_STAGE_DICTIONARY);
                assert_eq!(released.load(Ordering::SeqCst), 1);
                let dict_released = AtomicU64::new(0);
                opts = default_open_options();
                opts.dictionary = tracked_bytes(test_dictionary_bytes(), &dict_released);
                let bad_config = CString::new("{invalid").unwrap();
                opts.config_json = bad_config.as_ptr();
                assert_eq!(
                    yivacy_engine_open(&opts, &mut engine, &mut stage),
                    ErrorCode::Parse.as_u32()
                );
                assert_eq!(stage, YIVACY_OPEN_STAGE_PARAMETERS);
                assert_eq!(dict_released.load(Ordering::SeqCst), 1);
                let unknown_key = CString::new(r#"{"unknown_field":true}"#).unwrap();
                opts = default_open_options();
                opts.config_json = unknown_key.as_ptr();
                assert_eq!(
                    yivacy_engine_open(&opts, &mut engine, &mut stage),
                    ErrorCode::Parse.as_u32()
                );
                assert_eq!(stage, YIVACY_OPEN_STAGE_PARAMETERS);
                let retained = AtomicU64::new(0);
                opts = default_open_options();
                opts.dictionary = tracked_bytes(test_dictionary_bytes(), &retained);
                ok(yivacy_engine_open(&opts, &mut engine, &mut stage));
                assert_eq!(retained.load(Ordering::SeqCst), 0);
                assert_eq!(yivacy_engine_dictionary_size(engine), 4);
                let mut session = null_mut();
                ok(yivacy_session_new(engine, &mut session));
                let query = start_query(session, op(YIVACY_SESSION_OP_EDIT_INSERT_TEXT, 0, c"nihao".as_ptr()));
                yivacy_engine_destroy(engine);
                yivacy_session_destroy(session);
                assert_eq!(retained.load(Ordering::SeqCst), 0);
                assert_eq!(
                    yivacy_query_run(query, null_mut()),
                    ErrorCode::InvalidInput.as_u32()
                );
                assert_eq!(retained.load(Ordering::SeqCst), 1);
                opts = default_open_options();
                engine = null_mut();
                ok(yivacy_engine_open(&opts, &mut engine, &mut stage));
                assert_eq!(yivacy_engine_dictionary_size(engine), 0);
                yivacy_engine_destroy(engine);
            }
        }

        #[cfg(feature = "engine")]
        #[test]
        fn session_updates_cursor_partial_selection_and_commit_work() {
            let dict_bytes = test_dictionary_bytes();
            let engine = open_test_engine(&dict_bytes, false, null_mut(), null());
            // SAFETY: Valid engine/session handles and snapshot outputs created and destroyed here.
            unsafe {
                let mut session = null_mut();
                ok(yivacy_session_new(engine, &mut session));
                let mut snap = null_mut();
                insert_text(session, "nihaoshijie", &mut snap);
                let view = &*yivacy_snapshot_view(snap);
                assert_eq!(view.status, YIVACY_SNAPSHOT_STATUS_COMPOSING);
                assert!(!view.candidates_current);
                assert_eq!(CStr::from_ptr(view.raw_code).to_str().unwrap(), "nihaoshijie");
                assert_eq!(view.locked_text_utf8_bytes, 0);
                assert_eq!(view.raw_code, view.preedit);
                assert_eq!((view.cursor_utf16, view.cursor_utf8_bytes), (11, 11));
                yivacy_snapshot_destroy(snap);

                apply_op(
                    session,
                    op(YIVACY_SESSION_OP_EDIT_MOVE_CURSOR, -1, null()),
                    &mut snap,
                );
                assert_eq!((*yivacy_snapshot_view(snap)).cursor_utf16, 10);
                yivacy_snapshot_destroy(snap);
                apply_op(
                    session,
                    op(YIVACY_SESSION_OP_EDIT_DELETE, 0, null()),
                    &mut snap,
                );
                assert_eq!((*yivacy_snapshot_view(snap)).cursor_utf16, 10);
                yivacy_snapshot_destroy(snap);
                apply_op(
                    session,
                    op(YIVACY_SESSION_OP_EDIT_CHAR, i64::from('e' as u32), null()),
                    &mut snap,
                );
                assert_eq!((*yivacy_snapshot_view(snap)).cursor_utf16, 11);
                yivacy_snapshot_destroy(snap);

                apply_op(
                    session,
                    op(YIVACY_SESSION_OP_REFRESH_CANDIDATES, 0, null()),
                    &mut snap,
                );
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

                // Omitting candidates on a cursor-only update preserves the composition.
                apply_op(session, op_with_flags(
                    YIVACY_SESSION_OP_EDIT_MOVE_CURSOR, YIVACY_SNAPSHOT_FLAG_OMIT_CANDIDATES,
                    0, null()
                ), &mut snap);
                let view = &*yivacy_snapshot_view(snap);
                assert_eq!(view.status, YIVACY_SNAPSHOT_STATUS_CANDIDATE_VISIBLE);
                assert!(view.candidates.is_null());
                assert_eq!(view.candidate_count, 0);
                yivacy_snapshot_destroy(snap);
                let mut invalid = YivacyUpdate::default();
                assert_eq!(
                    yivacy_session_update(session, &op_with_flags(YIVACY_SESSION_OP_EDIT_MOVE_CURSOR, 1u32 << 7, 0, null()), YIVACY_QUERY_ASYNC, &mut invalid),
                    ErrorCode::InvalidInput.as_u32()
                );
                assert!(invalid.snapshot.is_null() && invalid.query.is_null());

                apply_op(
                    session,
                    op(
                        YIVACY_SESSION_OP_SELECT_CANDIDATE,
                        i64::from(partial_id),
                        null(),
                    ),
                    &mut snap,
                );
                let view = &*yivacy_snapshot_view(snap);
                let preedit = CStr::from_ptr(view.preedit).to_str().unwrap();
                assert_eq!(preedit, "你好shijie");
                assert_eq!(CStr::from_ptr(view.raw_code).to_str().unwrap(), "nihaoshijie");
                assert_eq!(view.locked_text_utf8_bytes, "你好".len());
                assert!(view.candidates_changed);
                assert!(!view.candidates_current);
                assert_eq!(view.candidate_count, 0);
                assert!(view.candidates.is_null());
                assert_eq!(view.cursor_utf16, 8);
                assert_eq!(view.cursor_utf8_bytes, "你好shijie".len());
                assert!(!view.committed.has_commit);
                yivacy_snapshot_destroy(snap);

                // Absolute cursor move with OMIT_CANDIDATES: Home (0), middle, End (i64::MAX), negative rejected.
                apply_op(
                    session,
                    op_with_flags(
                        YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO,
                        YIVACY_SNAPSHOT_FLAG_OMIT_CANDIDATES,
                        0,
                        null(),
                    ),
                    &mut snap,
                );
                let view = &*yivacy_snapshot_view(snap);
                assert_eq!(view.cursor_utf8_bytes, "你好".len());
                assert_eq!(view.cursor_utf16, 2);
                assert!(view.candidates.is_null());
                assert_eq!(view.candidate_count, 0);
                yivacy_snapshot_destroy(snap);

                apply_op(
                    session,
                    op(
                        YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO,
                        ("你好".len() + 3) as i64,
                        null(),
                    ),
                    &mut snap,
                );
                assert_eq!((*yivacy_snapshot_view(snap)).cursor_utf8_bytes, "你好".len() + 3);
                yivacy_snapshot_destroy(snap);

                apply_op(
                    session,
                    op(YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO, i64::MAX, null()),
                    &mut snap,
                );
                assert_eq!((*yivacy_snapshot_view(snap)).cursor_utf8_bytes, "你好shijie".len());
                yivacy_snapshot_destroy(snap);

                let bad_move = op(YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO, -1, null());
                let mut invalid = YivacyUpdate::default();
                assert_eq!(
                    yivacy_session_update(session, &bad_move, YIVACY_QUERY_ASYNC, &mut invalid),
                    ErrorCode::InvalidInput.as_u32()
                );
                assert!(invalid.snapshot.is_null() && invalid.query.is_null());

                apply_op(
                    session,
                    op(YIVACY_SESSION_OP_REFRESH_CANDIDATES, 0, null()),
                    &mut snap,
                );
                yivacy_snapshot_destroy(snap);
                apply_op(session, op(YIVACY_SESSION_OP_COMMIT, 0, null()), &mut snap);
                let view = &*yivacy_snapshot_view(snap);
                assert!(view.committed.has_commit);
                assert_eq!(
                    CStr::from_ptr(view.committed.text).to_str().unwrap(),
                    "你好世界"
                );
                assert_eq!(view.status, YIVACY_SNAPSHOT_STATUS_IDLE);
                yivacy_snapshot_destroy(snap);

                let literal = CString::new("直接上屏").unwrap();
                apply_op(
                    session,
                    op(YIVACY_SESSION_OP_COMMIT_TEXT, 0, literal.as_ptr()),
                    &mut snap,
                );
                let view = &*yivacy_snapshot_view(snap);
                assert!(view.committed.has_commit);
                assert_eq!(
                    CStr::from_ptr(view.committed.text).to_str().unwrap(),
                    "直接上屏"
                );
                yivacy_snapshot_destroy(snap);

                insert_text(session, "nihao", null_mut());
                apply_op(
                    session,
                    op(YIVACY_SESSION_OP_REFRESH_CANDIDATES, 0, null()),
                    &mut snap,
                );
                let view = &*yivacy_snapshot_view(snap);
                let first_id = (*view.candidates).id;
                yivacy_snapshot_destroy(snap);
                apply_op(
                    session,
                    op(
                        YIVACY_SESSION_OP_SELECT_CANDIDATE,
                        i64::from(first_id),
                        null(),
                    ),
                    &mut snap,
                );
                assert!((*yivacy_snapshot_view(snap)).committed.has_commit);
                assert!((*yivacy_snapshot_view(snap)).candidates_changed);
                yivacy_snapshot_destroy(snap);
                close_session(engine, session);
            }
        }

        #[cfg(feature = "engine")]
        #[test]
        fn null_arguments_preserve_error_priority_and_clear_outputs() {
            let mut result = std::ptr::dangling_mut();
            let mut snapshot = std::ptr::dangling_mut();
            let mut applied = true;
            // SAFETY: Null inputs exercise rejection paths. Non-null outputs are writable.
            unsafe {
                assert_eq!(
                    yivacy_query_run(null_mut(), null_mut()),
                    ErrorCode::InvalidInput.as_u32()
                );
                assert_eq!(
                    yivacy_query_run(null_mut(), &mut result),
                    ErrorCode::InvalidHandle.as_u32()
                );
                assert!(result.is_null());
                assert_eq!(
                    yivacy_session_apply_query(null_mut(), null_mut(), &mut applied, &mut snapshot),
                    ErrorCode::InvalidHandle.as_u32()
                );
                assert!(!applied && snapshot.is_null());
                let mut update = YivacyUpdate { snapshot: std::ptr::dangling_mut(), query: std::ptr::dangling_mut() };
                assert_eq!(
                    yivacy_session_update(null_mut(), null(), YIVACY_QUERY_ASYNC, &mut update),
                    ErrorCode::InvalidHandle.as_u32()
                );
                assert!(update.snapshot.is_null() && update.query.is_null());
            }
        }

        #[cfg(feature = "engine")]
        #[test]
        fn portable_sentence_path_preedit_and_suffix_commits() {
            let bytes = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 50_000),
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 40_000),
            ]).to_image_bytes().to_vec();
            let engine = open_test_engine(&bytes, false, null_mut(), null());
            // SAFETY: The session outlives all borrowed paths. Updates are released before reuse.
            unsafe {
                let mut session = null_mut();
                ok(yivacy_session_new(engine, &mut session));
                let mut update = YivacyUpdate::default();
                let insert = op(YIVACY_SESSION_OP_EDIT_INSERT_TEXT, 0, c"nihaojintian".as_ptr());
                ok(yivacy_session_update(session, &insert, YIVACY_QUERY_SYNC, &mut update));
                let view = &*yivacy_snapshot_view(update.snapshot);
                let rows = std::slice::from_raw_parts(view.candidates, view.candidate_count);
                let sentence = rows.iter().find(|row| CStr::from_ptr(row.text) == c"你好今天").unwrap();
                let mut path = YivacyTokenPathView::default();
                ok(yivacy_session_candidate_token_path(session, sentence.id, &mut path));
                yivacy_snapshot_destroy(update.snapshot);
                assert_eq!(path.count, 2);
                let tokens = std::slice::from_raw_parts(path.tokens, path.count);
                for (token, expected) in tokens.iter().zip([["ni", "hao"], ["jin", "tian"]]) {
                    assert_eq!(token.reading_count, 2);
                    let syllables = std::slice::from_raw_parts(token.reading, token.reading_count);
                    for (syllable, expected) in syllables.iter().zip(expected) {
                        assert_eq!(std::slice::from_raw_parts(syllable.data.cast::<u8>(), syllable.len), expected.as_bytes());
                    }
                }
                let mut entered = YivacyUpdate::default();
                ok(yivacy_session_update(session, &op(YIVACY_SESSION_OP_COMMIT_PREEDIT, 0, null()), YIVACY_QUERY_SYNC, &mut entered));
                assert!(entered.query.is_null());
                assert_eq!(CStr::from_ptr((*yivacy_snapshot_view(entered.snapshot)).committed.text), c"nihaojintian");
                yivacy_snapshot_destroy(entered.snapshot);
                let insert = op(YIVACY_SESSION_OP_EDIT_INSERT_TEXT, 0, c"nihao".as_ptr());
                ok(yivacy_session_update(session, &insert, YIVACY_QUERY_SYNC, &mut update));
                let id = find_nihao(update.snapshot);
                yivacy_snapshot_destroy(update.snapshot);
                let suffix = op(YIVACY_SESSION_OP_COMMIT_WITH_SUFFIX, i64::from(id), c"，".as_ptr());
                ok(yivacy_session_update(session, &suffix, YIVACY_QUERY_ASYNC, &mut update));
                assert!(update.query.is_null());
                assert_eq!(CStr::from_ptr((*yivacy_snapshot_view(update.snapshot)).committed.text), c"你好，");
                yivacy_snapshot_destroy(update.snapshot);
                close_session(engine, session);
            }
        }

        #[cfg(feature = "engine")]
        #[test]
        fn selection_mode_controls_remaining_work() {
            let bytes = test_dictionary_bytes();
            let engine = open_test_engine(&bytes, false, null_mut(), null());
            // SAFETY: Each session owns its outputs until explicitly consumed or destroyed.
            unsafe {
                for mode in [YIVACY_QUERY_SYNC, YIVACY_QUERY_ASYNC] {
                    let mut session = null_mut();
                    ok(yivacy_session_new(engine, &mut session));
                    let mut update = YivacyUpdate::default();
                    let insert = op(YIVACY_SESSION_OP_EDIT_INSERT_TEXT, 0, c"nihaoshijie".as_ptr());
                    ok(yivacy_session_update(session, &insert, YIVACY_QUERY_SYNC, &mut update));
                    let page = &*yivacy_snapshot_view(update.snapshot);
                    let id = std::slice::from_raw_parts(page.candidates, page.candidate_count)
                        .iter().find(|row| CStr::from_ptr(row.text) == c"你好").unwrap().id;
                    yivacy_snapshot_destroy(update.snapshot);

                    let select = op(YIVACY_SESSION_OP_SELECT_CANDIDATE, i64::from(id), null());
                    ok(yivacy_session_update(session, &select, mode, &mut update));
                    let partial = &*yivacy_snapshot_view(update.snapshot);
                    assert_eq!(CStr::from_ptr(partial.preedit), c"你好shijie");
                    assert_eq!(partial.candidates_current, mode == YIVACY_QUERY_SYNC);
                    assert_eq!(update.query.is_null(), mode == YIVACY_QUERY_SYNC);
                    if mode == YIVACY_QUERY_ASYNC {
                        assert_eq!(partial.candidate_count, 0);
                        yivacy_snapshot_destroy(update.snapshot);
                        let mut result = null_mut();
                        ok(yivacy_query_run(update.query, &mut result));
                        ok(yivacy_session_apply_query(session, result, null_mut(), &mut update.snapshot));
                        assert!(!update.snapshot.is_null());
                    }
                    let page = &*yivacy_snapshot_view(update.snapshot);
                    assert!(page.candidates_current && page.candidate_count > 0);
                    let id = (*page.candidates).id;
                    yivacy_snapshot_destroy(update.snapshot);
                    let finish = op(YIVACY_SESSION_OP_SELECT_CANDIDATE, i64::from(id), null());
                    ok(yivacy_session_update(session, &finish, mode, &mut update));
                    assert!(update.query.is_null());
                    let commit = &(*yivacy_snapshot_view(update.snapshot)).committed;
                    assert!(commit.has_commit);
                    assert_eq!(CStr::from_ptr(commit.text), c"你好世界");
                    yivacy_snapshot_destroy(update.snapshot);
                    let cursor = op(YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO, 0, null());
                    ok(yivacy_session_update(session, &cursor, mode, &mut update));
                    assert!(!(*yivacy_snapshot_view(update.snapshot)).committed.has_commit);
                    yivacy_snapshot_destroy(update.snapshot);
                    yivacy_session_destroy(session);
                }
                yivacy_engine_destroy(engine);
            }
        }

        #[cfg(feature = "engine")]
        #[test]
        fn portable_updates_share_candidates_and_borrow_tokens() {
            let bytes = test_dictionary_bytes();
            let engine = open_test_engine(&bytes, false, null_mut(), null());
            // SAFETY: Handles stay live for each borrow. Each owned output is released once.
            unsafe {
                let mut session = null_mut();
                ok(yivacy_session_new(engine, &mut session));
                let mut update = YivacyUpdate::default();
                let insert = op(YIVACY_SESSION_OP_EDIT_INSERT_TEXT, 0, c"nihaoshijie".as_ptr());
                ok(yivacy_session_update(session, &insert, YIVACY_QUERY_SYNC, &mut update));
                let original = update.snapshot;
                assert!(update.query.is_null());
                let view = &*yivacy_snapshot_view(original);
                let rows = std::slice::from_raw_parts(view.candidates, view.candidate_count);
                let index = rows.iter().position(|row| CStr::from_ptr(row.text) == c"你好").unwrap();
                let mut path = YivacyTokenPathView::default();
                ok(yivacy_session_candidate_token_path(session, rows[index].id, &mut path));
                assert_eq!(path.count, 1);
                let token = &*path.tokens;
                let bytes_of = |s: YivacyStr| std::slice::from_raw_parts(s.data.cast::<u8>(), s.len);
                assert_eq!(bytes_of(token.code), b"nihao");
                assert_eq!(bytes_of(token.text), "你好".as_bytes());
                assert_eq!(token.reading_count, 2);
                assert_eq!(bytes_of(*token.reading), b"ni");
                assert_eq!(bytes_of(*token.reading.add(1)), b"hao");
                ok(yivacy_session_candidate_token_path(session, u32::MAX, &mut path));
                assert!(path.tokens.is_null() && path.count == 0);
                let movement = op(YIVACY_SESSION_OP_EDIT_MOVE_CURSOR, -1, null());
                ok(yivacy_session_update(session, &movement, YIVACY_QUERY_ASYNC, &mut update));
                assert!(update.query.is_null());
                assert_eq!((*yivacy_snapshot_view(update.snapshot)).candidates, view.candidates);
                yivacy_snapshot_destroy(update.snapshot);
                let select = op(YIVACY_SESSION_OP_SELECT_CANDIDATE, i64::from(rows[index].id), null());
                ok(yivacy_session_update(session, &select, YIVACY_QUERY_ASYNC, &mut update));
                assert!(!update.query.is_null());
                assert_eq!(CStr::from_ptr((*yivacy_snapshot_view(update.snapshot)).preedit), c"你好shijie");
                yivacy_snapshot_destroy(update.snapshot);
                let pending = update.query;
                for (index, expected) in [(0, 6), (1, 6), (3, 7), (i64::MAX, 12)] {
                    let cursor = op(YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO_CHAR, index, null());
                    ok(yivacy_session_update(session, &cursor, YIVACY_QUERY_ASYNC, &mut update));
                    assert!(update.query.is_null());
                    assert_eq!((*yivacy_snapshot_view(update.snapshot)).cursor_utf8_bytes, expected);
                    yivacy_snapshot_destroy(update.snapshot);
                }
                let mut preview = YivacyStr::default();
                ok(yivacy_session_interrupt_preview(session, YIVACY_INTERRUPT_FIRST, &mut preview));
                assert_eq!(bytes_of(preview), b"nihaoshijie");
                let mut result = null_mut();
                ok(yivacy_query_run(pending, &mut result));
                ok(yivacy_session_apply_query(session, result, null_mut(), null_mut()));
                ok(yivacy_session_interrupt_preview(session, YIVACY_INTERRUPT_FIRST, &mut preview));
                assert_eq!(bytes_of(preview), "你好世界".as_bytes());
                let commit = op(YIVACY_SESSION_OP_COMMIT_CURRENT, 0, null());
                ok(yivacy_session_update(session, &commit, YIVACY_QUERY_ASYNC, &mut update));
                assert_eq!(CStr::from_ptr((*yivacy_snapshot_view(update.snapshot)).committed.text), c"你好世界");
                yivacy_snapshot_destroy(update.snapshot);
                close_session(engine, session);
                assert_eq!(CStr::from_ptr(rows[index].text), c"你好");
                yivacy_snapshot_destroy(original);
            }
        }

        #[cfg(feature = "engine")]
        #[test]
        fn cursor_updates_keep_live_work_and_retry_discarded_queries() {
            let bytes = test_dictionary_bytes();
            let engine = open_test_engine(&bytes, false, null_mut(), null());
            // SAFETY: All handles are exclusive. Consuming calls take their inputs once.
            unsafe {
                let mut session = null_mut();
                ok(yivacy_session_new(engine, &mut session));
                let edit = |kind, arg| {
                    let event = op(kind, arg, null());
                    let mut out = YivacyUpdate::default();
                    ok(yivacy_session_update(session, &event, YIVACY_QUERY_ASYNC, &mut out));
                    yivacy_snapshot_destroy(out.snapshot);
                    out.query
                };
                let query = edit(YIVACY_SESSION_OP_EDIT_CHAR, i64::from(b'n'));
                for mode in [YIVACY_QUERY_SYNC, YIVACY_QUERY_ASYNC] {
                    let mut out = YivacyUpdate::default();
                    let nul = op(YIVACY_SESSION_OP_EDIT_CHAR, 0, null());
                    assert_eq!(yivacy_session_update(session, &nul, mode, &mut out), ErrorCode::InvalidInput.as_u32());
                    assert!(out.query.is_null() && out.snapshot.is_null());
                }
                assert!(edit(YIVACY_SESSION_OP_EDIT_DELETE, 0).is_null());
                assert!(edit(YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO_CHAR, 0).is_null());
                assert!(edit(YIVACY_SESSION_OP_EDIT_BACKSPACE, 0).is_null());
                let mut result = null_mut();
                ok(yivacy_query_run(query, &mut result));
                assert!(!result.is_null());
                assert!(edit(YIVACY_SESSION_OP_EDIT_MOVE_CURSOR_TO_CHAR, 1).is_null());
                let mut snap = null_mut();
                ok(yivacy_session_apply_query(session, result, null_mut(), &mut snap));
                let view = &*yivacy_snapshot_view(snap);
                assert_eq!(view.cursor_utf8_bytes, 1);
                assert!(view.candidates_current && view.candidate_count > 0);
                yivacy_snapshot_destroy(snap);
                let mut out = YivacyUpdate::default();
                let digit = op(YIVACY_SESSION_OP_EDIT_CHAR, i64::from(b'0'), null());
                ok(yivacy_session_update(session, &digit, YIVACY_QUERY_ASYNC, &mut out));
                let view = &*yivacy_snapshot_view(out.snapshot);
                assert_eq!(CStr::from_ptr(view.preedit), c"n0");
                assert!(!out.query.is_null());
                assert!(view.candidates.is_null() && !view.candidates_current);
                assert_eq!(view.status, YIVACY_SNAPSHOT_STATUS_COMPOSING);
                assert!(view.candidates_changed);
                yivacy_snapshot_destroy(out.snapshot);
                yivacy_query_destroy(out.query);
                let retry = edit(YIVACY_SESSION_OP_EDIT_MOVE_CURSOR, -1);
                assert!(!retry.is_null());
                ok(yivacy_query_run(retry, &mut result));
                assert!(!result.is_null());
                yivacy_query_result_destroy(result);
                let final_query = edit(YIVACY_SESSION_OP_EDIT_MOVE_CURSOR, 1);
                assert!(!final_query.is_null());
                close_session(engine, session);
                ok(yivacy_query_run(final_query, &mut result));
                assert!(result.is_null());
            }
        }

        #[cfg(feature = "engine")]
        #[test]
        fn implicit_commits_accept_corrections_with_a_query_in_flight() {
            let bytes = MemoryDictionary::new([
                DictionaryEntry::from_syllables("今天", ["jin", "tian"], 10_000),
            ]).to_image_bytes().to_vec();
            let engine = open_test_engine(&bytes, false, null_mut(), null());
            // SAFETY: The strings and engine stay live until all operations finish.
            // Each query is consumed by query_run, and each snapshot is released once.
            unsafe {
                for kind in [YIVACY_SESSION_OP_COMMIT, YIVACY_SESSION_OP_COMMIT_CURRENT] {
                    let mut session = null_mut();
                    ok(yivacy_session_new(engine, &mut session));
                    let pending = start_query(session, op(YIVACY_SESSION_OP_EDIT_INSERT_TEXT, 0, c"jintain".as_ptr()));
                    let mut update = YivacyUpdate::default();
                    ok(yivacy_session_update(session, &op(kind, 0, null()), YIVACY_QUERY_ASYNC, &mut update));
                    let view = &*yivacy_snapshot_view(update.snapshot);
                    assert!(update.query.is_null() && view.committed.has_commit);
                    assert_eq!(CStr::from_ptr(view.committed.text), c"今天");
                    let mut late = null_mut();
                    ok(yivacy_query_run(pending, &mut late));
                    assert!(late.is_null());
                    yivacy_snapshot_destroy(update.snapshot);
                    yivacy_session_destroy(session);
                }
                yivacy_engine_destroy(engine);
            }
        }

        #[cfg(feature = "engine")]
        #[test]
        fn implicit_commits_respect_the_requested_refresh_mode_in_extension_menus() {
            let bytes = test_dictionary_bytes();
            let engine = open_test_engine(&bytes, true, null_mut(), null());
            // SAFETY: Each session owns its pending work, and each result is released once.
            unsafe {
                for mode in [YIVACY_QUERY_SYNC, YIVACY_QUERY_ASYNC] {
                    for kind in [YIVACY_SESSION_OP_COMMIT, YIVACY_SESSION_OP_COMMIT_CURRENT] {
                        let mut session = null_mut();
                        ok(yivacy_session_new(engine, &mut session));
                        insert_text(session, "uu", null_mut());
                        let mut update = YivacyUpdate::default();
                        ok(yivacy_session_update(session, &op(kind, 0, null()), mode, &mut update));
                        let view = &*yivacy_snapshot_view(update.snapshot);
                        assert_eq!(CStr::from_ptr(view.preedit), c"uusj");
                        assert!(!view.committed.has_commit);
                        assert_eq!(view.candidates_current, mode == YIVACY_QUERY_SYNC);
                        assert_eq!(update.query.is_null(), mode == YIVACY_QUERY_SYNC);
                        yivacy_query_destroy(update.query);
                        yivacy_snapshot_destroy(update.snapshot);
                        yivacy_session_destroy(session);
                    }
                }
                yivacy_engine_destroy(engine);
            }
        }

        #[cfg(feature = "engine")]
        #[test]
        fn character_edits_cancel_superseded_work_and_commit_before_completion() {
            let bytes = test_dictionary_bytes();
            let engine = open_test_engine(&bytes, false, null_mut(), null());
            // SAFETY: Exclusive session access, unique ownership of queries, results and snapshots.
            unsafe {
                let mut session = null_mut();
                ok(yivacy_session_new(engine, &mut session));
                let mut update = YivacyUpdate::default();
                let mut pending = null_mut::<YivacyCandidateQuery>();
                let mut late = null_mut();
                for ch in "nihao".chars() {
                    let event = op(YIVACY_SESSION_OP_EDIT_CHAR, i64::from(u32::from(ch)), null());
                    ok(yivacy_session_update(session, &event, YIVACY_QUERY_ASYNC, &mut update));
                    assert!(!update.query.is_null());
                    yivacy_snapshot_destroy(update.snapshot);
                    if !pending.is_null() {
                        let mut cancelled = null_mut();
                        ok(yivacy_query_run(pending, &mut cancelled));
                        assert!(cancelled.is_null());
                    }
                    pending = update.query;
                    if ch == 'i' {
                        ok(yivacy_query_run(pending, &mut late));
                        assert!(!late.is_null());
                        pending = null_mut();
                    }
                }
                let commit = op(YIVACY_SESSION_OP_COMMIT_CURRENT, 0, null());
                ok(yivacy_session_update(session, &commit, YIVACY_QUERY_ASYNC, &mut update));
                assert!(update.query.is_null());
                assert_eq!(CStr::from_ptr((*yivacy_snapshot_view(update.snapshot)).committed.text), c"你好");
                yivacy_snapshot_destroy(update.snapshot);
                let mut result = null_mut();
                ok(yivacy_query_run(pending, &mut result));
                assert!(result.is_null());
                ok(yivacy_session_apply_query(session, late, null_mut(), &mut update.snapshot));
                assert!(update.snapshot.is_null());
                assert_eq!(yivacy_session_update(session, &commit, 0, &mut update), ErrorCode::NoComposition.as_u32());
                let invalid = op(YIVACY_SESSION_OP_EDIT_CHAR, 0xd800, null());
                assert_eq!(yivacy_session_update(session, &invalid, 0, &mut update), ErrorCode::InvalidInput.as_u32());
                assert!(update.snapshot.is_null() && update.query.is_null());
                close_session(engine, session);
            }
        }

        #[cfg(feature = "engine")]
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
                let char_op = op(YIVACY_SESSION_OP_EDIT_CHAR, i64::from('n' as u32), null());
                // SAFETY: Testing cross-thread rejection while the handle stays alive.
                unsafe {
                    let mut update = YivacyUpdate::default();
                    yivacy_session_update(
                        session_addr as *mut YivacySession,
                        &char_op,
                        YIVACY_QUERY_ASYNC,
                        &mut update,
                    )
                }
            })
            .join()
            .unwrap();
            assert_eq!(cross_thread_code, ErrorCode::InvalidHandle.as_u32());

            let query;
            // SAFETY: Valid session and writable out pointer.
            unsafe {
                apply_op(
                    session,
                    op(YIVACY_SESSION_OP_EDIT_CHAR, i64::from('n' as u32), null()),
                    null_mut(),
                );
                insert_text(session, "ihao", null_mut());
                query = start_query(session, op(YIVACY_SESSION_OP_REFRESH_CANDIDATES, 0, null()));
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
                assert!(applied);
                let view = &*yivacy_snapshot_view(snap);
                assert_eq!(view.status, YIVACY_SNAPSHOT_STATUS_CANDIDATE_VISIBLE);
                assert!(view.candidates_current);
                yivacy_snapshot_destroy(snap);

                let mut stale_result = null_mut();
                let mut stale_applied = true;
                let mut stale_snap = null_mut();
                let stale_query = start_query(session, op(YIVACY_SESSION_OP_REFRESH_CANDIDATES, 0, null()));
                ok(yivacy_query_run(stale_query, &mut stale_result));
                apply_op(
                    session,
                    op(YIVACY_SESSION_OP_EDIT_BACKSPACE, 0, null()),
                    null_mut(),
                );
                ok(yivacy_session_apply_query(
                    session,
                    stale_result,
                    &mut stale_applied,
                    &mut stale_snap,
                ));
                assert!(!stale_applied);
                assert!(stale_snap.is_null());

                let mut cancelled_result = std::ptr::dangling_mut::<YivacyCandidateQueryResult>();
                let cancelled_query = start_query(session, op(YIVACY_SESSION_OP_REFRESH_CANDIDATES, 0, null()));
                apply_op(session, op(YIVACY_SESSION_OP_CANCEL, 0, null()), null_mut());
                ok(yivacy_query_run(cancelled_query, &mut cancelled_result));
                assert!(cancelled_result.is_null());
            }
            close_session(engine, session);
        }

        #[cfg(feature = "engine")]
        #[test]
        fn idle_context_updates_do_not_replay_commits() {
            let engine = open_test_engine(&test_dictionary_bytes(), false, null_mut(), null());
            let mut session = null_mut();
            // SAFETY: The session and each returned snapshot remain live until destroyed.
            unsafe {
                ok(yivacy_session_new(engine, &mut session));
                for mode in [YIVACY_QUERY_SYNC, YIVACY_QUERY_ASYNC] {
                    for kind in [YIVACY_SESSION_OP_BREAK_CONTEXT, YIVACY_SESSION_OP_REFRESH_CANDIDATES] {
                        let mut committed = null_mut();
                        apply_op(session, op(YIVACY_SESSION_OP_COMMIT_TEXT, 0, c"你好".as_ptr()), &mut committed);
                        assert!(!committed.is_null());
                        assert!((*yivacy_snapshot_view(committed)).committed.has_commit);
                        let mut update = YivacyUpdate::default();
                        ok(yivacy_session_update(session, &op(kind, 0, null()), mode, &mut update));
                        assert!(update.snapshot.is_null() && update.query.is_null());
                        yivacy_snapshot_destroy(committed);
                    }
                }
                close_session(engine, session);
            }
        }

        #[cfg(feature = "engine")]
        #[test]
        fn extension_selection_respects_mode_and_noop_commits_keep_candidates() {
            let engine = open_test_engine(&test_dictionary_bytes(), false, null_mut(), null());
            // SAFETY: All operations use a live session and release their owned outputs.
            unsafe {
                for mode in [YIVACY_QUERY_SYNC, YIVACY_QUERY_ASYNC] {
                    let mut session = null_mut();
                    ok(yivacy_session_new(engine, &mut session));
                    // An unknown menu option succeeds without changing the selection.
                    insert_text(session, "uu", null_mut());
                    let mut menu = YivacyUpdate::default();
                    let missing = op(YIVACY_SESSION_OP_SELECT_CANDIDATE, i64::from(u32::MAX), null());
                    ok(yivacy_session_update(session, &missing, mode, &mut menu));
                    assert!(menu.query.is_null() && !menu.snapshot.is_null());
                    let view = &*yivacy_snapshot_view(menu.snapshot);
                    assert!(!view.candidates_changed && !view.committed.has_commit);
                    assert_eq!(CStr::from_ptr(view.preedit), c"uu");
                    assert!(view.candidate_count > 0);
                    let choice = op(YIVACY_SESSION_OP_SELECT_CANDIDATE, i64::from((*view.candidates).id), null());
                    yivacy_snapshot_destroy(menu.snapshot);
                    ok(yivacy_session_update(session, &choice, mode, &mut menu));
                    assert_eq!(menu.query.is_null(), mode == YIVACY_QUERY_SYNC);
                    let chosen = &*yivacy_snapshot_view(menu.snapshot);
                    assert_eq!(chosen.candidates_current, mode == YIVACY_QUERY_SYNC);
                    assert!(chosen.candidates_changed && !chosen.committed.has_commit);
                    yivacy_query_destroy(menu.query);
                    yivacy_snapshot_destroy(menu.snapshot);
                    apply_op(session, op(YIVACY_SESSION_OP_CANCEL, 0, null()), null_mut());

                    insert_text(session, "uusz-", null_mut());
                    apply_op(session, op(YIVACY_SESSION_OP_REFRESH_CANDIDATES, 0, null()), null_mut());
                    for kind in [YIVACY_SESSION_OP_COMMIT, YIVACY_SESSION_OP_COMMIT_CURRENT] {
                        let mut update = YivacyUpdate::default();
                        ok(yivacy_session_update(session, &op(kind, 0, null()), mode, &mut update));
                        assert!(update.query.is_null() && !update.snapshot.is_null());
                        let view = &*yivacy_snapshot_view(update.snapshot);
                        assert!(!view.candidates_changed);
                        assert_eq!(view.candidate_count, 0);
                        assert_eq!(CStr::from_ptr(view.preedit), c"uusz-");
                        assert!(!view.committed.has_commit);
                        yivacy_snapshot_destroy(update.snapshot);
                    }
                    yivacy_session_destroy(session);
                }
                yivacy_engine_destroy(engine);
            }
        }

        #[cfg(feature = "engine")]
        #[test]
        fn clock_callback_left_context_break_and_reset_work() {
            let dict_bytes = test_dictionary_bytes();
            let mut year = 2027i32;
            let engine = open_test_engine(&dict_bytes, true, &mut year, null());
            let mut session = null_mut();
            // SAFETY: All handles, strings, and snapshot outputs stay live for each call below.
            unsafe {
                ok(yivacy_session_new(engine, &mut session));
                yivacy_engine_destroy(engine);
                insert_text(session, "uusj", null_mut());
                let mut snap = null_mut();
                apply_op(
                    session,
                    op(YIVACY_SESSION_OP_REFRESH_CANDIDATES, 0, null()),
                    &mut snap,
                );
                let view = &*yivacy_snapshot_view(snap);
                assert!(view.candidate_count > 0);
                let cands = std::slice::from_raw_parts(view.candidates, view.candidate_count);
                assert!(
                    cands
                        .iter()
                        .any(|c| CStr::from_ptr(c.text).to_str().unwrap().contains("2027"))
                );
                let ctx_text = CString::new("我们今天去").unwrap();
                ok(yivacy_session_set_left_context(
                    session,
                    ctx_text.as_ptr(),
                    YIVACY_LEFT_CONTEXT_PROVIDED,
                ));
                ok(yivacy_session_set_left_context(
                    session,
                    ctx_text.as_ptr(),
                    YIVACY_LEFT_CONTEXT_HOST,
                ));
                assert_eq!(
                    yivacy_session_set_left_context(session, ctx_text.as_ptr(), 99),
                    ErrorCode::InvalidInput.as_u32()
                );
                // BREAK_CONTEXT preserves active preedit while marking candidates stale.
                let mut broken = null_mut();
                apply_op(
                    session,
                    op(YIVACY_SESSION_OP_BREAK_CONTEXT, 0, null()),
                    &mut broken,
                );
                let broken_view = &*yivacy_snapshot_view(broken);
                assert_eq!(CStr::from_ptr(broken_view.preedit).to_str().unwrap(), "uusj");
                assert!(!broken_view.candidates_current);
                yivacy_snapshot_destroy(broken);

                let mut cleared = null_mut();
                apply_op(session, op(YIVACY_SESSION_OP_CANCEL, 0, null()), &mut cleared);
                assert!((*yivacy_snapshot_view(cleared)).candidates_changed);
                yivacy_snapshot_destroy(cleared);
                apply_op(session, op(YIVACY_SESSION_OP_RESET, 0, null()), &mut cleared);
                assert!(!(*yivacy_snapshot_view(cleared)).candidates_changed);
                yivacy_snapshot_destroy(cleared);
                yivacy_session_destroy(session);
                assert_eq!(CStr::from_ptr(view.preedit), c"uusj");
                yivacy_snapshot_destroy(snap);
            }
        }

        #[cfg(all(feature = "engine", feature = "user-learning"))]
        #[test]
        fn learning_store_exec_covers_entries_bigrams_overrides_and_transfer() {
            let dir = TempDir::new("learning-store");
            let dict_bytes = test_dictionary_bytes();
            let db_path = CString::new(dir.0.join("user.db").to_str().unwrap()).unwrap();
            let mut store = null_mut();
            let mut session = null_mut();
            // SAFETY: All FFI handles, strings, and buffers stay valid below.
            unsafe {
                ok(yivacy_learning_store_open(db_path.as_ptr(), &mut store));
                let engine = open_test_engine(&dict_bytes, false, null_mut(), store);
                ok(yivacy_session_new(engine, &mut session));
                for code in ["shijie", "nihao", "nihao"] {
                    insert_text(session, code, null_mut());
                    apply_op(
                        session,
                        op(YIVACY_SESSION_OP_REFRESH_CANDIDATES, 0, null()),
                        null_mut(),
                    );
                    apply_op(session, op(YIVACY_SESSION_OP_COMMIT, 0, null()), null_mut());
                }
                ok(yivacy_learning_store_flush(store));

                let stats = exec_store(store, &serde_json::json!({"op": "stats"}));
                assert_eq!(stats["available"], true);
                assert_eq!(stats["pending"], 0);
                assert!(stats["persisted"].as_u64().unwrap() >= 3);

                let freq_page = exec_store(
                    store,
                    &serde_json::json!({
                        "op": "list_entries",
                        "layer": "frequency",
                        "page_size": 20,
                        "sort": "frequency",
                        "search": "  SHI  "
                    }),
                );
                assert_eq!(freq_page["total_count"], 1);
                assert_eq!(freq_page["entries"][0]["text"], "世界");

                let merge_report = exec_store(
                    store,
                    &serde_json::json!({
                        "op": "merge",
                        "data": {
                            "entries": [{
                                "layer": "permanent",
                                "code": "nihao",
                                "text": "你好",
                                "reading": ["ni", "hao"],
                                "frequency": 3,
                                "effective_frequency": 3.0,
                                "source": null
                            }],
                            "context_bigrams": [{
                                "previous_word": "你",
                                "next_word": "好",
                                "frequency": 3,
                                "effective_frequency": 3.0
                            }],
                            "overrides": []
                        }
                    }),
                );
                assert_eq!(merge_report["permanent"]["added"], 1);
                assert_eq!(merge_report["context_bigrams"]["added"], 1);

                let bigrams = exec_store(
                    store,
                    &serde_json::json!({
                        "op": "list_bigrams",
                        "page_size": 20,
                        "sort": "frequency",
                        "search": "你"
                    }),
                );
                let before_bigrams = bigrams["total_count"].as_u64().unwrap();
                assert!(before_bigrams >= 1);
                let del_bigram = exec_store(
                    store,
                    &serde_json::json!({
                        "op": "delete_bigram",
                        "previous_word": "你",
                        "next_word": "好"
                    }),
                );
                assert_eq!(del_bigram["deleted_rows"], 1);

                exec_store(
                    store,
                    &serde_json::json!({
                        "op": "adjust_entry_count",
                        "layer": "permanent",
                        "code": "nihao",
                        "text": "你好",
                        "delta": 2
                    }),
                );
                let perm = exec_store(
                    store,
                    &serde_json::json!({
                        "op": "list_entries",
                        "layer": "permanent",
                        "page_size": 10
                    }),
                );
                assert_eq!(perm["entries"][0]["frequency"], 5);

                let del_perm = exec_store(
                    store,
                    &serde_json::json!({
                        "op": "delete_entry",
                        "layer": "permanent",
                        "code": "nihao",
                        "text": "你好"
                    }),
                );
                assert_eq!(del_perm["deleted_rows"], 1);
                let del_freq = exec_store(
                    store,
                    &serde_json::json!({
                        "op": "delete_entry",
                        "layer": "frequency",
                        "code": "nihao",
                        "text": "你好"
                    }),
                );
                assert_eq!(del_freq["deleted_rows"], 1);

                exec_store(
                    store,
                    &serde_json::json!({
                        "op": "set_override",
                        "code": "nihao",
                        "text": "你好",
                        "kind": "pinned"
                    }),
                );
                let overrides = exec_store(
                    store,
                    &serde_json::json!({"op": "list_overrides", "page_size": 20}),
                );
                assert_eq!(overrides["total_count"], 1);
                assert_eq!(overrides["entries"][0]["kind"], "pinned");

                let exported = exec_store(store, &serde_json::json!({"op": "export"}));
                exec_store(
                    store,
                    &serde_json::json!({"op": "clear_override", "code": "nihao", "text": "你好"}),
                );
                assert_eq!(
                    exec_store(
                        store,
                        &serde_json::json!({"op": "list_overrides", "page_size": 20})
                    )["total_count"],
                    0
                );
                exec_store(store, &serde_json::json!({"op": "clear_all_overrides"}));
                exec_store(store, &serde_json::json!({"op": "clear", "scope": "all"}));
                let empty = exec_store(store, &serde_json::json!({"op": "export"}));
                assert_eq!(empty["entries"], serde_json::json!([]));
                exec_store(
                    store,
                    &serde_json::json!({"op": "merge", "data": exported}),
                );
                let restored = exec_store(store, &serde_json::json!({"op": "export"}));
                assert_eq!(restored["overrides"].as_array().unwrap().len(), 1);

                let bad_cmd = br#"{"op":"unknown"}"#;
                assert_eq!(
                    yivacy_learning_store_exec(store, bad_cmd.as_ptr(), bad_cmd.len(), null_mut()),
                    ErrorCode::Parse.as_u32()
                );

                close_learning_handles(store, engine, session);
            }
        }

        #[cfg(feature = "engine")]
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
            let config = CString::new(r#"{"reranker_intra_threads":1}"#).unwrap();
            let mut opts = default_open_options();
            opts.dictionary = bytes_view(dict_bytes);
            opts.learning_store = store;
            opts.reranker_onnx = bytes_view(&onnx);
            opts.reranker_tokenizer = bytes_view(&tokenizer);
            opts.reranker_weights = bytes_view(&weights);
            opts.ort_dylib_path = dylib.as_ref().map_or(null(), |path| path.as_ptr());
            opts.config_json = config.as_ptr();
            let mut engine = null_mut();
            let mut stage = 99;
            // SAFETY: Valid initialized options and writable output pointers.
            let code = unsafe { yivacy_engine_open(&opts, &mut engine, &mut stage) };
            assert_eq!(code, YIVACY_OK);
            assert_eq!(stage, YIVACY_OPEN_STAGE_NONE);
            assert!(!engine.is_null());
            engine
        }

        #[cfg(feature = "engine")]
        #[test]
        fn prediction_round_trips_fuses_sources_and_rejects_invalid_arguments() {
            let dict_bytes = test_dictionary_bytes();
            let engine = open_test_engine(&dict_bytes, false, null_mut(), null());
            let context = CString::new("今天天气").unwrap();
            // SAFETY: Valid engine/session, strings, and writable output slots.
            unsafe {
                let mut session = null_mut();
                ok(yivacy_session_new(engine, &mut session));
                assert_eq!(
                    yivacy_session_predict_next(session, null(), 4, null_mut()),
                    ErrorCode::InvalidInput.as_u32()
                );
                let mut prediction = std::ptr::dangling_mut::<YivacyPrediction>();
                assert_eq!(
                    yivacy_session_predict_next(null(), null(), 4, &mut prediction),
                    ErrorCode::InvalidHandle.as_u32()
                );
                assert!(prediction.is_null());
                prediction = std::ptr::dangling_mut::<YivacyPrediction>();
                assert_eq!(
                    yivacy_session_predict_next(session, context.as_ptr(), 4, &mut prediction),
                    ErrorCode::UnsupportedPack.as_u32()
                );
                assert!(prediction.is_null());
                close_session(engine, session);
            }
            {
                let model = open_test_engine_with_reranker(&dict_bytes, null());
                let mut prediction = null_mut();
                // SAFETY: Valid model/context/output pointers and handles created and destroyed here.
                unsafe {
                    let mut session = null_mut();
                    ok(yivacy_session_new(model, &mut session));
                    ok(yivacy_session_predict_next(
                        session,
                        context.as_ptr(),
                        5,
                        &mut prediction,
                    ));
                    let list = &*yivacy_prediction_view(prediction);
                    assert!(list.count > 0 && list.count <= 5);
                    yivacy_prediction_destroy(prediction);
                    close_session(model, session);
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
                let predict = |session: *const YivacySession| -> Vec<(String, f32)> {
                    let mut handle = null_mut();
                    // SAFETY: Caller passes a live session; row views are copied before destruction.
                    unsafe {
                        ok(yivacy_session_predict_next(
                            session,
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
                let model = open_test_engine_with_reranker(&dict, store);
                let mut model_session = null_mut();
                unsafe { ok(yivacy_session_new(model, &mut model_session)) };
                let (character, original) = predict(model_session)[1].clone();
                let word = format!("{character}好");
                exec_store(
                    store,
                    &serde_json::json!({
                        "op": "merge",
                        "data": {
                            "entries": [{"layer":"frequency", "code":"wo", "text":"我", "reading":["wo"],
                                "frequency":10000, "effective_frequency":10000, "source":"dictionary"}],
                            "context_bigrams": [
                                {"previous_word":"天气", "next_word":character, "frequency":10, "effective_frequency":10},
                                {"previous_word":"天气", "next_word":word, "frequency":5, "effective_frequency":5}
                            ]
                        }
                    }),
                );
                let learned_engine = open_test_engine(&dict, false, null_mut(), store);
                let mut learned_session = null_mut();
                unsafe { ok(yivacy_session_new(learned_engine, &mut learned_session)) };
                let learned = predict(learned_session);
                assert_eq!(learned.len(), 2);
                assert_eq!(learned[1].0, word);
                let fused = predict(model_session);
                assert_eq!(fused[0].0, character);
                assert!(fused[0].1 > original);
                assert_eq!(fused[1].0, word);
                // SAFETY: Release handles owned by this test.
                unsafe {
                    close_session(model, model_session);
                    close_session(learned_engine, learned_session);
                    yivacy_learning_store_destroy(store);
                }
            }
        }

        #[cfg(feature = "engine")]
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

        #[cfg(feature = "engine")]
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
            // SAFETY: Valid handles and snapshot outputs stay live below.
            unsafe {
                ok(yivacy_session_new(engine, &mut session));
                insert_text(session, "bejiing", null_mut());
                let mut snap = null_mut();
                apply_op(
                    session,
                    op(YIVACY_SESSION_OP_REFRESH_CANDIDATES, 0, null()),
                    &mut snap,
                );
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
                let mut result_buf = null_mut();
                assert_eq!(
                    yivacy_session_candidate_action(
                        session,
                        correction_id,
                        YIVACY_CANDIDATE_ACTION_BLOCK,
                        0,
                        &mut result_buf,
                    ),
                    ErrorCode::InvalidInput.as_u32()
                );
                assert!(result_buf.is_null());
                close_session(engine, session);
            }
            #[cfg(feature = "user-learning")]
            {
                let dir = TempDir::new("candidate-actions");
                let dict_bytes = test_dictionary_bytes();
                let db_path = CString::new(dir.0.join("user.db").to_str().unwrap()).unwrap();
                let mut store = null_mut();
                let mut session = null_mut();
                // SAFETY: Valid handles, strings, and output slots stay live below.
                unsafe {
                    ok(yivacy_learning_store_open(db_path.as_ptr(), &mut store));
                    let engine = open_test_engine(&dict_bytes, false, null_mut(), store);
                    ok(yivacy_session_new(engine, &mut session));
                    insert_text(session, "nihao", null_mut());
                    let mut snap = null_mut();
                    apply_op(
                        session,
                        op(YIVACY_SESSION_OP_REFRESH_CANDIDATES, 0, null()),
                        &mut snap,
                    );
                    let candidate_id = find_nihao(snap);
                    yivacy_snapshot_destroy(snap);
                    ok(yivacy_session_candidate_action(
                        session,
                        candidate_id,
                        YIVACY_CANDIDATE_ACTION_PIN,
                        0,
                        null_mut(),
                    ));
                    // Starting a refresh retires the displayed candidates. A second
                    // refresh supersedes its completed result before publication.
                    let refresh = op(YIVACY_SESSION_OP_REFRESH_CANDIDATES, 0, null());
                    let old = start_query(session, refresh);
                    let mut result = null_mut();
                    ok(yivacy_query_run(old, &mut result));
                    let replacement = start_query(session, refresh);
                    ok(yivacy_session_apply_query(session, result, null_mut(), &mut snap));
                    assert!(snap.is_null());
                    yivacy_query_destroy(replacement);
                    let mut update = YivacyUpdate::default();
                    ok(yivacy_session_update(session, &refresh, YIVACY_QUERY_ASYNC, &mut update));
                    assert!(!(*yivacy_snapshot_view(update.snapshot)).candidates_current);
                    yivacy_snapshot_destroy(update.snapshot);
                    ok(yivacy_query_run(update.query, &mut result));
                    ok(yivacy_session_apply_query(session, result, null_mut(), &mut snap));
                    let pinned_id = find_nihao(snap);
                    let view = &*yivacy_snapshot_view(snap);
                    let candidates =
                        std::slice::from_raw_parts(view.candidates, view.candidate_count);
                    assert_eq!(candidates[0].id, pinned_id);
                    assert_ne!(candidates[0].attributes_mask & YIVACY_CANDIDATE_ATTR_PINNED, 0);
                    yivacy_snapshot_destroy(snap);

                    let mut res_buf = null_mut();
                    ok(yivacy_session_candidate_action(
                        session,
                        pinned_id,
                        YIVACY_CANDIDATE_ACTION_ADJUST_COUNT,
                        2,
                        &mut res_buf,
                    ));
                    let outcome: serde_json::Value =
                        serde_json::from_slice(&take_buffer_bytes(res_buf)).unwrap();
                    assert_eq!(outcome["code"], "nihao");
                    assert_eq!(outcome["text"], "你好");
                    assert_eq!(outcome["deleted_entries"], 0);
                    ok(yivacy_learning_store_flush(store));
                    let page = exec_store(
                        store,
                        &serde_json::json!({
                            "op": "list_entries",
                            "layer": "frequency",
                            "page_size": 10,
                            "search": "nihao"
                        }),
                    );
                    assert_eq!(page["entries"][0]["frequency"], 2);
                    close_learning_handles(store, engine, session);
                }
            }
        }

        #[cfg(feature = "engine")]
        #[test]
        fn error_message_octagram_opencc_config_json_and_token_path_work() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 50_000),
                DictionaryEntry::from_syllables("汉字", ["han", "zi"], 50_000),
            ]);
            let dict_bytes = dict.to_image_bytes().to_vec();
            // SAFETY: Every handle, pointer, and buffer is owned and released within this test.
            unsafe {
                let bad_dict = b"BAD!";
                assert_eq!(
                    yivacy_dictionary_validate(bad_dict.as_ptr(), bad_dict.len()),
                    ErrorCode::CorruptPack.as_u32()
                );
                let msg = CStr::from_ptr(yivacy_last_error_message()).to_str().unwrap();
                assert!(msg.contains("dict.truncated"), "unexpected message: {msg}");

                assert_eq!(
                    yivacy_octagram_validate(b"short".as_ptr(), 5),
                    ErrorCode::CorruptPack.as_u32()
                );
                let msg = CStr::from_ptr(yivacy_last_error_message()).to_str().unwrap();
                assert!(msg.contains("octagram.truncated"), "unexpected message: {msg}");

                let mut valid_gram = vec![0u8; 52];
                valid_gram[..17].copy_from_slice(b"Rime::Grammar/1.0");
                valid_gram[36..40].copy_from_slice(&2u32.to_le_bytes());
                valid_gram[40..44].copy_from_slice(&4i32.to_le_bytes());
                valid_gram[44..48].copy_from_slice(&0u32.to_le_bytes());
                valid_gram[48..52].copy_from_slice(&1u32.to_le_bytes());
                ok(yivacy_octagram_validate(valid_gram.as_ptr(), valid_gram.len()));
                assert_eq!(
                    CStr::from_ptr(yivacy_last_error_message()).to_str().unwrap(),
                    ""
                );

                let simplified = CString::new("汉字转换").unwrap();
                let mut converted_buf = null_mut();
                ok(yivacy_opencc_convert(
                    simplified.as_ptr(),
                    YIVACY_OPENCC_S2T,
                    &mut converted_buf,
                ));
                assert_eq!(
                    String::from_utf8(take_buffer_bytes(converted_buf)).unwrap(),
                    "漢字轉換"
                );

                let config = CString::new(
                    r#"{"extension_modes_enabled":false,"extensions":{"opencc_profile":"s2t"}}"#,
                )
                .unwrap();
                let mut opts = default_open_options();
                opts.dictionary = bytes_view(&dict_bytes);
                opts.config_json = config.as_ptr();
                let mut engine = null_mut();
                let mut stage = 0;
                ok(yivacy_engine_open(&opts, &mut engine, &mut stage));
                let mut session = null_mut();
                ok(yivacy_session_new(engine, &mut session));
                insert_text(session, "uusz1", null_mut());
                let mut snap = null_mut();
                apply_op(
                    session,
                    op(YIVACY_SESSION_OP_REFRESH_CANDIDATES, 0, null()),
                    &mut snap,
                );
                let view = &*yivacy_snapshot_view(snap);
                assert_eq!(view.teardown_policy, YIVACY_TEARDOWN_COMMIT_PREEDIT);
                let cands = std::slice::from_raw_parts(view.candidates, view.candidate_count);
                assert!(!cands.iter().any(|c| CStr::from_ptr(c.text).to_str().unwrap() == "壹"));
                yivacy_snapshot_destroy(snap);
                apply_op(session, op(YIVACY_SESSION_OP_CANCEL, 0, null()), null_mut());

                insert_text(session, "hanzi", null_mut());
                apply_op(
                    session,
                    op(YIVACY_SESSION_OP_REFRESH_CANDIDATES, 0, null()),
                    &mut snap,
                );
                let view = &*yivacy_snapshot_view(snap);
                let cands = std::slice::from_raw_parts(view.candidates, view.candidate_count);
                assert_eq!(CStr::from_ptr(cands[0].text).to_str().unwrap(), "漢字");
                yivacy_snapshot_destroy(snap);
                apply_op(session, op(YIVACY_SESSION_OP_CANCEL, 0, null()), null_mut());

                insert_text(session, "nihao", null_mut());
                apply_op(
                    session,
                    op(YIVACY_SESSION_OP_REFRESH_CANDIDATES, 0, null()),
                    &mut snap,
                );
                let view = &*yivacy_snapshot_view(snap);
                let cands = std::slice::from_raw_parts(view.candidates, view.candidate_count);
                let nihao_id = cands
                    .iter()
                    .find(|c| CStr::from_ptr(c.text).to_str().unwrap() == "你好")
                    .expect("nihao candidate should exist")
                    .id;
                yivacy_snapshot_destroy(snap);
                let mut path = YivacyTokenPathView::default();
                ok(yivacy_session_candidate_token_path(session, nihao_id, &mut path));
                assert_eq!(path.count, 1);
                let token = &*path.tokens;
                let bytes_of = |s: YivacyStr| std::slice::from_raw_parts(s.data.cast::<u8>(), s.len);
                assert_eq!(bytes_of(token.text), "你好".as_bytes());
                assert_eq!(token.reading_count, 2);
                assert_eq!(bytes_of(*token.reading), b"ni");
                assert_eq!(bytes_of(*token.reading.add(1)), b"hao");
                ok(yivacy_session_candidate_token_path(session, u32::MAX, &mut path));
                assert!(path.tokens.is_null() && path.count == 0);

                close_session(engine, session);
            }
        }
    };
}
