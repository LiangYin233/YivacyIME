macro_rules! rules_tests {
    (parameters) => {
        use super::*;
        #[test]
        fn defaults_and_partial_files_match() {
            let defaults = EngineParameters::default();
            defaults.validate().unwrap();
            let parsed: EngineParameters = serde_json::from_str("{}").unwrap();
            assert_eq!(defaults, parsed);
            let example = std::fs::read(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../assets/config/engine.default.json")).unwrap();
            assert_eq!(defaults, EngineParameters::from_json(&example).unwrap());
            let full = serde_json::to_string(&defaults).unwrap();
            assert_eq!(defaults, serde_json::from_str(&full).unwrap());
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
            parameters.max_correction_edits = parameters.pinyin.correction_edit_limit + 1;
            parameters.learning.retry_max_ms = parameters.learning.retry_initial_ms - 1;
            parameters.learning.event_publication_batch = parameters.learning.max_pending_events + 1;
            parameters.octagram.rear_penalty = f64::INFINITY;
            let error = parameters.validate().unwrap_err();
            for field in ["decoder.beam_width", "max_correction_edits", "learning.retry_max_ms",
                "learning.event_publication_batch", "octagram.rear_penalty"] {
                assert!(error.contains(field), "missing {field}: {error}");
            }
        }

        #[test]
        fn validation_preserves_zero_values_and_rejects_nonfinite_weights() {
            let mut parameters = EngineParameters::default();
            parameters.max_correction_edits = 0;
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
}
