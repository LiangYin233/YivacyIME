macro_rules! yivacy_tests {
    (extensions) => {
        use super::*;
        use std::collections::BTreeSet;

        #[test]
        fn extension_config_defaults_and_all_opencc_profiles_round_trip() {
            let defaults = ExtensionConfig::default();
            assert!(defaults.emoji_enabled);
            assert!(defaults.symbol_enabled);
            assert_eq!(defaults.opencc_profile, OpenCcProfile::Unchanged);
            let value = serde_json::to_value(defaults).unwrap();
            assert_eq!(
                serde_json::from_value::<ExtensionConfig>(value).unwrap(),
                defaults
            );
            let legacy = r#"{"emoji_enabled":false,"opencc_profile":"unchanged"}"#;
            let loaded_legacy: ExtensionConfig = serde_json::from_str(legacy).unwrap();
            assert!(!loaded_legacy.emoji_enabled);
            assert!(loaded_legacy.symbol_enabled);

            assert_eq!(OpenCcProfile::ALL.len(), 6);
            let mut names = BTreeSet::new();
            for profile in OpenCcProfile::ALL {
                let json = serde_json::to_string(&profile).unwrap();
                assert!(names.insert(json.clone()), "duplicate profile {json}");
                assert_eq!(serde_json::from_str::<OpenCcProfile>(&json).unwrap(), profile);
            }
        }
    };
    (key_mapping) => {
        use super::*;

        #[test]
        fn generic_and_sided_modifiers_match_only_matching_side_and_extended_bit() {
            for (generic, side, scan_code, extended) in [
                (VK_SHIFT, VK_LSHIFT, SC_LSHIFT, false),
                (VK_SHIFT, VK_RSHIFT, SC_RSHIFT, false),
                (VK_CONTROL, VK_LCONTROL, SC_CONTROL, false),
                (VK_CONTROL, VK_RCONTROL, SC_CONTROL, true),
                (VK_MENU, VK_LMENU, SC_ALT, false),
                (VK_MENU, VK_RMENU, SC_ALT, true),
            ] {
                assert!(virtual_key_matches(side, generic, scan_code, extended));
                assert!(virtual_key_matches(generic, side, scan_code, extended));
                assert!(!virtual_key_matches(side, generic, scan_code, !extended));
                assert!(!virtual_key_matches(side, generic, scan_code ^ 1, extended));
            }
        }

        #[test]
        fn modifier_mask_and_candidate_nav_validate_bounds() {
            let all_known = KeyModifiers::SHIFT
                | KeyModifiers::CONTROL
                | KeyModifiers::ALT
                | KeyModifiers::SUPER;
            assert!(KeyModifiers(all_known).is_valid());
            assert!(!KeyModifiers(all_known | 0x10).is_valid());

            assert!(CandidateNav::Move { delta: 1 }.is_valid());
            assert!(CandidateNav::Page { delta: -1 }.is_valid());
            assert!(!CandidateNav::Move { delta: 0 }.is_valid());
            assert!(!CandidateNav::Page { delta: 0 }.is_valid());
        }

        #[test]
        fn key_pattern_matches_checks_modifiers_unicode_mode_and_composing() {
            let pattern = KeyPattern {
                virtual_key: VK_A,
                scan_code: None,
                extended: None,
                unicode: Some('a'),
                modifiers: KeyModifiers(0),
                input_mode: Some(InputMode::Chinese),
                when_composing: Some(false),
            };
            let stroke = KeyStrokeMatch {
                virtual_key: VK_A,
                scan_code: 0x1e,
                extended: false,
                unicode: Some('a'),
                modifiers: KeyModifiers(0),
            };
            assert!(pattern.matches(stroke, InputMode::Chinese, false));
            assert!(!pattern.matches(stroke, InputMode::English, false));
            assert!(!pattern.matches(stroke, InputMode::Chinese, true));
            assert!(!pattern.matches(
                KeyStrokeMatch {
                    unicode: Some('A'),
                    ..stroke
                },
                InputMode::Chinese,
                false
            ));
        }

        #[test]
        fn preflight_rule_classifies_tap_toggle_as_non_consuming() {
            let toggle_rule = KeyMapping {
                key: KeyPattern {
                    virtual_key: VK_A,
                    scan_code: None,
                    extended: None,
                    unicode: None,
                    modifiers: KeyModifiers(0),
                    input_mode: None,
                    when_composing: None,
                },
                trigger: KeyMappingTrigger::Tap,
                output: KeyOutput::ToggleInputMode,
            }
            .preflight_rule();
            assert_eq!(toggle_rule.consume, KeyPreflightConsume::TapToggle);
            assert!(!toggle_rule.consumes(false));
            assert!(!toggle_rule.consumes(true));

            let custom_tap = KeyMapping {
                key: KeyPattern {
                    virtual_key: VK_A,
                    scan_code: None,
                    extended: None,
                    unicode: None,
                    modifiers: KeyModifiers(0),
                    input_mode: None,
                    when_composing: None,
                },
                trigger: KeyMappingTrigger::Tap,
                output: KeyOutput::Commit,
            }
            .preflight_rule();
            assert_eq!(custom_tap.consume, KeyPreflightConsume::Always);
        }
    };
    (parameters) => {
        use super::*;

        fn parse_engine_parameters_json(bytes: &[u8]) -> Result<EngineParameters, String> {
            let mut deserializer = serde_json::Deserializer::from_slice(bytes);
            let value: EngineParameters =
                serde::Deserialize::deserialize(&mut deserializer).map_err(|e| e.to_string())?;
            deserializer.end().map_err(|e| e.to_string())?;
            value.validate()?;
            Ok(value)
        }

        #[test]
        fn defaults_round_trip_and_accept_partial_sections() {
            let defaults = EngineParameters::default();
            defaults.validate().unwrap();
            assert!(!defaults.octagram.context_enabled);
            assert!(defaults.reranker.context_enabled);
            assert_eq!(defaults.learning.max_auto_learn_chars, 6);
            assert_eq!(parse_engine_parameters_json(b"{}").unwrap(), defaults);

            let serialized = serde_json::to_vec(&defaults).unwrap();
            assert_eq!(parse_engine_parameters_json(&serialized).unwrap(), defaults);

            let partial = parse_engine_parameters_json(
                br#"{
                    "learning": {"enabled": false},
                    "octagram": {"context_enabled": true},
                    "reranker": {"enabled": false, "context_enabled": false, "min_chars": 6, "min_code_len": 24, "max_candidates": 8},
                    "pinyin": {"max_correction_edits": 0}
                }"#,
            )
            .unwrap();
            assert!(!partial.learning.enabled);
            assert_eq!(partial.learning.max_auto_learn_chars, 6);
            assert!(partial.octagram.context_enabled);
            assert!(!partial.reranker.enabled);
            assert!(!partial.reranker.context_enabled);
            assert_eq!(partial.reranker.min_chars, 6);
            assert_eq!(partial.reranker.min_code_len, 24);
            assert_eq!(partial.reranker.max_candidates, 8);
            assert_eq!(partial.pinyin.max_correction_edits, 0);

            for max_chars in [0u8, 1, LearningParameters::MAX_AUTO_LEARN_CHARS_LIMIT] {
                let json = format!(r#"{{"learning":{{"max_auto_learn_chars":{max_chars}}}}}"#);
                let parsed = parse_engine_parameters_json(json.as_bytes()).unwrap();
                assert_eq!(parsed.learning.max_auto_learn_chars, max_chars);
            }
        }

        #[test]
        fn strict_json_rejects_unknown_fields_and_trailing_bytes() {
            assert!(parse_engine_parameters_json(br#"{"unknown":1}"#).is_err());
            assert!(parse_engine_parameters_json(br#"{"pinyin":{"unknown":1}}"#).is_err());
            assert!(parse_engine_parameters_json(br#"{"reranker":{"unknown":1}}"#).is_err());
            assert!(parse_engine_parameters_json(b"{} extra").is_err());
            assert!(
                parse_engine_parameters_json(br#"{"pinyin":{"max_correction_edits":"wide"}}"#)
                    .is_err()
            );
        }

        #[test]
        fn validation_enforces_correction_limit_and_abbreviation_prefixes() {
            let mut bad_edits = EngineParameters::default();
            bad_edits.pinyin.max_correction_edits = PinyinParameters::CORRECTION_EDIT_LIMIT + 1;
            let err = bad_edits.validate().unwrap_err();
            assert!(err.contains("pinyin.max_correction_edits"), "{err}");

            let mut bad_abbr = EngineParameters::default();
            bad_abbr.pinyin.abbreviations = vec![AbbreviationConfig::InitialPrefixes {
                prefixes: vec!["not_a_prefix".into()],
            }];
            let err = bad_abbr.validate().unwrap_err();
            assert!(err.contains("pinyin.abbreviations"), "{err}");

            let mut bad_reranker_chars = EngineParameters::default();
            bad_reranker_chars.reranker.min_chars = 1;
            let err = bad_reranker_chars.validate().unwrap_err();
            assert!(err.contains("reranker.min_chars"), "{err}");

            let mut bad_reranker_code_len = EngineParameters::default();
            bad_reranker_code_len.reranker.min_code_len =
                RerankerParameters::MIN_CODE_LEN_LIMIT + 1;
            let err = bad_reranker_code_len.validate().unwrap_err();
            assert!(err.contains("reranker.min_code_len"), "{err}");

            let mut bad_reranker_cands = EngineParameters::default();
            bad_reranker_cands.reranker.max_candidates = RerankerParameters::MAX_CANDIDATES_LIMIT + 1;
            let err = bad_reranker_cands.validate().unwrap_err();
            assert!(err.contains("reranker.max_candidates"), "{err}");

            let mut bad_learning = EngineParameters::default();
            bad_learning.learning.max_auto_learn_chars =
                LearningParameters::MAX_AUTO_LEARN_CHARS_LIMIT + 1;
            let err = bad_learning.validate().unwrap_err();
            assert!(err.starts_with("learning."), "{err}");
            assert!(err.contains("learning.max_auto_learn_chars"), "{err}");

            let bad_learning_json = format!(
                r#"{{"learning":{{"max_auto_learn_chars":{}}}}}"#,
                LearningParameters::MAX_AUTO_LEARN_CHARS_LIMIT + 1
            );
            let err = parse_engine_parameters_json(bad_learning_json.as_bytes()).unwrap_err();
            assert!(err.starts_with("learning."), "{err}");
        }
    };
}
