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
                // SAFETY: `result` is non-null and owned by this caller.
                let (image_out, report) = unsafe {
                    let view = &*yivacy_dict_compile_result_view(result);
                    let image_out = if view.image_data.is_null() {
                        assert_eq!(view.image_len, 0);
                        None
                    } else {
                        Some(std::slice::from_raw_parts(view.image_data, view.image_len).to_vec())
                    };
                    let report_cstr = CStr::from_ptr(view.report_json).to_str().unwrap();
                    assert_eq!(report_cstr.len(), view.report_json_len);
                    let report: serde_json::Value = serde_json::from_str(report_cstr).unwrap();
                    yivacy_dict_compile_result_destroy(result);
                    (image_out, Some(report))
                };
                (status, image_out, report)
            };

            let (status, image_out, report) = compile(valid_source.as_bytes());
            assert_eq!(status, YIVACY_OK);
            let image_bytes = image_out.unwrap();
            let report = report.unwrap();
            assert_eq!(report["manifest"]["total_rows"], 1);
            assert_eq!(report["warning_count"], 1);
            assert_eq!(report["manifest"]["warnings"], serde_json::json!([]));
            // SAFETY: The image byte slice remains valid for the duration of the call.
            assert_eq!(
                unsafe { yivacy_dictionary_validate(image_bytes.as_ptr(), image_bytes.len()) },
                YIVACY_OK
            );
            let in_memory = yivacy_rime_import::build_source("test.dict.yaml", valid_source.as_bytes()).unwrap();
            assert_eq!(in_memory.dictionary.to_image_bytes(), image_bytes);
            assert_eq!(
                in_memory.manifest.source_digest,
                yivacy_rime_import::sources_digest([yivacy_rime_import::DictionarySourceInput {
                    file: "test.dict.yaml",
                    bytes: valid_source.as_bytes(),
                    modified_unix_nanos: 0,
                }])
            );

            let invalid_source = format!("{header}test");
            let (status, image_out, report) = compile(invalid_source.as_bytes());
            assert_eq!(status, ErrorCode::Parse.as_u32());
            assert!(image_out.is_none());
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
            // SAFETY: Pointer points to allocated uninitialized struct.
            unsafe {
                yivacy_engine_open_options_init(opts.as_mut_ptr());
            }
            // SAFETY: Initialized by `yivacy_engine_open_options_init`.
            unsafe { opts.assume_init() }
        }

        unsafe extern "C" fn release_boxed_vec(user_data: *mut c_void) {
            if user_data.is_null() {
                return;
            }
            // SAFETY: `user_data` was produced by `Box::into_raw(Box::new((Vec<u8>, *const AtomicU64)))`.
            let boxed = unsafe { Box::from_raw(user_data.cast::<(Vec<u8>, *const AtomicU64)>()) };
            if !boxed.1.is_null() {
                // SAFETY: Counter outlives the engine/failure path in the test.
                unsafe {
                    (*boxed.1).fetch_add(1, Ordering::SeqCst);
                }
            }
        }

        fn open_test_engine(
            dict_bytes: &[u8],
            clock: bool,
            year_ctx: *mut i32,
            store: *const YivacyLearningStore,
        ) -> *mut YivacyEngine {
            let mut opts = default_open_options();
            opts.dictionary = YivacyBytesView {
                data: dict_bytes.as_ptr(),
                len: dict_bytes.len(),
                release: None,
                user_data: null_mut(),
            };
            opts.learning_store = store;
            if clock {
                opts.clock_fn = Some(fixed_clock);
                opts.clock_user_data = year_ctx.cast();
            }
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
        fn versions_and_engine_open_validation_work() {
            // SAFETY: Static NUL-terminated UTF-8 string returned by FFI.
            let ver = unsafe { CStr::from_ptr(yivacy_ffi_engine_version()) }
                .to_str()
                .unwrap();
            assert_eq!(ver, yivacy_engine::VERSION);

            let mut opts = default_open_options();
            let mut engine = null_mut();
            let mut stage = 0;

            // Invalid struct_size is rejected.
            opts.struct_size = 1;
            // SAFETY: Valid pointers with intentionally wrong `struct_size`.
            assert_eq!(
                unsafe { yivacy_engine_open(&opts, &mut engine, &mut stage) },
                ErrorCode::InvalidInput.as_u32()
            );
            assert!(engine.is_null());

            // Invalid dictionary bytes fail at dictionary stage, and release callback still fires once.
            let released = AtomicU64::new(0);
            let bad_dict = Box::new((b"bad".to_vec(), &released as *const AtomicU64));
            let bad_ptr = bad_dict.0.as_ptr();
            let bad_len = bad_dict.0.len();
            opts = default_open_options();
            opts.dictionary = YivacyBytesView {
                data: bad_ptr,
                len: bad_len,
                release: Some(release_boxed_vec),
                user_data: Box::into_raw(bad_dict).cast(),
            };
            // SAFETY: Valid pointers.
            assert_eq!(
                unsafe { yivacy_engine_open(&opts, &mut engine, &mut stage) },
                ErrorCode::CorruptPack.as_u32()
            );
            assert_eq!(stage, YIVACY_OPEN_STAGE_DICTIONARY);
            assert_eq!(released.load(Ordering::SeqCst), 1);

            // Invalid parameters JSON fails at parameters stage, and release callback on dictionary still fires once.
            let dict_released = AtomicU64::new(0);
            let valid_dict = Box::new((test_dictionary_bytes(), &dict_released as *const AtomicU64));
            let valid_ptr = valid_dict.0.as_ptr();
            let valid_len = valid_dict.0.len();
            opts.dictionary = YivacyBytesView {
                data: valid_ptr,
                len: valid_len,
                release: Some(release_boxed_vec),
                user_data: Box::into_raw(valid_dict).cast(),
            };
            let bad_params = CString::new("{invalid").unwrap();
            opts.parameters_json = bad_params.as_ptr();
            // SAFETY: Valid pointers.
            assert_eq!(
                unsafe { yivacy_engine_open(&opts, &mut engine, &mut stage) },
                ErrorCode::Parse.as_u32()
            );
            assert_eq!(stage, YIVACY_OPEN_STAGE_PARAMETERS);
            assert_eq!(dict_released.load(Ordering::SeqCst), 1);

            // Zero-copy dictionary view stays alive until engine is destroyed.
            let retained = AtomicU64::new(0);
            let retained_dict = Box::new((test_dictionary_bytes(), &retained as *const AtomicU64));
            let retained_ptr = retained_dict.0.as_ptr();
            let retained_len = retained_dict.0.len();
            opts.dictionary = YivacyBytesView {
                data: retained_ptr,
                len: retained_len,
                release: Some(release_boxed_vec),
                user_data: Box::into_raw(retained_dict).cast(),
            };
            opts.parameters_json = null();
            // SAFETY: Valid pointers.
            assert_eq!(
                unsafe { yivacy_engine_open(&opts, &mut engine, &mut stage) },
                YIVACY_OK
            );
            assert_eq!(retained.load(Ordering::SeqCst), 0);
            // SAFETY: Valid engine pointer.
            assert_eq!(unsafe { yivacy_engine_dictionary_size(engine) }, 4);
            // SAFETY: Destroy valid engine handle.
            unsafe {
                yivacy_engine_destroy(engine);
            }
            assert_eq!(retained.load(Ordering::SeqCst), 1);

            // Absent dictionary opens an empty engine.
            opts = default_open_options();
            engine = null_mut();
            // SAFETY: Valid pointers.
            assert_eq!(
                unsafe { yivacy_engine_open(&opts, &mut engine, &mut stage) },
                YIVACY_OK
            );
            // SAFETY: Valid engine pointer.
            assert_eq!(unsafe { yivacy_engine_dictionary_size(engine) }, 0);
            // SAFETY: Destroy valid engine handle.
            unsafe {
                yivacy_engine_destroy(engine);
            }
        }

        #[test]
        fn session_editing_utf8_cursor_partial_selection_and_commit_work() {
            let dict_bytes = test_dictionary_bytes();
            let engine = open_test_engine(&dict_bytes, false, null_mut(), null());

            let mut session = null_mut();
            // SAFETY: Valid engine handle and writable out pointer.
            assert_eq!(unsafe { yivacy_session_new(engine, &mut session) }, YIVACY_OK);

            let input = CString::new("nihaoshijie").unwrap();
            let mut snap = null_mut();
            // SAFETY: Valid session, C string, and out snapshot.
            assert_eq!(
                unsafe { yivacy_session_edit_insert_text(session, input.as_ptr(), &mut snap) },
                YIVACY_OK
            );
            // SAFETY: Valid snapshot pointer.
            let view = unsafe { &*yivacy_snapshot_view(snap) };
            assert_eq!(view.status, YIVACY_SNAPSHOT_STATUS_COMPOSING);
            assert!(!view.candidates_current);
            assert_eq!(view.cursor_utf16, 11);
            assert_eq!(view.cursor_utf8_bytes, 11);
            // SAFETY: Destroy snapshot before reuse.
            unsafe {
                yivacy_snapshot_destroy(snap);
            }

            // Refresh candidates and verify annotations and selection.
            // SAFETY: Valid session and writable out snapshot.
            assert_eq!(
                unsafe { yivacy_session_refresh_candidates(session, &mut snap) },
                YIVACY_OK
            );
            // SAFETY: Valid snapshot pointer.
            let view = unsafe { &*yivacy_snapshot_view(snap) };
            assert_eq!(view.status, YIVACY_SNAPSHOT_STATUS_CANDIDATE_VISIBLE);
            assert!(view.candidates_current);
            assert!(view.candidate_count >= 2);
            // SAFETY: `candidates` has `candidate_count` elements.
            let cands = unsafe { std::slice::from_raw_parts(view.candidates, view.candidate_count) };
            let partial = cands
                .iter()
                .find(|c| {
                    // SAFETY: `c.text` is NUL-terminated UTF-8.
                    unsafe { CStr::from_ptr(c.text) }.to_str().unwrap() == "你好"
                })
                .expect("partial candidate 你好 should exist");
            let partial_id = partial.id;
            // SAFETY: Destroy snapshot.
            unsafe {
                yivacy_snapshot_destroy(snap);
            }

            // Partial selection locks "你好" (6 UTF-8 bytes vs 2 UTF-16 code units).
            // SAFETY: Valid session and writable out snapshot.
            assert_eq!(
                unsafe { yivacy_session_select_candidate_deferred(session, partial_id, &mut snap) },
                YIVACY_OK
            );
            // SAFETY: Valid snapshot pointer.
            let view = unsafe { &*yivacy_snapshot_view(snap) };
            // SAFETY: `view.preedit` is NUL-terminated UTF-8.
            let preedit = unsafe { CStr::from_ptr(view.preedit) }.to_str().unwrap();
            assert_eq!(preedit, "你好shijie");
            assert_eq!(view.cursor_utf16, 8);
            assert_eq!(view.cursor_utf8_bytes, "你好shijie".len());
            assert!(!view.committed.has_commit);
            // SAFETY: Destroy snapshot.
            unsafe {
                yivacy_snapshot_destroy(snap);
            }

            // Refresh remaining "shijie" and commit full phrase "你好世界".
            // SAFETY: Valid session and writable out snapshot.
            assert_eq!(
                unsafe { yivacy_session_refresh_candidates(session, &mut snap) },
                YIVACY_OK
            );
            // SAFETY: Destroy snapshot.
            unsafe {
                yivacy_snapshot_destroy(snap);
            }
            // SAFETY: Valid session and writable out snapshot.
            assert_eq!(unsafe { yivacy_session_commit(session, &mut snap) }, YIVACY_OK);
            // SAFETY: Valid snapshot pointer.
            let view = unsafe { &*yivacy_snapshot_view(snap) };
            assert!(view.committed.has_commit);
            // SAFETY: `view.committed.text` is non-null when `has_commit` is true.
            let committed = unsafe { CStr::from_ptr(view.committed.text) }
                .to_str()
                .unwrap();
            assert_eq!(committed, "你好世界");
            assert_eq!(view.status, YIVACY_SNAPSHOT_STATUS_IDLE);

            // SAFETY: Clean up remaining handles.
            unsafe {
                yivacy_snapshot_destroy(snap);
                yivacy_session_destroy(session);
                yivacy_engine_destroy(engine);
            }
        }

        #[test]
        fn async_query_cancellation_and_thread_affinity_work() {
            let dict_bytes = test_dictionary_bytes();
            let engine = open_test_engine(&dict_bytes, false, null_mut(), null());

            let mut session = null_mut();
            // SAFETY: Valid engine and out pointer.
            assert_eq!(unsafe { yivacy_session_new(engine, &mut session) }, YIVACY_OK);

            // Calling session APIs off the creator thread returns InvalidHandle.
            let session_addr = session as usize;
            let cross_thread_code = std::thread::spawn(move || {
                // SAFETY: Deliberately testing cross-thread rejection; handle remains alive on main thread.
                unsafe { yivacy_session_edit_char(session_addr as *mut YivacySession, 'n' as u32, null_mut()) }
            })
            .join()
            .unwrap();
            assert_eq!(cross_thread_code, ErrorCode::InvalidHandle.as_u32());

            // Run async candidate query on worker thread.
            // SAFETY: Valid session.
            assert_eq!(
                unsafe { yivacy_session_edit_char(session, 'n' as u32, null_mut()) },
                YIVACY_OK
            );
            let nihao = CString::new("ihao").unwrap();
            // SAFETY: Valid session and UTF-8 string.
            assert_eq!(
                unsafe { yivacy_session_edit_insert_text(session, nihao.as_ptr(), null_mut()) },
                YIVACY_OK
            );
            let mut query = null_mut();
            // SAFETY: Valid session and out query pointer.
            assert_eq!(
                unsafe { yivacy_session_prepare_query(session, &mut query) },
                YIVACY_OK
            );
            assert!(!query.is_null());

            let query_addr = query as usize;
            let result_addr = std::thread::spawn(move || {
                let mut result = null_mut();
                // SAFETY: `query` ownership transfers to `yivacy_query_run`.
                let code = unsafe {
                    yivacy_query_run(query_addr as *mut YivacyCandidateQuery, &mut result)
                };
                assert_eq!(code, YIVACY_OK);
                assert!(!result.is_null());
                result as usize
            })
            .join()
            .unwrap();

            let mut applied = false;
            let mut snap = null_mut();
            // SAFETY: `result` ownership transfers to `yivacy_session_apply_query`.
            assert_eq!(
                unsafe {
                    yivacy_session_apply_query(
                        session,
                        result_addr as *mut YivacyCandidateQueryResult,
                        &mut applied,
                        &mut snap,
                    )
                },
                YIVACY_OK
            );
            assert!(applied);
            assert!(!snap.is_null());
            // SAFETY: Valid snapshot pointer.
            let view = unsafe { &*yivacy_snapshot_view(snap) };
            assert_eq!(view.status, YIVACY_SNAPSHOT_STATUS_CANDIDATE_VISIBLE);
            assert!(view.candidates_current);
            // SAFETY: Clean up snapshot.
            unsafe {
                yivacy_snapshot_destroy(snap);
            }

            // A query cancelled before execution yields NULL result; stale result yields applied=false.
            let mut stale_query = null_mut();
            // SAFETY: Valid session and out query pointer.
            assert_eq!(
                unsafe { yivacy_session_prepare_query(session, &mut stale_query) },
                YIVACY_OK
            );
            let mut stale_result = null_mut();
            // SAFETY: Valid query and out result.
            assert_eq!(
                unsafe { yivacy_query_run(stale_query, &mut stale_result) },
                YIVACY_OK
            );
            // Editing advances revision and cancels pending token.
            // SAFETY: Valid session.
            assert_eq!(
                unsafe { yivacy_session_edit_backspace(session, null_mut()) },
                YIVACY_OK
            );
            let mut stale_applied = true;
            let mut stale_snap = null_mut();
            // SAFETY: Valid session and owned `stale_result`.
            assert_eq!(
                unsafe {
                    yivacy_session_apply_query(
                        session,
                        stale_result,
                        &mut stale_applied,
                        &mut stale_snap,
                    )
                },
                YIVACY_OK
            );
            assert!(!stale_applied);
            assert!(stale_snap.is_null());

            // SAFETY: Clean up remaining handles.
            unsafe {
                yivacy_session_destroy(session);
                yivacy_engine_destroy(engine);
            }
        }

        #[test]
        fn clock_callback_powers_time_mode() {
            let dict_bytes = test_dictionary_bytes();
            let mut year = 2027i32;
            let engine = open_test_engine(&dict_bytes, true, &mut year, null());

            let mut session = null_mut();
            // SAFETY: Valid engine and out session.
            assert_eq!(unsafe { yivacy_session_new(engine, &mut session) }, YIVACY_OK);

            let cmd = CString::new("uusj").unwrap();
            // SAFETY: Valid session and C string.
            assert_eq!(
                unsafe { yivacy_session_edit_insert_text(session, cmd.as_ptr(), null_mut()) },
                YIVACY_OK
            );
            let mut snap = null_mut();
            // SAFETY: Valid session and out snapshot.
            assert_eq!(
                unsafe { yivacy_session_refresh_candidates(session, &mut snap) },
                YIVACY_OK
            );
            // SAFETY: Valid snapshot.
            let view = unsafe { &*yivacy_snapshot_view(snap) };
            assert!(view.candidate_count > 0);
            // SAFETY: `candidates` has `candidate_count` elements.
            let cands = unsafe { std::slice::from_raw_parts(view.candidates, view.candidate_count) };
            let has_2027 = cands.iter().any(|c| {
                // SAFETY: `c.text` is NUL-terminated UTF-8.
                unsafe { CStr::from_ptr(c.text) }
                    .to_str()
                    .unwrap()
                    .contains("2027")
            });
            assert!(has_2027);

            let ctx_text = CString::new("我们今天去").unwrap();
            // SAFETY: Valid session and C string.
            assert_eq!(
                unsafe { yivacy_session_set_left_context(session, ctx_text.as_ptr()) },
                YIVACY_OK
            );

            // The context change invalidates the displayed candidates before cancellation.
            // SAFETY: The session is live and each operation returns an owned snapshot.
            unsafe {
                let mut cleared = null_mut();
                assert_eq!(yivacy_session_cancel(session, &mut cleared), YIVACY_OK);
                assert!((*yivacy_snapshot_view(cleared)).candidates_changed);
                yivacy_snapshot_destroy(cleared);

                assert_eq!(yivacy_session_reset(session, &mut cleared), YIVACY_OK);
                assert!(!(*yivacy_snapshot_view(cleared)).candidates_changed);
                yivacy_snapshot_destroy(cleared);
            }

            // SAFETY: Destroy handles.
            unsafe {
                yivacy_snapshot_destroy(snap);
                yivacy_session_destroy(session);
                yivacy_engine_destroy(engine);
            }
        }

        #[cfg(feature = "user-learning")]
        #[test]
        fn learning_store_lifecycle_export_merge_and_clear_work() {
            let dir = TempDir::new("learning-store");
            let dict_bytes = test_dictionary_bytes();
            let db_path = CString::new(dir.0.join("user.db").to_str().unwrap()).unwrap();

            let mut store = null_mut();
            // SAFETY: Valid path and writable out store.
            assert_eq!(
                unsafe { yivacy_learning_store_open(db_path.as_ptr(), &mut store) },
                YIVACY_OK
            );
            assert!(!store.is_null());

            let engine = open_test_engine(&dict_bytes, false, null_mut(), store);
            let mut session = null_mut();
            // SAFETY: Valid engine and out session.
            assert_eq!(unsafe { yivacy_session_new(engine, &mut session) }, YIVACY_OK);

            let input = CString::new("nihao").unwrap();
            // SAFETY: Valid session and string.
            assert_eq!(
                unsafe { yivacy_session_edit_insert_text(session, input.as_ptr(), null_mut()) },
                YIVACY_OK
            );
            // SAFETY: Valid session.
            assert_eq!(
                unsafe { yivacy_session_refresh_candidates(session, null_mut()) },
                YIVACY_OK
            );
            // SAFETY: Valid session.
            assert_eq!(unsafe { yivacy_session_commit(session, null_mut()) }, YIVACY_OK);
            // SAFETY: Valid store.
            assert_eq!(unsafe { yivacy_learning_store_flush(store) }, YIVACY_OK);

            let mut export_buf = null_mut();
            // SAFETY: Valid store and writable output.
            assert_eq!(
                unsafe { yivacy_learning_store_export_json(store, &mut export_buf) },
                YIVACY_OK
            );
            assert!(!export_buf.is_null());
            // SAFETY: `export_buf` is valid; `view.data` covers `view.len` readable bytes plus NUL.
            let exported = unsafe {
                let view = &*yivacy_buffer_view(export_buf);
                assert!(view.len > 0);
                let slice = std::slice::from_raw_parts(view.data, view.len).to_vec();
                assert_eq!(
                    CStr::from_ptr(view.data.cast()).to_bytes().len(),
                    view.len
                );
                yivacy_buffer_destroy(export_buf);
                slice
            };

            let mut list_buf = null_mut();
            // SAFETY: Valid store and writable output.
            assert_eq!(
                unsafe {
                    yivacy_learning_store_list_entries(
                        store,
                        YIVACY_USER_CLEAR_FREQUENCY,
                        0,
                        20,
                        YIVACY_USER_SORT_ALPHABETICAL,
                        null(),
                        &mut list_buf,
                    )
                },
                YIVACY_OK
            );
            assert!(!list_buf.is_null());
            // SAFETY: `list_buf` is valid and NUL-terminated.
            let page: serde_json::Value = unsafe {
                let view = &*yivacy_buffer_view(list_buf);
                let json = CStr::from_ptr(view.data.cast()).to_str().unwrap();
                let parsed = serde_json::from_str(json).unwrap();
                yivacy_buffer_destroy(list_buf);
                parsed
            };
            assert_eq!(page["entries"].as_array().unwrap().len(), 1);
            let entry_code = CString::new("nihao").unwrap();
            let entry_text = CString::new("你好").unwrap();
            let mut missing_rows = 7u64;
            // SAFETY: Valid store, C strings, and writable output.
            assert_eq!(
                unsafe {
                    yivacy_learning_store_delete_entry(
                        store,
                        entry_code.as_ptr(),
                        entry_text.as_ptr(),
                        &mut missing_rows,
                    )
                },
                YIVACY_OK
            );
            assert_eq!(missing_rows, 0);
            let permanent = serde_json::to_vec(&serde_json::json!({
                "entries": [{
                    "layer": "permanent", "code": "nihao", "text": "你好",
                    "reading": ["ni", "hao"], "frequency": 3,
                    "effective_frequency": 3.0, "source": null,
                }],
                "context_bigrams": [{
                    "previous_word": "你", "next_word": "好", "frequency": 3, "effective_frequency": 3.0
                }], "overrides": [],
            })).unwrap();
            // SAFETY: Valid store and readable JSON buffer.
            assert_eq!(
                unsafe { yivacy_learning_store_merge_json(store, permanent.as_ptr(), permanent.len()) },
                YIVACY_OK
            );
            let mut deleted_rows = 0u64;
            // SAFETY: Valid store, C strings, and writable output.
            assert_eq!(
                unsafe {
                    yivacy_learning_store_delete_entry(
                        store,
                        entry_code.as_ptr(),
                        entry_text.as_ptr(),
                        &mut deleted_rows,
                    )
                },
                YIVACY_OK
            );
            assert_eq!(deleted_rows, 1);
            let mut repeated_rows = 7u64;
            // SAFETY: Valid store, C strings, and writable output.
            assert_eq!(
                unsafe {
                    yivacy_learning_store_delete_entry(
                        store,
                        entry_code.as_ptr(),
                        entry_text.as_ptr(),
                        &mut repeated_rows,
                    )
                },
                YIVACY_OK
            );
            assert_eq!(repeated_rows, 0);
            let mut after_delete_buf = null_mut();
            // SAFETY: Valid store and writable output.
            assert_eq!(
                unsafe {
                    yivacy_learning_store_list_entries(
                        store,
                        YIVACY_USER_CLEAR_FREQUENCY,
                        0,
                        20,
                        YIVACY_USER_SORT_ALPHABETICAL,
                        null(),
                        &mut after_delete_buf,
                    )
                },
                YIVACY_OK
            );
            // SAFETY: `after_delete_buf` is valid.
            let after_page: serde_json::Value = unsafe {
                let view = &*yivacy_buffer_view(after_delete_buf);
                let json = CStr::from_ptr(view.data.cast()).to_str().unwrap();
                let parsed = serde_json::from_str(json).unwrap();
                yivacy_buffer_destroy(after_delete_buf);
                parsed
            };
            assert_eq!(after_page, page);

            // SAFETY: Valid store.
            assert_eq!(
                unsafe { yivacy_learning_store_clear(store, YIVACY_USER_CLEAR_CONTEXT_BIGRAM) },
                YIVACY_OK
            );
            // SAFETY: The store is live and the output buffer is released after parsing.
            let after_clear: serde_json::Value = unsafe {
                let mut buffer = null_mut();
                assert_eq!(yivacy_learning_store_export_json(store, &mut buffer), YIVACY_OK);
                let view = &*yivacy_buffer_view(buffer);
                let data = serde_json::from_slice(std::slice::from_raw_parts(view.data, view.len)).unwrap();
                yivacy_buffer_destroy(buffer);
                data
            };
            assert_eq!(after_clear["context_bigrams"], serde_json::json!([]));
            assert_eq!(after_clear["entries"].as_array().unwrap().len(), 1);
            // SAFETY: Valid store.
            assert_eq!(
                unsafe { yivacy_learning_store_clear(store, YIVACY_USER_CLEAR_ALL) },
                YIVACY_OK
            );
            // SAFETY: Valid store and buffer.
            assert_eq!(
                unsafe { yivacy_learning_store_merge_json(store, exported.as_ptr(), exported.len()) },
                YIVACY_OK
            );

            let ctx_text = CString::new("我们今天去").unwrap();
            // SAFETY: Valid session and C string.
            assert_eq!(
                unsafe { yivacy_session_set_left_context(session, ctx_text.as_ptr()) },
                YIVACY_OK
            );

            // SAFETY: Destroy handles.
            unsafe {
                yivacy_session_destroy(session);
                yivacy_engine_destroy(engine);
                yivacy_learning_store_destroy(store);
            }
        }

        #[cfg(feature = "user-learning")]
        #[test]
        fn learning_store_list_applies_sort_and_search() {
            let dir = TempDir::new("learning-page");
            let dict_bytes = test_dictionary_bytes();
            let db_path = CString::new(dir.0.join("user.db").to_str().unwrap()).unwrap();

            let mut store = null_mut();
            // SAFETY: Valid path and writable out store.
            assert_eq!(
                unsafe { yivacy_learning_store_open(db_path.as_ptr(), &mut store) },
                YIVACY_OK
            );
            let engine = open_test_engine(&dict_bytes, false, null_mut(), store);
            let mut session = null_mut();
            // SAFETY: Valid engine and out session.
            assert_eq!(unsafe { yivacy_session_new(engine, &mut session) }, YIVACY_OK);

            // 世界 is learned first and 你好 twice, so the three orderings disagree.
            for code in ["shijie", "nihao", "nihao"] {
                let input = CString::new(code).unwrap();
                // SAFETY: Valid session and C string.
                assert_eq!(
                    unsafe {
                        yivacy_session_edit_insert_text(session, input.as_ptr(), null_mut())
                    },
                    YIVACY_OK
                );
                // SAFETY: Valid session.
                assert_eq!(
                    unsafe { yivacy_session_refresh_candidates(session, null_mut()) },
                    YIVACY_OK
                );
                // SAFETY: Valid session.
                assert_eq!(
                    unsafe { yivacy_session_commit(session, null_mut()) },
                    YIVACY_OK
                );
            }
            // SAFETY: Valid store.
            assert_eq!(unsafe { yivacy_learning_store_flush(store) }, YIVACY_OK);

            let texts = |sort: u32, search: *const std::ffi::c_char| -> (Vec<String>, u64) {
                let mut buf = null_mut();
                // SAFETY: Valid store, sort selector, nullable search and writable output.
                assert_eq!(
                    unsafe {
                        yivacy_learning_store_list_entries(
                            store,
                            YIVACY_USER_CLEAR_FREQUENCY,
                            0,
                            20,
                            sort,
                            search,
                            &mut buf,
                        )
                    },
                    YIVACY_OK
                );
                assert!(!buf.is_null());
                // SAFETY: `buf` is valid and NUL-terminated.
                let page: serde_json::Value = unsafe {
                    let view = &*yivacy_buffer_view(buf);
                    let json = CStr::from_ptr(view.data.cast()).to_str().unwrap();
                    let parsed = serde_json::from_str(json).unwrap();
                    yivacy_buffer_destroy(buf);
                    parsed
                };
                let rows = page["entries"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|row| row["text"].as_str().unwrap().to_owned())
                    .collect();
                (rows, page["total_count"].as_u64().unwrap())
            };

            assert_eq!(
                texts(YIVACY_USER_SORT_INSERTION, null()),
                (vec!["世界".to_owned(), "你好".to_owned()], 2)
            );
            assert_eq!(
                texts(YIVACY_USER_SORT_ALPHABETICAL, null()),
                (vec!["你好".to_owned(), "世界".to_owned()], 2)
            );
            assert_eq!(
                texts(YIVACY_USER_SORT_FREQUENCY, null()),
                (vec!["你好".to_owned(), "世界".to_owned()], 2)
            );

            // The needle is trimmed, matches code case-insensitively, and reports the
            // filtered total.
            let code_needle = CString::new("  SHI  ").unwrap();
            assert_eq!(
                texts(YIVACY_USER_SORT_ALPHABETICAL, code_needle.as_ptr()),
                (vec!["世界".to_owned()], 1)
            );
            let text_needle = CString::new("你").unwrap();
            assert_eq!(
                texts(YIVACY_USER_SORT_ALPHABETICAL, text_needle.as_ptr()),
                (vec!["你好".to_owned()], 1)
            );
            let missing_needle = CString::new("zzz").unwrap();
            assert_eq!(
                texts(YIVACY_USER_SORT_ALPHABETICAL, missing_needle.as_ptr()),
                (Vec::new(), 0)
            );

            // Unknown sort selectors are rejected without writing an output buffer.
            let mut bad_buf = null_mut();
            // SAFETY: Valid store and writable output.
            assert_eq!(
                unsafe {
                    yivacy_learning_store_list_entries(
                        store,
                        YIVACY_USER_CLEAR_FREQUENCY,
                        0,
                        8,
                        99,
                        null(),
                        &mut bad_buf,
                    )
                },
                ErrorCode::InvalidInput.as_u32()
            );
            assert!(bad_buf.is_null());

            // SAFETY: Destroy handles.
            unsafe {
                yivacy_session_destroy(session);
                yivacy_engine_destroy(engine);
                yivacy_learning_store_destroy(store);
            }
        }

        #[cfg(not(feature = "neural-reranker"))]
        #[test]
        fn disabled_neural_reranker_fails_at_reranker_stage() {
            let dict_bytes = test_dictionary_bytes();
            let dummy = b"dummy";

            let mut opts = default_open_options();
            opts.dictionary = YivacyBytesView {
                data: dict_bytes.as_ptr(),
                len: dict_bytes.len(),
                release: None,
                user_data: null_mut(),
            };
            opts.reranker_onnx = YivacyBytesView {
                data: dummy.as_ptr(),
                len: dummy.len(),
                release: None,
                user_data: null_mut(),
            };
            opts.reranker_tokenizer = opts.reranker_onnx;
            opts.reranker_weights = opts.reranker_onnx;

            let mut engine = null_mut();
            let mut stage = YIVACY_OPEN_STAGE_NONE;
            // SAFETY: Valid options and out pointers.
            let code = unsafe { yivacy_engine_open(&opts, &mut engine, &mut stage) };
            assert_eq!(code, ErrorCode::UnsupportedPack.as_u32());
            assert_eq!(stage, YIVACY_OPEN_STAGE_RERANKER);
            assert!(engine.is_null());
        }

        #[cfg(feature = "neural-reranker")]
        fn open_test_engine_with_reranker(dict_bytes: &[u8], store: *const YivacyLearningStore) -> *mut YivacyEngine {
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
            let onnx = std::fs::read(dir.join("yivacyime_lm_v3.int8.onnx")).unwrap();
            let tokenizer = std::fs::read(dir.join("tokenizer.json")).unwrap();
            let weights = std::fs::read(root.join("tests/fixtures/reranker-linear.json")).unwrap();

            let mut opts = default_open_options();
            opts.dictionary = YivacyBytesView {
                data: dict_bytes.as_ptr(),
                len: dict_bytes.len(),
                release: None,
                user_data: null_mut(),
            };
            opts.learning_store = store;
            opts.reranker_onnx = YivacyBytesView {
                data: onnx.as_ptr(),
                len: onnx.len(),
                release: None,
                user_data: null_mut(),
            };
            opts.reranker_tokenizer = YivacyBytesView {
                data: tokenizer.as_ptr(),
                len: tokenizer.len(),
                release: None,
                user_data: null_mut(),
            };
            opts.reranker_weights = YivacyBytesView {
                data: weights.as_ptr(),
                len: weights.len(),
                release: None,
                user_data: null_mut(),
            };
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

        #[cfg(feature = "user-learning")]
        #[test]
        fn prediction_uses_learned_words_with_and_without_model() {
            let dir = TempDir::new("prediction");
            let path = CString::new(dir.0.join("user.db").to_str().unwrap()).unwrap();
            let dict = test_dictionary_bytes();
            let mut store = null_mut();
            // SAFETY: The path is valid and the output pointer is writable.
            assert_eq!(unsafe { yivacy_learning_store_open(path.as_ptr(), &mut store) }, YIVACY_OK);
            let predict = |engine| {
                let mut handle = null_mut();
                // SAFETY: Both engines remain live during calls. Copy the view before destruction.
                unsafe {
                    assert_eq!(yivacy_engine_predict_next(engine, c"今天天气".as_ptr(), 3, &mut handle), YIVACY_OK);
                    let list = &*yivacy_prediction_view(handle);
                    assert!(list.count >= 2);
                    let rows = std::slice::from_raw_parts(list.predictions, list.count).iter()
                        .map(|row| (CStr::from_ptr(row.text).to_str().unwrap().to_owned(), row.logit))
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
            })).unwrap();
            // SAFETY: The store and JSON bytes are live throughout the merge.
            assert_eq!(unsafe { yivacy_learning_store_merge_json(store, data.as_ptr(), data.len()) }, YIVACY_OK);
            let engine = open_test_engine(&dict, false, null_mut(), store);
            let learned = predict(engine);
            assert_eq!(learned.len(), 2);
            assert_eq!(learned[1].0, word);
            #[cfg(feature = "neural-reranker")]
            {
                let fused = predict(model);
                assert_eq!(fused[0].0, character);
                assert!(fused[0].1 > original);
                assert_eq!(fused[1].0, word);
                // SAFETY: Release the model engine once after its last use.
                unsafe { yivacy_engine_destroy(model) };
            }
            // SAFETY: Both remaining handles are owned by this test.
            unsafe {
                yivacy_engine_destroy(engine);
                yivacy_learning_store_destroy(store);
            }
        }

        #[test]
        fn prediction_rejects_null_and_invalid_arguments() {
            let dict_bytes = test_dictionary_bytes();
            let engine = open_test_engine(&dict_bytes, false, null_mut(), null());

            // A null output slot is rejected.
            // SAFETY: Deliberately testing a null output slot.
            assert_eq!(
                unsafe { yivacy_engine_predict_next(engine, null(), 4, null_mut()) },
                ErrorCode::InvalidInput.as_u32()
            );

            // A null engine is rejected after the output slot is cleared.
            let mut prediction = null_mut();
            // SAFETY: Writable out pointer with a null engine.
            assert_eq!(
                unsafe { yivacy_engine_predict_next(null(), null(), 4, &mut prediction) },
                ErrorCode::InvalidHandle.as_u32()
            );
            assert!(prediction.is_null());

            // Context bytes that are not UTF-8 are rejected.
            let invalid = CString::new([0x80u8]).unwrap();
            // SAFETY: Valid engine and writable out pointer; `invalid` is not UTF-8.
            assert_eq!(
                unsafe { yivacy_engine_predict_next(engine, invalid.as_ptr(), 4, &mut prediction) },
                ErrorCode::InvalidInput.as_u32()
            );
            assert!(prediction.is_null());

            // An engine without a reranker model cannot predict.
            let context = CString::new("今天天气").unwrap();
            // SAFETY: Valid engine, UTF-8 context, and writable out pointer.
            assert_eq!(
                unsafe { yivacy_engine_predict_next(engine, context.as_ptr(), 4, &mut prediction) },
                ErrorCode::UnsupportedPack.as_u32()
            );
            assert!(prediction.is_null());

            // Null views and destroys are no-ops.
            // SAFETY: Null handles are accepted by both accessors.
            unsafe {
                assert!(yivacy_prediction_view(null()).is_null());
                yivacy_prediction_destroy(null_mut());
            }

            // SAFETY: Destroy the engine handle.
            unsafe {
                yivacy_engine_destroy(engine);
            }
        }

        #[cfg(feature = "neural-reranker")]
        #[test]
        fn prediction_round_trips_ranked_characters() {
            let dict_bytes = test_dictionary_bytes();
            let engine = open_test_engine_with_reranker(&dict_bytes, null());
            let context = CString::new("今天天气").unwrap();

            let mut prediction = null_mut();
            // SAFETY: Valid engine, UTF-8 context, and writable out pointer.
            assert_eq!(
                unsafe { yivacy_engine_predict_next(engine, context.as_ptr(), 5, &mut prediction) },
                YIVACY_OK
            );
            // SAFETY: Non-null handle returned by `yivacy_engine_predict_next`.
            let list = unsafe { &*yivacy_prediction_view(prediction) };
            assert!(list.count > 0);
            assert!(list.count <= 5);
            // SAFETY: `list.predictions` has `list.count` elements.
            let views = unsafe { std::slice::from_raw_parts(list.predictions, list.count) };
            let mut logits = Vec::new();
            for view in views {
                // SAFETY: `text` is a NUL-terminated UTF-8 single character.
                let text = unsafe { CStr::from_ptr(view.text) }.to_str().unwrap();
                assert_eq!(text.chars().count(), 1);
                logits.push(view.logit);
            }
            assert!(logits.windows(2).all(|pair| pair[0] >= pair[1]));
            // SAFETY: Destroy the prediction handle.
            unsafe {
                yivacy_prediction_destroy(prediction);
            }

            // `top_k == 0` returns an empty list with a null array.
            let mut empty = null_mut();
            // SAFETY: Valid engine and writable out pointer.
            assert_eq!(
                unsafe { yivacy_engine_predict_next(engine, context.as_ptr(), 0, &mut empty) },
                YIVACY_OK
            );
            // SAFETY: Non-null handle returned by `yivacy_engine_predict_next`.
            let list = unsafe { &*yivacy_prediction_view(empty) };
            assert_eq!(list.count, 0);
            assert!(list.predictions.is_null());
            // SAFETY: Destroy the prediction handle.
            unsafe {
                yivacy_prediction_destroy(empty);
            }

            // A null context predicts from an empty context.
            let mut bare = null_mut();
            // SAFETY: Null context is an empty context and the out pointer is writable.
            assert_eq!(
                unsafe { yivacy_engine_predict_next(engine, null(), 3, &mut bare) },
                YIVACY_OK
            );
            // SAFETY: Non-null handle returned by `yivacy_engine_predict_next`.
            assert_eq!(unsafe { &*yivacy_prediction_view(bare) }.count, 3);
            // SAFETY: Destroy the prediction handle.
            unsafe {
                yivacy_prediction_destroy(bare);
            }

            // SAFETY: Destroy the engine handle.
            unsafe {
                yivacy_engine_destroy(engine);
            }
        }

        #[test]
        fn correction_candidates_reject_candidate_actions_with_invalid_input() {
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("北", ["bei"], 1_000),
                DictionaryEntry::from_syllables("京", ["jing"], 1_000),
                DictionaryEntry::from_syllables("北京", ["bei", "jing"], 2_000),
            ]);
            let dict_bytes = dict.to_image_bytes().to_vec();
            let engine = open_test_engine(&dict_bytes, false, null_mut(), null());

            let mut session = null_mut();
            // SAFETY: Valid engine handle and writable out pointer.
            assert_eq!(unsafe { yivacy_session_new(engine, &mut session) }, YIVACY_OK);

            let input = CString::new("bejiing").unwrap();
            let mut snap = null_mut();
            // SAFETY: Valid session, C string, and out snapshot.
            assert_eq!(
                unsafe { yivacy_session_edit_insert_text(session, input.as_ptr(), &mut snap) },
                YIVACY_OK
            );
            // SAFETY: Destroy snapshot before reuse.
            unsafe {
                yivacy_snapshot_destroy(snap);
            }
            // SAFETY: Valid session and writable out snapshot.
            assert_eq!(
                unsafe { yivacy_session_refresh_candidates(session, &mut snap) },
                YIVACY_OK
            );
            let correction_id = {
                // SAFETY: Valid snapshot pointer.
                let view = unsafe { &*yivacy_snapshot_view(snap) };
                // SAFETY: `candidates` has `candidate_count` elements.
                let cands =
                    unsafe { std::slice::from_raw_parts(view.candidates, view.candidate_count) };
                cands
                    .iter()
                    .find(|c| c.attributes_mask & YIVACY_CANDIDATE_ATTR_CORRECTION != 0)
                    .map(|c| c.id)
                    .expect("transposed input should produce a correction candidate")
            };
            // SAFETY: Destroy snapshot.
            unsafe {
                yivacy_snapshot_destroy(snap);
            }

            let mut result = null_mut();
            // SAFETY: Valid session, writable out pointer; the action is rejected.
            assert_eq!(
                unsafe {
                    yivacy_session_candidate_action(
                        session,
                        correction_id,
                        YIVACY_CANDIDATE_ACTION_BLOCK,
                        &mut result,
                    )
                },
                ErrorCode::InvalidInput.as_u32()
            );
            assert!(result.is_null());

            // SAFETY: Clean up remaining handles.
            unsafe {
                yivacy_session_destroy(session);
                yivacy_engine_destroy(engine);
            }
        }

        #[cfg(feature = "user-learning")]
        #[test]
        fn pinned_candidates_report_the_pinned_attribute_after_refresh() {
            let dir = TempDir::new("pin-attribute");
            let dict_bytes = test_dictionary_bytes();
            let db_path = CString::new(dir.0.join("user.db").to_str().unwrap()).unwrap();

            let mut store = null_mut();
            // SAFETY: Valid path and writable out store.
            assert_eq!(
                unsafe { yivacy_learning_store_open(db_path.as_ptr(), &mut store) },
                YIVACY_OK
            );
            let engine = open_test_engine(&dict_bytes, false, null_mut(), store);
            let mut session = null_mut();
            // SAFETY: Valid engine and out session.
            assert_eq!(unsafe { yivacy_session_new(engine, &mut session) }, YIVACY_OK);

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
            let find_nihao = |snap: *const YivacySnapshot| {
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
            };
            let candidate_id = find_nihao(snap);
            // SAFETY: Destroy snapshot before reuse.
            unsafe {
                yivacy_snapshot_destroy(snap);
            }

            // SAFETY: Valid session; the action is applied to its own candidate.
            assert_eq!(
                unsafe {
                    yivacy_session_candidate_action(
                        session,
                        candidate_id,
                        YIVACY_CANDIDATE_ACTION_PIN,
                        null_mut(),
                    )
                },
                YIVACY_OK
            );
            // SAFETY: Valid session and writable out snapshot.
            assert_eq!(
                unsafe { yivacy_session_refresh_candidates(session, &mut snap) },
                YIVACY_OK
            );
            assert_eq!(find_nihao(snap), {
                // SAFETY: Valid snapshot pointer.
                let view = unsafe { &*yivacy_snapshot_view(snap) };
                // SAFETY: A pinned nonempty list has at least one candidate.
                unsafe { (*view.candidates).id }
            });
            // SAFETY: Valid snapshot pointer.
            let view = unsafe { &*yivacy_snapshot_view(snap) };
            // SAFETY: `candidates` has `candidate_count` elements.
            let candidates =
                unsafe { std::slice::from_raw_parts(view.candidates, view.candidate_count) };
            assert_ne!(candidates[0].attributes_mask & YIVACY_CANDIDATE_ATTR_PINNED, 0);

            // SAFETY: Clean up remaining handles.
            unsafe {
                yivacy_snapshot_destroy(snap);
                yivacy_session_destroy(session);
                yivacy_engine_destroy(engine);
                yivacy_learning_store_destroy(store);
            }
        }

        #[cfg(feature = "user-learning")]
        #[test]
        fn candidate_adjust_count_writes_the_dynamic_frequency_layer() {
            let dir = TempDir::new("adjust-count");
            let dict_bytes = test_dictionary_bytes();
            let db_path = CString::new(dir.0.join("user.db").to_str().unwrap()).unwrap();

            let mut store = null_mut();
            // SAFETY: Valid path and writable out store.
            assert_eq!(
                unsafe { yivacy_learning_store_open(db_path.as_ptr(), &mut store) },
                YIVACY_OK
            );
            let engine = open_test_engine(&dict_bytes, false, null_mut(), store);
            let mut session = null_mut();
            // SAFETY: Valid engine and out session.
            assert_eq!(unsafe { yivacy_session_new(engine, &mut session) }, YIVACY_OK);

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
            let candidate_id = {
                // SAFETY: Valid snapshot pointer.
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
            };
            // SAFETY: Destroy snapshot before reuse.
            unsafe {
                yivacy_snapshot_destroy(snap);
            }

            let adjust = |delta: i64| {
                let mut result = null_mut();
                // SAFETY: Valid session and writable out pointer.
                assert_eq!(
                    unsafe {
                        yivacy_session_candidate_adjust_count(
                            session,
                            candidate_id,
                            delta,
                            &mut result,
                        )
                    },
                    YIVACY_OK
                );
                // SAFETY: `result` is an owned action result for this call.
                unsafe {
                    let view = &*yivacy_candidate_action_result_view(result);
                    assert_eq!(CStr::from_ptr(view.code).to_bytes(), b"nihao");
                    assert_eq!(CStr::from_ptr(view.text).to_bytes(), "你好".as_bytes());
                    assert_eq!(view.deleted_entries, 0);
                    yivacy_candidate_action_result_destroy(result);
                }
                // SAFETY: Valid store.
                assert_eq!(unsafe { yivacy_learning_store_flush(store) }, YIVACY_OK);
                let search = CString::new("nihao").unwrap();
                let mut list_buf = null_mut();
                // SAFETY: Valid store, C string, and writable output.
                assert_eq!(
                    unsafe {
                        yivacy_learning_store_list_entries(
                            store,
                            YIVACY_USER_CLEAR_FREQUENCY,
                            0,
                            20,
                            YIVACY_USER_SORT_ALPHABETICAL,
                            search.as_ptr(),
                            &mut list_buf,
                        )
                    },
                    YIVACY_OK
                );
                // SAFETY: `list_buf` is valid and NUL-terminated.
                let page: serde_json::Value = unsafe {
                    let view = &*yivacy_buffer_view(list_buf);
                    let json = CStr::from_ptr(view.data.cast()).to_str().unwrap();
                    let parsed = serde_json::from_str(json).unwrap();
                    yivacy_buffer_destroy(list_buf);
                    parsed
                };
                let entries = page["entries"].as_array().unwrap();
                assert_eq!(entries.len(), 1);
                assert_eq!(entries[0]["text"], "你好");
                entries[0]["frequency"].as_u64().unwrap()
            };

            assert_eq!(adjust(1), 1);
            assert_eq!(adjust(-1), 0);

            // SAFETY: Clean up remaining handles.
            unsafe {
                yivacy_session_destroy(session);
                yivacy_engine_destroy(engine);
                yivacy_learning_store_destroy(store);
            }
        }
    };
}
