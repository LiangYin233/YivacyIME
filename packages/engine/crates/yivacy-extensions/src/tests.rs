macro_rules! yivacy_tests {
    (presentation) => {
        use super::*;
        use std::sync::atomic::AtomicBool;
        use yivacy_types::ErrorCode;

        #[test]
        fn presentation_tables_validate_overrides_and_respect_cancellation() {
            let emoji = PresentationTable::builtin(PresentationKind::Emoji);
            assert!(emoji.codes().any(|(code, vals)| code == "kaixin" && vals.iter().any(|v| v.text == "😊")));
            let symbol = PresentationTable::builtin(PresentationKind::Symbol);
            for (code, text) in [("jia", "+"), ("aerfa", "α"), ("ouyuan", "€")] {
                assert!(symbol.codes().any(|(c, vals)| c == code && vals.iter().any(|v| v.text == text)));
            }
            assert!(!symbol.codes().any(|(_, vals)| vals.iter().any(|v| {
                v.text
                    .chars()
                    .any(|ch| ('\u{0400}'..='\u{04FF}').contains(&ch))
            })));

            let user_emoji = r#"[{"codes":["custom"],"emoji":"🎯","label":"target"}]"#;
            let merged = PresentationTable::from_json(
                PresentationKind::Emoji,
                r#"[{"codes":["base"],"emoji":"🌟","label":null}]"#,
                Some(user_emoji),
            )
            .unwrap();
            assert_eq!(merged.lookup("custom")[0].text, "🎯");
            assert_eq!(merged.lookup("base")[0].text, "🌟");
            assert!(PresentationTable::from_json(PresentationKind::Emoji, "not json", None).is_err());
            assert!(!PresentationTable::from_overrides_json(PresentationKind::Emoji, None).unwrap().lookup("kaixin").is_empty());
            assert_eq!(
                PresentationTable::from_overrides_json(PresentationKind::Emoji, Some(user_emoji))
                    .unwrap()
                    .lookup("custom")[0]
                    .text,
                "🎯"
            );

            let user_symbol = r#"[{"codes":["custom"],"symbol":"§","label":"section"}]"#;
            let merged = PresentationTable::from_json(
                PresentationKind::Symbol,
                r#"[{"codes":["base"],"symbol":"¶","label":null}]"#,
                Some(user_symbol),
            )
            .unwrap();
            assert_eq!(merged.lookup("custom")[0].text, "§");
            assert_eq!(merged.lookup("base")[0].text, "¶");
            assert!(PresentationTable::from_json(PresentationKind::Symbol, "not json", None).is_err());
            assert_eq!(
                PresentationTable::from_overrides_json(PresentationKind::Symbol, Some(user_symbol))
                    .unwrap()
                    .lookup("custom")[0]
                    .text,
                "§"
            );
            assert_eq!(
                PresentationTable::from_overrides_json(PresentationKind::Symbol, Some("{bad json"))
                    .unwrap_err()
                    .code(),
                ErrorCode::Parse
            );

            let cancelled = AtomicBool::new(true);
            assert!(emoji.candidates_for_code("kaixin", 0, Some(&cancelled)).unwrap().is_none());
            assert!(symbol.candidates_for_code("jia", 0, Some(&cancelled)).unwrap().is_none());
            let candidates = symbol.candidates_for_code("jia", 0, None).unwrap().unwrap();
            assert_eq!((candidates[0].text.as_str(), candidates[0].annotation.as_deref()), ("+", Some("加")));
        }
    };
    (opencc) => {
        use super::*;

        #[test]
        fn opencc_converter_projects_and_preserves_unchanged() {
            assert_eq!(convert("汉语", OpenCcProfile::Unchanged), "汉语");
            assert_eq!(convert("汉语", OpenCcProfile::S2t), "漢語");
            assert_eq!(convert("AD钙奶", OpenCcProfile::S2t), "AD鈣奶");
            assert_eq!(convert("Bluetooth耳机", OpenCcProfile::S2t), "Bluetooth耳機");
        }
    };
    (mode) => {
        use super::*;
        use std::sync::atomic::AtomicBool;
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
            assert_eq!(selector_kind("sj", false), None);
            assert_eq!(selector_kind("rq", false), None);
            assert_eq!(options("r", false)[0].selector, "sz");
            assert_eq!(
                query(None, "rq", "", None).unwrap_err().code(),
                ErrorCode::InvalidInput
            );
            let time_hits = query(Some(&sample_clock), "SJ", "", None).unwrap();
            assert_eq!(query(Some(&sample_clock), "rq", "", None).unwrap(), time_hits);
            assert_eq!(options("unknown", true), options("", true));
            assert!(time_hits.iter().any(|c| c.text.contains("2026")));
            assert!(time_hits.iter().any(|c| c.text.contains("14:05")));

            assert_eq!(selector_kind("sj", true), Some(ExtensionModeKind::Time));
            assert_eq!(selector_kind("rq", true), Some(ExtensionModeKind::Time));
            assert_eq!(selector_kind("sz", true), Some(ExtensionModeKind::Num));
            assert_eq!(selector_kind("num", true), None);
            assert_eq!(
                resolve("uu", true),
                Some(ExtensionTrigger::Selecting {
                    selector_start: 2,
                    selector_prefix: "",
                })
            );
            assert!(matches!(
                resolve("uusj", true),
                Some(ExtensionTrigger::Mode {
                    kind: ExtensionModeKind::Time,
                    query: "",
                    query_start: 4,
                    ..
                })
            ));
            assert!(matches!(
                resolve("uurq", true),
                Some(ExtensionTrigger::Mode {
                    kind: ExtensionModeKind::Time,
                    ..
                })
            ));
            assert!(matches!(
                resolve("uusz", true),
                Some(ExtensionTrigger::Mode {
                    kind: ExtensionModeKind::Num,
                    ..
                })
            ));
            let selectors = |prefix: &str| {
                options(prefix, true)
                    .iter()
                    .map(|option| option.selector)
                    .collect::<Vec<_>>()
            };
            assert_eq!(selectors(""), ["sj", "sz"]);
            assert_eq!(selectors("s"), ["sj", "sz"]);
            assert_eq!(selectors("r"), ["sj"]);

            let cancelled = AtomicBool::new(true);
            assert!(query(Some(&sample_clock), "rq", "", Some(&cancelled))
                .unwrap()
                .is_empty());
        }
    };
    (num_mode) => {
        use super::*;
        use std::sync::atomic::AtomicBool;

        #[test]
        fn num_mode_provider_parses_numbers_decimals_and_respects_cancellation() {
            let has = |input: &str, text: &str| query(input, None).iter().any(|c| c.text == text);
            assert!(has("yibaiershisanyuan", "壹佰贰拾叁元整"));
            assert!(has("ershi'dian'wu", "贰拾点伍"));
            for (input, top, money) in [
                ("1234", "壹仟贰佰叁拾肆", "壹仟贰佰叁拾肆元整"),
                ("1234.56", "壹仟贰佰叁拾肆点伍陆", "壹仟贰佰叁拾肆元伍角陆分"),
                ("-100.5", "负壹佰点伍", "负壹佰元伍角"),
                ("0.05", "零点零伍", "零元零伍分"),
            ] {
                assert_eq!(query(input, None)[0].text, top, "{input}");
                assert!(has(input, money), "{input}");
            }

            let cancelled = AtomicBool::new(true);
            assert!(query("123", Some(&cancelled)).is_empty());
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
            assert_eq!(builtin.selector_kind("sz"), Some(ExtensionModeKind::Num));
            assert_eq!(builtin.selector_kind("sj"), None);

            let with_clock = ExtensionResources::builtin_with_clock(clock);
            let loaded = ExtensionResources::from_overrides(
                Some(r#"[{"codes":["tagtest"],"emoji":"✨","label":null}]"#),
                Some(r#"[{"codes":["symtest"],"symbol":"§","label":"section"}]"#),
                Some(std::sync::Arc::new(clock)),
            )
            .unwrap();
            assert_eq!(loaded.selector_kind("sj"), Some(ExtensionModeKind::Time));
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

            let menu = |query: &str, input: &str| {
                with_clock
                    .mode_option_candidates(query, input, OpenCcProfile::Unchanged, None)
                    .unwrap()
                    .unwrap()
                    .iter()
                    .map(|(candidate, selector)| (candidate.text.clone(), selector.clone()))
                    .collect::<Vec<_>>()
            };
            let both = [
                ("时间".to_owned(), "sj".to_owned()),
                ("数字".to_owned(), "sz".to_owned()),
            ];
            assert_eq!(menu("", "uu"), both);
            assert_eq!(menu("r", "uur"), [("时间".to_owned(), "sj".to_owned())]);

            let disabled = ExtensionConfig {
                emoji_enabled: false,
                symbol_enabled: false,
                opencc_profile: OpenCcProfile::Unchanged,
            };
            for code in ["kaixin", "jia"] {
                assert!(with_clock.presentation_candidates(code, 0, disabled, None).unwrap().unwrap().is_empty());
                assert!(!with_clock.presentation_candidates(code, 0, ExtensionConfig::default(), None).unwrap().unwrap().is_empty());
            }
        }
    };
}
