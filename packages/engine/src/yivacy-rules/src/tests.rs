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

            assert_eq!(OpenCcProfile::ALL.len(), 19);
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
    };
    (parameters) => {
        use super::*;

        #[test]
        fn defaults_round_trip_and_accept_partial_sections() {
            let defaults = EngineParameters::default();
            defaults.validate().unwrap();
            assert_eq!(EngineParameters::from_json(b"{}").unwrap(), defaults);

            let serialized = serde_json::to_vec(&defaults).unwrap();
            assert_eq!(EngineParameters::from_json(&serialized).unwrap(), defaults);

            let partial = EngineParameters::from_json(
                br#"{
                    "decoder": {"max_sentence_candidates": 6, "words_before_single_chars": 4, "max_octagram_single_syllable_entries": 48, "max_octagram_multi_syllable_entries": 24, "octagram_start_edge_entries": 28, "octagram_start_beam_width": 64},
                    "learning": {"enabled": false, "sqlite_busy_timeout_ms": 2147483647},
                    "octagram": {"context_enabled": false},
                    "pinyin": {"max_correction_edits": 0},
                    "ranking": {"user_context_weight_percent": 37, "boundary_penalty_units": 0, "octagram_boundary_penalty_units": 16, "full_spelling_correction_edit_penalty_q16": 90000, "embedded_literal_penalty_q16": 65536}
                }"#,
            )
            .unwrap();
            assert_eq!(partial.decoder.max_sentence_candidates, 6);
            assert_eq!(partial.decoder.words_before_single_chars, 4);
            assert_eq!(partial.decoder.max_octagram_single_syllable_entries, 48);
            assert_eq!(partial.decoder.max_octagram_multi_syllable_entries, 24);
            assert_eq!(partial.decoder.octagram_start_edge_entries, 28);
            assert_eq!(partial.decoder.octagram_start_beam_width, 64);
            assert_eq!(partial.decoder.max_partial_word_candidates, DecoderParameters::DEFAULT.max_partial_word_candidates);
            assert!(!partial.learning.enabled);
            assert!(!partial.octagram.context_enabled);
            assert_eq!(partial.learning.sqlite_busy_timeout_ms, i32::MAX as u64);
            assert_eq!(partial.pinyin.max_correction_edits, 0);
            assert_eq!(partial.ranking.user_context_weight_percent, 37);
            assert_eq!(partial.ranking.boundary_penalty_units, 0);
            assert_eq!(partial.ranking.octagram_boundary_penalty_units, 16);
            assert_eq!(partial.ranking.full_spelling_correction_edit_penalty_q16, 90_000);
            assert_eq!(partial.ranking.embedded_literal_penalty_q16, 65_536);
        }

        #[test]
        fn strict_json_rejects_unknown_fields_and_trailing_bytes() {
            assert!(EngineParameters::from_json(br#"{"cache":{"unknown":1}}"#).is_err());
            assert!(EngineParameters::from_json(b"{} extra").is_err());
            let err = EngineParameters::from_json(br#"{"decoder":{"beam_width":"wide"}}"#)
                .unwrap_err();
            assert!(err.contains("decoder.beam_width"), "{err}");
        }

        #[test]
        fn validation_enforces_cross_field_ranges_and_finite_weights() {
            let mut params = EngineParameters::default();
            params.decoder.beam_width = 0;
            params.decoder.octagram_start_beam_width = 0;
            params.decoder.max_octagram_single_syllable_entries = 0;
            params.decoder.max_octagram_multi_syllable_entries = 0;
            params.decoder.octagram_start_edge_entries = 0;
            params.decoder.max_sentence_candidates = 0;
            params.decoder.words_before_single_chars = 0;
            params.pinyin.max_correction_edits = params.pinyin.correction_edit_limit + 1;
            params.pinyin.max_sentence_correction_edits = 9;
            params.ranking.user_context_weight_percent =
                params.ranking.max_user_context_weight_percent + 1;
            params.ranking.octagram_boundary_penalty_units =
                params.ranking.max_boundary_penalty_units + 1;
            params.ranking.full_spelling_correction_edit_penalty_q16 = -1;
            params.ranking.embedded_literal_penalty_q16 = -1;
            params.learning.retry_max_ms = params.learning.retry_initial_ms - 1;
            params.learning.event_publication_batch = params.learning.max_pending_events + 1;
            params.learning.sqlite_busy_timeout_ms = i32::MAX as u64 + 1;
            params.octagram.rear_penalty = f64::NAN;
            params.pinyin.abbreviations = vec![AbbreviationConfig::InitialPrefixes {
                prefixes: vec!["not_a_prefix".into()],
            }];

            let err = params.validate().unwrap_err();
            for field in [
                "decoder.beam_width",
                "decoder.octagram_start_beam_width",
                "decoder.max_octagram_single_syllable_entries",
                "decoder.max_octagram_multi_syllable_entries",
                "decoder.octagram_start_edge_entries",
                "decoder.max_sentence_candidates",
                "decoder.words_before_single_chars",
                "pinyin.max_correction_edits",
                "pinyin.max_sentence_correction_edits",
                "ranking.user_context_weight_percent",
                "ranking.octagram_boundary_penalty_units",
                "ranking.full_spelling_correction_edit_penalty_q16",
                "ranking.embedded_literal_penalty_q16",
                "learning.retry_max_ms",
                "learning.event_publication_batch",
                "learning.sqlite_busy_timeout_ms",
                "octagram.rear_penalty",
                "pinyin.abbreviations",
            ] {
                assert!(err.contains(field), "missing {field} in error: {err}");
            }
        }
    };
}
