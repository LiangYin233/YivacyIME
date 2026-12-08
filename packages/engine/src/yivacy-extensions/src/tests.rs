macro_rules! yivacy_tests {
    (presentation) => {
        use super::*;
        use std::sync::atomic::AtomicBool;
        use yivacy_types::ErrorCode;

        #[test]
        fn emoji_table_builtin_overrides_and_validation_work() {
            let builtin = PresentationTable::builtin(PresentationKind::Emoji);
            assert!(builtin
                .codes()
                .any(|(code, vals)| code == "kaixin" && vals.iter().any(|v| v.text == "😊")));

            let user_json = r#"[{"codes":["custom"],"emoji":"🎯","label":"target"}]"#;
            let merged = PresentationTable::from_json(
                PresentationKind::Emoji,
                r#"[{"codes":["base"],"emoji":"🌟","label":null}]"#,
                Some(user_json),
            )
            .unwrap();
            assert_eq!(merged.lookup("custom")[0].text, "🎯");
            assert_eq!(merged.lookup("base")[0].text, "🌟");

            assert!(PresentationTable::from_json(PresentationKind::Emoji, "not json", None).is_err());

            let loaded_missing =
                PresentationTable::from_overrides_json(PresentationKind::Emoji, None).unwrap();
            assert!(!loaded_missing.lookup("kaixin").is_empty());

            let loaded_override =
                PresentationTable::from_overrides_json(PresentationKind::Emoji, Some(user_json))
                    .unwrap();
            assert_eq!(loaded_override.lookup("custom")[0].text, "🎯");

            assert_eq!(
                PresentationTable::from_overrides_json(PresentationKind::Emoji, Some("{bad json"))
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

        #[test]
        fn symbol_table_builtin_overrides_and_validation_work() {
            let builtin = PresentationTable::builtin(PresentationKind::Symbol);
            assert!(builtin
                .codes()
                .any(|(code, vals)| code == "jia" && vals.iter().any(|v| v.text == "+")));
            assert!(builtin
                .codes()
                .any(|(code, vals)| code == "aerfa" && vals.iter().any(|v| v.text == "α")));
            assert!(builtin
                .codes()
                .any(|(code, vals)| code == "ouyuan" && vals.iter().any(|v| v.text == "€")));
            assert!(builtin.lookup("eluosi").is_empty());
            assert!(!builtin.codes().any(|(_, vals)| vals.iter().any(|v| {
                v.text
                    .chars()
                    .any(|ch| ('\u{0400}'..='\u{04FF}').contains(&ch))
            })));

            let user_json = r#"[{"codes":["custom"],"symbol":"§","label":"section"}]"#;
            let merged = PresentationTable::from_json(
                PresentationKind::Symbol,
                r#"[{"codes":["base"],"symbol":"¶","label":null}]"#,
                Some(user_json),
            )
            .unwrap();
            assert_eq!(merged.lookup("custom")[0].text, "§");
            assert_eq!(merged.lookup("base")[0].text, "¶");

            assert!(PresentationTable::from_json(PresentationKind::Symbol, "not json", None).is_err());

            let loaded_missing =
                PresentationTable::from_overrides_json(PresentationKind::Symbol, None).unwrap();
            assert!(!loaded_missing.lookup("jia").is_empty());

            let loaded_override =
                PresentationTable::from_overrides_json(PresentationKind::Symbol, Some(user_json))
                    .unwrap();
            assert_eq!(loaded_override.lookup("custom")[0].text, "§");

            assert_eq!(
                PresentationTable::from_overrides_json(PresentationKind::Symbol, Some("{bad json"))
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
                .register(
                    "sj",
                    "时间",
                    ExtensionModeKind::Time,
                    Arc::clone(&time) as Arc<dyn ModeProvider>,
                )
                .unwrap();
            registry
                .register_alias(
                    "rq",
                    "sj",
                    ExtensionModeKind::Time,
                    Arc::clone(&time) as Arc<dyn ModeProvider>,
                )
                .unwrap();
            registry
                .register(
                    "sz",
                    "数字",
                    ExtensionModeKind::Num,
                    Arc::new(NumModeProvider),
                )
                .unwrap();

            assert_eq!(
                registry
                    .register("", "空", ExtensionModeKind::Num, Arc::new(NumModeProvider))
                    .unwrap_err()
                    .code(),
                ErrorCode::InvalidInput
            );
            assert_eq!(
                registry
                    .register(
                        "bad\\cmd",
                        "坏",
                        ExtensionModeKind::Num,
                        Arc::new(NumModeProvider),
                    )
                    .unwrap_err()
                    .code(),
                ErrorCode::InvalidInput
            );
            assert_eq!(
                registry
                    .register(
                        "sj",
                        "重复",
                        ExtensionModeKind::Num,
                        Arc::new(NumModeProvider),
                    )
                    .unwrap_err()
                    .code(),
                ErrorCode::InvalidInput
            );

            let time_hits = time.query("", None).unwrap();
            assert!(time_hits.iter().any(|c| c.text.contains("2026")));
            assert!(time_hits.iter().any(|c| c.text.contains("14:05")));

            let builtin = ModeRegistry::builtin_with_clock(sample_clock);
            assert_eq!(builtin.selector_kind("sj"), Some(ExtensionModeKind::Time));
            assert_eq!(builtin.selector_kind("rq"), Some(ExtensionModeKind::Time));
            assert_eq!(builtin.selector_kind("sz"), Some(ExtensionModeKind::Num));
            assert_eq!(builtin.selector_kind("num"), None);
            assert_eq!(builtin.resolve("uu"), Some(ExtensionTrigger::Selecting {
                selector_start: 2,
                selector_prefix: "",
            }));
            assert!(matches!(
                builtin.resolve("uusj"),
                Some(ExtensionTrigger::Mode {
                    kind: ExtensionModeKind::Time,
                    query: "",
                    query_start: 4,
                    ..
                })
            ));
            assert!(matches!(
                builtin.resolve("uurq"),
                Some(ExtensionTrigger::Mode {
                    kind: ExtensionModeKind::Time,
                    ..
                })
            ));
            assert!(matches!(
                builtin.resolve("uusz"),
                Some(ExtensionTrigger::Mode {
                    kind: ExtensionModeKind::Num,
                    ..
                })
            ));
            assert_eq!(
                builtin.options("").iter().map(|option| option.selector).collect::<Vec<_>>(),
                ["sj", "sz"]
            );
            assert_eq!(
                builtin.options("s").iter().map(|option| option.selector).collect::<Vec<_>>(),
                ["sj", "sz"]
            );
            assert_eq!(
                builtin.options("r").iter().map(|option| option.selector).collect::<Vec<_>>(),
                ["sj"]
            );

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
            assert_eq!(
                builtin.mode_registry.selector_kind("sz"),
                Some(ExtensionModeKind::Num)
            );
            assert_eq!(builtin.mode_registry.selector_kind("sj"), None);

            let with_clock = ExtensionResources::builtin_with_clock(clock);
            assert_eq!(
                with_clock.mode_registry.selector_kind("sj"),
                Some(ExtensionModeKind::Time)
            );
            assert_eq!(
                with_clock.mode_registry.selector_kind("rq"),
                Some(ExtensionModeKind::Time)
            );
            assert_eq!(
                with_clock.mode_registry.selector_kind("sz"),
                Some(ExtensionModeKind::Num)
            );

            let loaded = ExtensionResources::from_overrides_with_clock(
                Some(r#"[{"codes":["tagtest"],"emoji":"✨","label":null}]"#),
                Some(r#"[{"codes":["symtest"],"symbol":"§","label":"section"}]"#),
                clock,
            )
            .unwrap();
            assert_eq!(
                loaded.mode_registry.selector_kind("sj"),
                Some(ExtensionModeKind::Time)
            );
            assert_eq!(loaded.emoji_table.lookup("tagtest")[0].text, "✨");
            assert_eq!(loaded.symbol_table.lookup("symtest")[0].text, "§");

            let candidates = with_clock
                .query_mode_candidates("sj", "", "uusj", OpenCcProfile::S2t, None)
                .unwrap()
                .unwrap();
            assert!(candidates.iter().any(|c| c.text.contains("2026")));

            let num_candidates = with_clock
                .query_mode_candidates("sz", "yibai", "uuszyibai", OpenCcProfile::S2t, None)
                .unwrap()
                .unwrap();
            assert!(num_candidates.iter().any(|c| c.text == "壹佰"));

            let menu = with_clock
                .mode_option_candidates("", "uu", OpenCcProfile::Unchanged, None)
                .unwrap()
                .unwrap();
            assert_eq!(
                menu.iter()
                    .map(|(candidate, selector)| (candidate.text.as_str(), selector.as_str()))
                    .collect::<Vec<_>>(),
                [("时间", "sj"), ("数字", "sz")]
            );
            let filtered = with_clock
                .mode_option_candidates("s", "uus", OpenCcProfile::Unchanged, None)
                .unwrap()
                .unwrap();
            assert_eq!(
                filtered
                    .iter()
                    .map(|(candidate, selector)| (candidate.text.as_str(), selector.as_str()))
                    .collect::<Vec<_>>(),
                [("时间", "sj"), ("数字", "sz")]
            );
            let alias = with_clock
                .mode_option_candidates("r", "uur", OpenCcProfile::Unchanged, None)
                .unwrap()
                .unwrap();
            assert_eq!(
                alias
                    .iter()
                    .map(|(candidate, selector)| (candidate.text.as_str(), selector.as_str()))
                    .collect::<Vec<_>>(),
                [("时间", "sj")]
            );

            let disabled = ExtensionConfig {
                emoji_enabled: false,
                symbol_enabled: false,
                opencc_profile: OpenCcProfile::Unchanged,
            };
            assert!(with_clock
                .presentation_candidates("kaixin", 0, disabled, None)
                .unwrap()
                .unwrap()
                .is_empty());
            assert!(!with_clock
                .presentation_candidates("kaixin", 0, ExtensionConfig::default(), None)
                .unwrap()
                .unwrap()
                .is_empty());
            assert!(with_clock
                .presentation_candidates("jia", 0, disabled, None)
                .unwrap()
                .unwrap()
                .is_empty());
            assert!(!with_clock
                .presentation_candidates("jia", 0, ExtensionConfig::default(), None)
                .unwrap()
                .unwrap()
                .is_empty());
        }
    };
}
