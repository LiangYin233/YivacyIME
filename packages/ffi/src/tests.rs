macro_rules! yivacy_tests {
    (ffi) => {
        use super::*;
        use std::ffi::{c_void, CStr, CString};
        use std::path::PathBuf;
        use std::ptr::{null, null_mut};
        use std::sync::atomic::{AtomicU64, Ordering};
        use yivacy_dict::{DictionaryEntry, MemoryDictionary};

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

        fn write_test_dictionary(dir: &TempDir) -> PathBuf {
            let path = dir.0.join("dictionary.bin");
            let dict = MemoryDictionary::new([
                DictionaryEntry::from_syllables("你好", ["ni", "hao"], 50_000),
                DictionaryEntry::from_syllables("世界", ["shi", "jie"], 40_000),
                DictionaryEntry::from_syllables("你好世界", ["ni", "hao", "shi", "jie"], 80_000),
                DictionaryEntry::from_syllables("鼻塞", ["bi", "sai"], 5_000)
                    .with_annotation("鼻塞(sè)"),
            ]);
            std::fs::write(&path, dict.to_image_bytes()).unwrap();
            path
        }

        #[cfg(feature = "dict-compiler")]
        #[test]
        fn compiles_and_validates_an_image_with_bounded_diagnostics() {
            let dir = TempDir::new("compiler");
            let source = dir.0.join("test.dict.yaml");
            let header = "---\r\nname: test\r\ncolumns: [text, code, weight]\r\n...\r\n";
            std::fs::write(&source, format!("{header}test\ttest\t1\r\ntest\ttest\t2")).unwrap();
            let image = dir.0.join("staging.bin");
            let directory_path = CString::new(dir.0.to_str().unwrap()).unwrap();
            let image_path = CString::new(image.to_str().unwrap()).unwrap();

            let compile = |image_path: &CStr| {
                let mut json = null_mut();
                let mut len = 0;
                // SAFETY: Both paths and output slots are valid for the call.
                let status = unsafe {
                    yivacy_dictionary_compile_directory(
                        directory_path.as_ptr(),
                        image_path.as_ptr(),
                        0,
                        &mut json,
                        &mut len,
                    )
                };
                let report: Option<serde_json::Value> = if json.is_null() {
                    assert_eq!(len, 0);
                    None
                } else {
                    // SAFETY: The compiler returned a buffer owned by this caller.
                    let report = unsafe {
                        let report = serde_json::from_slice(std::slice::from_raw_parts(json, len));
                        yivacy_buffer_free(json, len);
                        report
                    };
                    Some(report.unwrap())
                };
                (status, report)
            };

            let (status, report) = compile(&image_path);
            assert_eq!(status, YIVACY_OK);
            let report = report.unwrap();
            assert_eq!(report["manifest"]["total_rows"], 1);
            assert_eq!(report["warning_count"], 1);
            assert_eq!(report["manifest"]["warnings"], serde_json::json!([]));
            // SAFETY: The C string and the image it names remain stable.
            assert_eq!(unsafe { yivacy_dictionary_validate(image_path.as_ptr()) }, YIVACY_OK);
            let image_bytes = std::fs::read(&image).unwrap();
            let in_memory = yivacy_rime_import::build_directory(&dir.0).unwrap();
            assert_eq!(in_memory.dictionary.to_image_bytes(), image_bytes);
            assert_eq!(
                in_memory.manifest.source_digest,
                yivacy_rime_import::source_digest(&dir.0).unwrap()
            );

            assert_eq!(compile(&image_path), (ErrorCode::Io.as_u32(), None));
            assert_eq!(std::fs::read(&image).unwrap(), image_bytes);
            std::fs::remove_file(&image).unwrap();

            let staging_source = dir.0.join("staging.dict.yaml");
            let staging_path = CString::new(staging_source.to_str().unwrap()).unwrap();
            let (status, report) = compile(&staging_path);
            assert_eq!(status, YIVACY_OK);
            assert_eq!(report.unwrap()["manifest"]["files"].as_array().unwrap().len(), 1);
            assert_eq!(std::fs::read(&staging_source).unwrap(), image_bytes);
            std::fs::remove_file(staging_source).unwrap();

            std::fs::write(&source, format!("{header}test")).unwrap();
            let (status, report) = compile(&image_path);
            assert_eq!(status, ErrorCode::Parse.as_u32());
            let report = report.unwrap();
            assert_eq!(report["error_count"], 1);
            assert_eq!(report["errors"][0]["line"], 5);
            assert!(!image.exists());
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

        fn open_test_engine(
            dict_path: &std::path::Path,
            clock: bool,
            year_ctx: *mut i32,
            store: *const YivacyLearningStore,
        ) -> *mut YivacyEngine {
            let dict_c = CString::new(dict_path.to_str().unwrap()).unwrap();
            let mut opts = default_open_options();
            opts.dictionary_path = dict_c.as_ptr();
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
            assert_eq!(yivacy_ffi_abi_version(), YIVACY_FFI_ABI_VERSION);
            // SAFETY: Static NUL-terminated UTF-8 string returned by FFI.
            let ver = unsafe { CStr::from_ptr(yivacy_ffi_engine_version()) }
                .to_str()
                .unwrap();
            assert_eq!(ver, yivacy_engine::VERSION);

            let dir = TempDir::new("open-validation");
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

            // Missing dictionary fails at dictionary stage when not allowed.
            opts = default_open_options();
            let missing = CString::new(dir.0.join("missing.bin").to_str().unwrap()).unwrap();
            opts.dictionary_path = missing.as_ptr();
            // SAFETY: Valid pointers.
            assert_eq!(
                unsafe { yivacy_engine_open(&opts, &mut engine, &mut stage) },
                ErrorCode::Io.as_u32()
            );
            assert_eq!(stage, YIVACY_OPEN_STAGE_DICTIONARY);

            // Invalid parameters JSON fails at parameters stage.
            opts.allow_missing_dictionary = true;
            let bad_params = CString::new("{invalid").unwrap();
            opts.parameters_json = bad_params.as_ptr();
            // SAFETY: Valid pointers.
            assert_eq!(
                unsafe { yivacy_engine_open(&opts, &mut engine, &mut stage) },
                ErrorCode::Parse.as_u32()
            );
            assert_eq!(stage, YIVACY_OPEN_STAGE_PARAMETERS);

            // Missing dictionary allowed opens an empty engine.
            opts.parameters_json = null();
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
            let dir = TempDir::new("session-flow");
            let dict_path = write_test_dictionary(&dir);
            let engine = open_test_engine(&dict_path, false, null_mut(), null());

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
            let dir = TempDir::new("async-query");
            let dict_path = write_test_dictionary(&dir);
            let engine = open_test_engine(&dict_path, false, null_mut(), null());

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
            let dir = TempDir::new("clock");
            let dict_path = write_test_dictionary(&dir);
            let mut year = 2027i32;
            let engine = open_test_engine(&dict_path, true, &mut year, null());

            let mut session = null_mut();
            // SAFETY: Valid engine and out session.
            assert_eq!(unsafe { yivacy_session_new(engine, &mut session) }, YIVACY_OK);

            let cmd = CString::new("time\\").unwrap();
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
            let dict_path = write_test_dictionary(&dir);
            let db_path = CString::new(dir.0.join("user.db").to_str().unwrap()).unwrap();

            let mut store = null_mut();
            // SAFETY: Valid path and writable out store.
            assert_eq!(
                unsafe { yivacy_learning_store_open(db_path.as_ptr(), &mut store) },
                YIVACY_OK
            );
            assert!(!store.is_null());

            let engine = open_test_engine(&dict_path, false, null_mut(), store);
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

            let mut export_ptr = null_mut();
            let mut export_len = 0usize;
            // SAFETY: Valid store and writable outputs.
            assert_eq!(
                unsafe { yivacy_learning_store_export_json(store, &mut export_ptr, &mut export_len) },
                YIVACY_OK
            );
            assert!(!export_ptr.is_null());
            assert!(export_len > 0);
            // SAFETY: `export_ptr` covers `export_len` readable bytes.
            let exported = unsafe { std::slice::from_raw_parts(export_ptr, export_len) }.to_vec();
            // SAFETY: Free buffer returned by `export_json`.
            unsafe {
                yivacy_buffer_free(export_ptr, export_len);
            }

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
            let dir = TempDir::new("no-reranker");
            let dict_path = write_test_dictionary(&dir);
            let dict_c = CString::new(dict_path.to_str().unwrap()).unwrap();
            let reranker_dir = CString::new(dir.0.to_str().unwrap()).unwrap();

            let mut opts = default_open_options();
            opts.dictionary_path = dict_c.as_ptr();
            opts.reranker_dir = reranker_dir.as_ptr();

            let mut engine = null_mut();
            let mut stage = YIVACY_OPEN_STAGE_NONE;
            // SAFETY: Valid options and out pointers.
            let code = unsafe { yivacy_engine_open(&opts, &mut engine, &mut stage) };
            assert_eq!(code, ErrorCode::UnsupportedPack.as_u32());
            assert_eq!(stage, YIVACY_OPEN_STAGE_RERANKER);
            assert!(engine.is_null());
        }
    };
}
