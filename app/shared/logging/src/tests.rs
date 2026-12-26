macro_rules! yivacy_tests {
    (logging) => {
        use super::*;

        #[test]
        fn saved_log_level_accepts_only_supported_top_level_strings() {
            use LevelFilter::*;
            let cases: &[(&[u8], Option<LevelFilter>)] = &[
                (br#"{"log_level":"error"}"#, Some(Error)),
                (br#"{"log_level":"warn"}"#, Some(Warn)),
                (br#"{"log_level":"info"}"#, Some(Info)),
                (br#"{"log_level":"debug"}"#, Some(Debug)),
                (b"\xEF\xBB\xBF {\"log_level\":\"debug\"}", Some(Debug)),
                (br#"{"log_level":"trace"}"#, None),
                (br#"{"log_level":"warn","log_level":"debug"}"#, None),
                (br#"{"nested":{"log_level":"debug"}}"#, None),
                (br#"["debug"]"#, None),
                (b"{broken", None),
            ];
            for &(bytes, expected) in cases {
                assert_eq!(configured_level(bytes), expected, "{bytes:?}");
            }
        }

        #[test]
        fn rotation_keeps_two_complete_archives_and_bounds_active_file() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("logs/test.log");
            for line in [b"a\n", b"b\n", b"c\n", b"d\n", b"e\n", b"f\n", b"g\n"] {
                append(&path, line, Some(4)).unwrap();
            }
            assert_eq!(fs::read(&path).unwrap(), b"g\n");
            assert_eq!(fs::read(path.with_added_extension("1")).unwrap(), b"e\nf\n");
            assert_eq!(fs::read(path.with_added_extension("2")).unwrap(), b"c\nd\n");
            assert!(!path.with_added_extension("3").exists());
        }

        #[test]
        fn busy_log_does_not_block_or_rotate() {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("busy.log");
            let guard = File::create(path.with_added_extension("lock")).unwrap();
            guard.lock().unwrap();
            assert!(append(&path, b"busy", Some(4)).is_err());
            assert!(!path.exists());
        }

        #[test]
        fn tsf_writes_startup_and_input_events_to_one_filtered_file() {
            let filters: [fn() -> LevelFilter; 4] = [
                || LevelFilter::Error,
                || LevelFilter::Warn,
                || LevelFilter::Info,
                || LevelFilter::Debug,
            ];
            let events = [
                (Level::Error, "engine start failed"),
                (Level::Warn, "language bar install failed"),
                (Level::Info, "engine started"),
                (Level::Debug, "edit session entered"),
            ];
            for (index, filter) in filters.into_iter().enumerate() {
                let dir = tempfile::tempdir().unwrap();
                let logger = Logger::new(Component::Tsf, dir.path(), None).with_filter(filter);
                for (level, message) in events {
                    logger.log(&Record::builder()
                        .target("yivacy_tsf")
                        .level(level)
                        .args(format_args!("{message}"))
                        .build());
                }
                let output = fs::read_to_string(dir.path().join("tsf.log")).unwrap();
                assert_eq!(output.lines().count(), index + 1);
                for (line, (level, message)) in output.lines().zip(events) {
                    assert!(line.contains(&format!("[{level}] [tsf]")));
                    assert!(line.ends_with(message));
                }
            }
        }

        #[test]
        fn filters_levels_and_external_targets() {
            let dir = tempfile::tempdir().unwrap();
            Logger::new(Component::Server, dir.path(), None).install(LevelFilter::Warn);
            log::info!("filtered");
            log::error!(target: "external", "ignored");
            log::warn!("vis\r\n\0ible");
            let output = fs::read_to_string(dir.path().join("server.log")).unwrap();
            assert_eq!(output.lines().count(), 1);
            assert!(output.ends_with(&format!("[WARN] [server] [pid={}] visible\n", std::process::id())));
        }
    };
}
