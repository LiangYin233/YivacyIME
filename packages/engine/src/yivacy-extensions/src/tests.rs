macro_rules! yivacy_tests {
    (emoji) => {
        use super::*;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        use yivacy_types::ErrorCode;

        struct TempDir(std::path::PathBuf);
        impl TempDir {
            fn new(label: &str) -> Self {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let path = std::env::temp_dir().join(format!(
                    "yivacy-ext-{label}-{}-{}",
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

        #[test]
        fn emoji_table_builtin_overrides_and_validation_work() {
            let builtin = EmojiTable::builtin();
            assert!(builtin
                .codes()
                .any(|(code, vals)| code == "kaixin" && vals.iter().any(|v| v.emoji == "😊")));

            let user_json = r#"[{"codes":["custom"],"emoji":"🎯","label":"target"}]"#;
            let merged = EmojiTable::from_json(
                r#"[{"codes":["base"],"emoji":"🌟","label":null}]"#,
                Some(user_json),
            )
            .unwrap();
            assert_eq!(merged.lookup("custom")[0].emoji, "🎯");
            assert_eq!(merged.lookup("base")[0].emoji, "🌟");

            assert!(EmojiTable::from_json("not json", None).is_err());

            let dir = TempDir::new("emoji-load");
            let missing = dir.0.join("missing.json");
            let loaded_missing = EmojiTable::load_with_overrides(&missing).unwrap();
            assert!(!loaded_missing.lookup("kaixin").is_empty());

            let override_file = dir.0.join("emoji.json");
            std::fs::write(&override_file, user_json).unwrap();
            let loaded_override = EmojiTable::load_with_overrides(&override_file).unwrap();
            assert_eq!(loaded_override.lookup("custom")[0].emoji, "🎯");

            let bad_file = dir.0.join("bad.json");
            std::fs::write(&bad_file, "{bad json").unwrap();
            assert_eq!(
                EmojiTable::load_with_overrides(&bad_file)
                    .unwrap_err()
                    .code(),
                ErrorCode::Parse
            );

            let cancelled = AtomicBool::new(true);
            assert!(builtin
                .candidates_for_code("kaixin", 0, Some(&cancelled))
                .unwrap()
                .is_none());
        }
    };
    (opencc) => {
        use super::*;

        #[test]
        fn opencc_converter_projects_and_preserves_unchanged() {
            let converter = CandidateTextConverter::new();
            assert_eq!(converter.convert("汉语", OpenCcProfile::Unchanged), "汉语");
            assert_eq!(converter.convert("汉语", OpenCcProfile::S2t), "漢語");
            assert_eq!(converter.convert("哆啦A梦", OpenCcProfile::S2t), "哆啦A夢");
            assert_eq!(converter.convert("5G手机", OpenCcProfile::S2t), "5G手機");
            assert_eq!(converter.convert("AD钙奶", OpenCcProfile::S2t), "AD鈣奶");
            assert_eq!(
                converter.convert("Bluetooth耳机", OpenCcProfile::S2t),
                "Bluetooth耳機"
            );
        }
    };
    (mode) => {
        use super::*;
        use std::sync::atomic::AtomicBool;
        use std::sync::Arc;
        use yivacy_types::ErrorCode;

        fn sample_clock() -> LocalDateTime {
            LocalDateTime {
                year: 2026,
                month: 4,
                day: 15,
                weekday: 3,
                hour: 14,
                minute: 5,
                second: 9,
                utc_offset_minutes: 480,
                unix_seconds: 1_776_233_109,
            }
        }

        #[test]
        fn mode_registry_time_and_builtin_providers_validate_and_respect_cancellation() {
            let mut registry = ModeRegistry::new();
            let time = Arc::new(TimeModeProvider::new(sample_clock));
            registry
                .register("time", Arc::clone(&time) as Arc<dyn ModeProvider>)
                .unwrap();
            registry.register("num", Arc::new(NumModeProvider)).unwrap();

            assert_eq!(
                registry
                    .register("", Arc::new(NumModeProvider))
                    .unwrap_err()
                    .code(),
                ErrorCode::InvalidInput
            );
            assert_eq!(
                registry
                    .register("bad\\cmd", Arc::new(NumModeProvider))
                    .unwrap_err()
                    .code(),
                ErrorCode::InvalidInput
            );
            assert_eq!(
                registry
                    .register("num", Arc::new(NumModeProvider))
                    .unwrap_err()
                    .code(),
                ErrorCode::InvalidInput
            );

            let time_hits = time.query("", None).unwrap();
            assert!(time_hits.iter().any(|c| c.text.contains("2026")));
            assert!(time_hits.iter().any(|c| c.text.contains("14:05")));

            let builtin = ModeRegistry::builtin_with_clock(sample_clock);
            assert!(builtin.contains_command("num"));
            assert!(builtin.contains_command("time"));

            let cancelled = AtomicBool::new(true);
            assert!(time.query("", Some(&cancelled)).unwrap().is_empty());
        }
    };
    (num_mode) => {
        use super::*;
        use std::sync::atomic::AtomicBool;

        #[test]
        fn num_mode_provider_parses_numbers_decimals_and_respects_cancellation() {
            let num_hits = NumModeProvider.query("yibaiershisanyuan", None).unwrap();
            assert!(num_hits.iter().any(|c| c.text == "壹佰贰拾叁元整"));
            let dec_hits = NumModeProvider.query("ershi'dian'wu", None).unwrap();
            assert!(dec_hits.iter().any(|c| c.text == "贰拾点伍"));

            let arabic_int = NumModeProvider.query("1234", None).unwrap();
            assert_eq!(arabic_int[0].text, "壹仟贰佰叁拾肆");
            assert!(arabic_int.iter().any(|c| c.text == "壹仟贰佰叁拾肆元整"));

            let arabic_dec = NumModeProvider.query("1234.56", None).unwrap();
            assert_eq!(arabic_dec[0].text, "壹仟贰佰叁拾肆点伍陆");
            assert!(arabic_dec.iter().any(|c| c.text == "壹仟贰佰叁拾肆元伍角陆分"));

            let arabic_neg = NumModeProvider.query("-100.5", None).unwrap();
            assert_eq!(arabic_neg[0].text, "负壹佰点伍");
            assert!(arabic_neg.iter().any(|c| c.text == "负壹佰元伍角"));

            let arabic_small = NumModeProvider.query("0.05", None).unwrap();
            assert_eq!(arabic_small[0].text, "零点零伍");
            assert!(arabic_small.iter().any(|c| c.text == "零元零伍分"));

            let cancelled = AtomicBool::new(true);
            assert!(NumModeProvider
                .query("123", Some(&cancelled))
                .unwrap()
                .is_empty());
        }
    };
    (resources) => {
        use super::*;
        use std::sync::atomic::{AtomicU64, Ordering};

        struct TempDir(std::path::PathBuf);
        impl TempDir {
            fn new(label: &str) -> Self {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let path = std::env::temp_dir().join(format!(
                    "yivacy-res-{label}-{}-{}",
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

        #[test]
        fn extension_resources_builtin_and_clock_builders_query_modes_and_emoji() {
            let clock = || LocalDateTime {
                year: 2026,
                month: 11,
                day: 18,
                weekday: 3,
                hour: 18,
                minute: 15,
                second: 0,
                utc_offset_minutes: 480,
                unix_seconds: 1_795_000_000,
            };
            let builtin = ExtensionResources::builtin();
            assert!(builtin.contains_mode_command("num"));
            assert!(!builtin.contains_mode_command("time"));

            let with_clock = ExtensionResources::builtin_with_clock(clock);
            assert!(with_clock.contains_mode_command("num"));
            assert!(with_clock.contains_mode_command("time"));

            let dir = TempDir::new("clock-load");
            let emoji_file = dir.0.join("emoji.json");
            std::fs::write(
                &emoji_file,
                r#"[{"codes":["tagtest"],"emoji":"✨","label":null}]"#,
            )
            .unwrap();
            let symbol_file = dir.0.join("symbol.json");
            std::fs::write(
                &symbol_file,
                r#"[{"codes":["symtest"],"symbol":"§","label":"section"}]"#,
            )
            .unwrap();
            let loaded =
                ExtensionResources::load_with_clock(&emoji_file, &symbol_file, clock).unwrap();
            assert!(loaded.contains_mode_command("time"));
            assert_eq!(loaded.emoji_table.lookup("tagtest")[0].emoji, "✨");
            assert_eq!(loaded.symbol_table.lookup("symtest")[0].symbol, "§");

            let mode = with_clock.resolve_mode("num\\yibai").unwrap();
            let candidates = with_clock
                .query_mode_candidates(&mode, "num\\yibai", OpenCcProfile::S2t, None)
                .unwrap()
                .unwrap();
            assert!(candidates.iter().any(|c| c.text == "壹佰"));

            let disabled = ExtensionConfig {
                emoji_enabled: false,
                symbol_enabled: false,
                opencc_profile: OpenCcProfile::Unchanged,
            };
            assert!(with_clock
                .emoji_candidates("kaixin", 0, disabled, None)
                .unwrap()
                .unwrap()
                .is_empty());
            assert!(!with_clock
                .emoji_candidates("kaixin", 0, ExtensionConfig::default(), None)
                .unwrap()
                .unwrap()
                .is_empty());
            assert!(with_clock
                .symbol_candidates("jia", 0, disabled, None)
                .unwrap()
                .unwrap()
                .is_empty());
            assert!(!with_clock
                .symbol_candidates("jia", 0, ExtensionConfig::default(), None)
                .unwrap()
                .unwrap()
                .is_empty());
        }
    };
    (symbol) => {
        use super::*;
        use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
        use yivacy_types::ErrorCode;

        struct TempDir(std::path::PathBuf);
        impl TempDir {
            fn new(label: &str) -> Self {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let path = std::env::temp_dir().join(format!(
                    "yivacy-ext-sym-{label}-{}-{}",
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

        #[test]
        fn symbol_table_builtin_overrides_and_validation_work() {
            let builtin = SymbolTable::builtin();
            assert!(builtin
                .codes()
                .any(|(code, vals)| code == "jia" && vals.iter().any(|v| v.symbol == "+")));
            assert!(builtin
                .codes()
                .any(|(code, vals)| code == "aerfa" && vals.iter().any(|v| v.symbol == "α")));
            assert!(builtin
                .codes()
                .any(|(code, vals)| code == "ouyuan" && vals.iter().any(|v| v.symbol == "€")));
            assert!(builtin.lookup("eluosi").is_empty());
            assert!(!builtin.codes().any(|(_, vals)| vals.iter().any(|v| {
                v.symbol
                    .chars()
                    .any(|ch| ('\u{0400}'..='\u{04FF}').contains(&ch))
            })));

            let user_json = r#"[{"codes":["custom"],"symbol":"§","label":"section"}]"#;
            let merged = SymbolTable::from_json(
                r#"[{"codes":["base"],"symbol":"¶","label":null}]"#,
                Some(user_json),
            )
            .unwrap();
            assert_eq!(merged.lookup("custom")[0].symbol, "§");
            assert_eq!(merged.lookup("base")[0].symbol, "¶");

            assert!(SymbolTable::from_json("not json", None).is_err());

            let dir = TempDir::new("symbol-load");
            let missing = dir.0.join("missing.json");
            let loaded_missing = SymbolTable::load_with_overrides(&missing).unwrap();
            assert!(!loaded_missing.lookup("jia").is_empty());

            let override_file = dir.0.join("symbol.json");
            std::fs::write(&override_file, user_json).unwrap();
            let loaded_override = SymbolTable::load_with_overrides(&override_file).unwrap();
            assert_eq!(loaded_override.lookup("custom")[0].symbol, "§");

            let bad_file = dir.0.join("bad.json");
            std::fs::write(&bad_file, "{bad json").unwrap();
            assert_eq!(
                SymbolTable::load_with_overrides(&bad_file)
                    .unwrap_err()
                    .code(),
                ErrorCode::Parse
            );

            // candidates_for_code respects cancellation and utf16 limit
            let cancel = AtomicBool::new(true);
            assert_eq!(
                builtin.candidates_for_code("jia", 0, Some(&cancel)).unwrap(),
                None
            );
            let candidates = builtin.candidates_for_code("jia", 0, None).unwrap().unwrap();
            assert!(!candidates.is_empty());
            assert_eq!(candidates[0].text, "+");
            assert_eq!(candidates[0].annotation.as_deref(), Some("加"));
        }
    };
}
