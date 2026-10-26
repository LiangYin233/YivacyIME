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
    };
}
