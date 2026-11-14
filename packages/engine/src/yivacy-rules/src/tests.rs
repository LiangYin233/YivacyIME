macro_rules! rules_tests {
    (extensions) => {
        use super::*;

        #[test]
        fn extension_options_have_product_defaults_and_stable_names() {
            let defaults = ExtensionConfig::default();
            assert!(defaults.emoji_enabled);
            assert_eq!(defaults.opencc_profile, OpenCcProfile::Unchanged);
            assert_eq!(serde_json::to_value(defaults).unwrap(), serde_json::json!({
                "emoji_enabled": true,
                "opencc_profile": "unchanged",
            }));
            for (name, expected) in [
                ("unchanged", OpenCcProfile::Unchanged),
                ("s2t", OpenCcProfile::S2t),
                ("s2tw", OpenCcProfile::S2tw),
                ("s2twp", OpenCcProfile::S2twp),
                ("s2hk", OpenCcProfile::S2hk),
                ("s2hkp", OpenCcProfile::S2hkp),
                ("t2s", OpenCcProfile::T2s),
                ("t2tw", OpenCcProfile::T2tw),
                ("t2twp", OpenCcProfile::T2twp),
                ("t2hk", OpenCcProfile::T2hk),
                ("t2hkp", OpenCcProfile::T2hkp),
                ("tw2s", OpenCcProfile::Tw2s),
                ("tw2sp", OpenCcProfile::Tw2sp),
                ("tw2t", OpenCcProfile::Tw2t),
                ("tw2tp", OpenCcProfile::Tw2tp),
                ("hk2s", OpenCcProfile::Hk2s),
                ("hk2sp", OpenCcProfile::Hk2sp),
                ("hk2t", OpenCcProfile::Hk2t),
                ("hk2tp", OpenCcProfile::Hk2tp),
            ] {
                assert_eq!(serde_json::from_str::<OpenCcProfile>(&format!("\"{name}\"")).unwrap(), expected);
                assert_eq!(serde_json::to_value(expected).unwrap(), serde_json::json!(name));
            }
            assert_eq!(OpenCcProfile::ALL.len(), 19);
        }
    };
    (parameters) => {
        use super::*;
        #[test]
        fn defaults_and_partial_files_match() {
            let defaults = EngineParameters::default();
            defaults.validate().unwrap();
            let parsed: EngineParameters = serde_json::from_str("{}").unwrap();
            assert_eq!(defaults, parsed);
            let full = serde_json::to_string(&defaults).unwrap();
            assert_eq!(defaults, serde_json::from_str(&full).unwrap());
        }
        #[test]
        fn grouped_runtime_parameters_load_and_serialize_in_their_sections() {
            let parameters = EngineParameters::from_json(br#"{
                "learning":{"enabled":false},
                "pinyin":{"max_correction_edits":2},
                "ranking":{"user_context_weight_percent":37,"boundary_penalty_units":44}
            }"#).unwrap();
            assert!(!parameters.learning.enabled);
            assert_eq!(parameters.pinyin.max_correction_edits, 2);
            assert_eq!(parameters.ranking.user_context_weight_percent, 37);
            assert_eq!(parameters.ranking.boundary_penalty_units, 44);
            let serialized = serde_json::to_value(&parameters).unwrap();
            assert_eq!(serialized["learning"]["enabled"], false);
            assert_eq!(serialized["pinyin"]["max_correction_edits"], 2);
            assert_eq!(serialized["ranking"]["user_context_weight_percent"], 37);
            assert_eq!(serialized["ranking"]["boundary_penalty_units"], 44);
        }
        #[test]
        fn sqlite_timeout_obeys_the_signed_millisecond_limit() {
            let mut parameters = EngineParameters::default();
            for milliseconds in [0, i32::MAX as u64] {
                parameters.learning.sqlite_busy_timeout_ms = milliseconds;
                parameters.validate().unwrap();
            }
            parameters.learning.sqlite_busy_timeout_ms = i32::MAX as u64 + 1;
            assert!(parameters.validate().unwrap_err().contains("learning.sqlite_busy_timeout_ms"));
        }
        #[test]
        fn errors_name_the_invalid_parameter() {
            assert!(EngineParameters::from_json(br#"{"decoder":{"beam_width":"wide"}}"#).unwrap_err().contains("decoder.beam_width"));
            let mut parameters = EngineParameters::default();
            parameters.learning.retry_initial_ms = 0;
            assert!(parameters.validate().unwrap_err().contains("learning.retry_initial_ms"));
            assert!(serde_json::from_str::<EngineParameters>(r#"{"cache":{"unknown":1}}"#).is_err());
            parameters = EngineParameters::default();
            parameters.pinyin.abbreviations = vec![AbbreviationConfig::InitialPrefixes { prefixes: vec!["invalid".into()] }];
            assert!(parameters.validate().unwrap_err().contains("pinyin.abbreviations"));
        }

        #[test]
        fn validation_reports_nested_and_cross_field_errors_together() {
            let mut parameters = EngineParameters::default();
            parameters.decoder.beam_width = 0;
            parameters.pinyin.max_correction_edits = parameters.pinyin.correction_edit_limit + 1;
            parameters.ranking.user_context_weight_percent = parameters.ranking.max_user_context_weight_percent + 1;
            parameters.learning.retry_max_ms = parameters.learning.retry_initial_ms - 1;
            parameters.learning.event_publication_batch = parameters.learning.max_pending_events + 1;
            parameters.octagram.rear_penalty = f64::INFINITY;
            let error = parameters.validate().unwrap_err();
            for field in ["decoder.beam_width", "pinyin.max_correction_edits", "ranking.user_context_weight_percent", "learning.retry_max_ms",
                "learning.event_publication_batch", "octagram.rear_penalty"] {
                assert!(error.contains(field), "missing {field}: {error}");
            }
        }

        #[test]
        fn validation_preserves_zero_values_and_rejects_nonfinite_weights() {
            let mut parameters = EngineParameters::default();
            parameters.pinyin.max_correction_edits = 0;
            parameters.decoder.max_correction_candidates = 0;
            parameters.ranking.q16_score_unit = 0;
            parameters.cache.max_beam_ranks = 0;
            parameters.learning.sqlite_busy_timeout_ms = 0;
            parameters.validate().unwrap();
            for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
                parameters.learning.default_selection_weight = value;
                assert!(parameters.validate().unwrap_err().contains("learning.default_selection_weight"));
            }
        }
    };
    (key_mapping) => {
        use super::*;

        #[test]
        fn windows_generic_modifier_events_match_their_sided_virtual_keys() {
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
                assert!(!virtual_key_matches(
                    side,
                    generic,
                    scan_code,
                    !extended
                ));
            }
        }

    };
}
