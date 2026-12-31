macro_rules! yivacy_tests {
    (error) => {
        use super::*;

        #[test]
        fn error_codes_keep_abi_values() {
            for (code, expected) in [
                (ErrorCode::InvalidInput, 1001),
                (ErrorCode::InputTooLong, 1004),
                (ErrorCode::CandidateOutOfRange, 1005),
                (ErrorCode::NoComposition, 2002),
                (ErrorCode::InvalidHandle, 3002),
                (ErrorCode::ResourceLimit, 4001),
                (ErrorCode::CorruptPack, 4002),
                (ErrorCode::UnsupportedPack, 4003),
                (ErrorCode::Io, 4004),
                (ErrorCode::Parse, 4005),
                (ErrorCode::Internal, 5001),
            ] {
                assert_eq!(code.as_u32(), expected, "{code:?}");
            }
        }

        #[test]
        fn error_detail_formats_without_pii_and_keeps_copy_semantics() {
            let bare = YivacyError::new(ErrorCode::CorruptPack);
            assert_eq!(bare.code(), ErrorCode::CorruptPack);
            assert_eq!(bare.detail(), ErrorDetail::None);
            assert_eq!(bare.to_string(), "CorruptPack (4002)");

            let dict = YivacyError::with_detail(
                ErrorCode::CorruptPack,
                ErrorDetail::DictImage(DictImageError::SectionOutOfBounds { section: 10 }),
            );
            assert_eq!(
                dict.to_string(),
                "CorruptPack (4002: dict.section_out_of_bounds[10])"
            );

            let reranker = YivacyError::with_detail(
                ErrorCode::Io,
                ErrorDetail::Reranker(RerankerError::OrtDylibLoad),
            );
            assert_eq!(reranker.to_string(), "Io (4004: reranker.ort_dylib_load)");

            let store = YivacyError::with_detail(
                ErrorCode::Io,
                ErrorDetail::UserStore(UserStoreError::Sqlite { sqlite_code: 11 }),
            );
            assert_eq!(store.to_string(), "Io (4004: user_store.sqlite[11])");

            let io = YivacyError::with_detail(
                ErrorCode::Io,
                ErrorDetail::Io {
                    resource: ResourceKind::RerankerOnnx,
                    kind: IoErrorKind::NotFound,
                },
            );
            assert_eq!(io.to_string(), "Io (4004: io.reranker_onnx.not_found)");
            assert_ne!(bare, dict);
            assert!(std::mem::size_of::<YivacyError>() <= 16);
        }
    };

    (session) => {
        use super::*;

        #[test]
        fn wire_types_round_trip() {
            let action = Action::InsertChar('你');
            let encoded = serde_json::to_value(&action).unwrap();
            assert_eq!(serde_json::from_value::<Action>(encoded).unwrap(), action);

            let candidate = Candidate {
                id: 7,
                text: "你好".into(),
                consumed_code_len: 5,
                code: "nihao".into(),
                source: CandidateSource::Dictionary,
                score_q16: -1024,
                attributes: vec![CandidateAttribute::Abbreviation, CandidateAttribute::User],
                annotation: Some("tag".into()),
            };
            let round_trip: Candidate =
                serde_json::from_value(serde_json::to_value(&candidate).unwrap()).unwrap();
            assert_eq!(round_trip, candidate);
        }

        #[test]
        fn text_metrics_match_contract() {
            assert!(is_single_candidate_char("你") && is_single_candidate_char("😀"));
            assert!(
                !is_single_candidate_char("A")
                    && !is_single_candidate_char("1")
                    && !is_single_candidate_char("你好")
                    && !is_single_candidate_char("")
            );
            for (text, len) in [
                ("", 0),
                ("你", 1),
                ("你好", 2),
                ("make", 1),
                ("5G", 1),
                ("5G手机", 3),
                ("AD钙奶", 3),
                ("Bluetooth耳机", 3),
                ("哆啦A梦", 4),
                ("Model S", 2),
            ] {
                assert_eq!(text_unit_len(text), len, "text={text}");
            }
        }
    };

    (pinyin) => {
        use super::*;

        #[test]
        fn syllable_list_is_sorted() {
            assert!(
                PINYIN_RULES
                    .syllables
                    .windows(2)
                    .all(|pair| pair[0] < pair[1])
            );
        }
    };

    (learning) => {
        use super::*;

        #[test]
        fn learning_keys_match_contract() {
            let token = |code: &str, text: &str, reading: &[&str]| LearningToken {
                code: code.to_owned(),
                text: text.to_owned(),
                reading: reading.iter().map(|part| (*part).to_owned()).collect(),
            };
            assert!(valid_reading(&["ni".to_owned(), "hao".to_owned()]) && valid_reading(&[]));
            assert!(
                !valid_reading(&["ni hao".to_owned()])
                    && !valid_reading(&[String::new()])
                    && !valid_reading(&["ni".repeat(33)])
            );
            assert!(
                valid_entry_code("nihao")
                    && !valid_entry_code("")
                    && !valid_entry_code(&"a".repeat(257))
            );

            let tokens = [token("ni", "你", &["ni"]), token("hao", "好", &["hao"])];
            let refs: Vec<&LearningToken> = tokens.iter().collect();
            assert_eq!(authoritative_reading(&refs), ["ni", "hao"]);
            // The reading wins over the raw abbreviation whenever it is usable.
            assert_eq!(
                learning_phrase_code("nihao", &["ni".to_owned(), "hao".to_owned()]),
                "nihao"
            );
            assert_eq!(
                learning_phrase_code("nh", &["ni".to_owned(), "hao".to_owned()]),
                "nihao"
            );
            // An unusable token path keeps the raw code as the key.
            let empty = [token("ni", "你", &[])];
            let empty_refs: Vec<&LearningToken> = empty.iter().collect();
            assert!(authoritative_reading(&empty_refs).is_empty());
            assert_eq!(learning_phrase_code("nihao", &[]), "nihao");
            assert_eq!(learning_phrase_code("nh", &[]), "nh");
        }
    };
    (config) => {
        use super::*;
        use std::collections::BTreeSet;

        #[test]
        fn extension_config_defaults_and_all_opencc_profiles_round_trip() {
            let defaults = ExtensionConfig::default();
            assert!(defaults.emoji_enabled && defaults.symbol_enabled);
            assert_eq!(defaults.opencc_profile, OpenCcProfile::Unchanged);
            let value = serde_json::to_value(defaults).unwrap();
            assert_eq!(serde_json::from_value::<ExtensionConfig>(value).unwrap(), defaults);
            let legacy = r#"{"emoji_enabled":false,"opencc_profile":"unchanged"}"#;
            let loaded_legacy: ExtensionConfig = serde_json::from_str(legacy).unwrap();
            assert!(!loaded_legacy.emoji_enabled && loaded_legacy.symbol_enabled);

            assert_eq!(OpenCcProfile::ALL.len(), 5);
            let mut names = BTreeSet::new();
            for profile in OpenCcProfile::ALL {
                let json = serde_json::to_string(&profile).unwrap();
                assert!(names.insert(json.clone()), "duplicate profile {json}");
                assert_eq!(serde_json::from_value::<OpenCcProfile>(serde_json::from_str(&json).unwrap()).unwrap(), profile);
            }
        }

        fn parse_engine_parameters_json(bytes: &[u8]) -> Result<EngineParameters, String> {
            let mut deserializer = serde_json::Deserializer::from_slice(bytes);
            let value: EngineParameters =
                serde::Deserialize::deserialize(&mut deserializer).map_err(|e| e.to_string())?;
            deserializer.end().map_err(|e| e.to_string())?;
            value.validate()?;
            Ok(value)
        }

        #[test]
        fn defaults_round_trip_accept_partial_sections_and_reject_strict_json_violations() {
            let defaults = EngineParameters::default();
            defaults.validate().unwrap();
            assert!(defaults.octagram.context_enabled && defaults.reranker.context_enabled);
            assert_eq!(defaults.learning.max_auto_learn_chars, 6);
            assert_eq!(parse_engine_parameters_json(b"{}").unwrap(), defaults);
            let serialized = serde_json::to_vec(&defaults).unwrap();
            assert_eq!(parse_engine_parameters_json(&serialized).unwrap(), defaults);

            let partial = parse_engine_parameters_json(
                br#"{
                    "learning": {"enabled": false},
                    "octagram": {"context_enabled": false},
                    "reranker": {"enabled": false, "context_enabled": false, "min_chars": 6, "min_code_len": 24, "max_candidates": 8},
                    "pinyin": {"max_correction_edits": 0}
                }"#,
            )
            .unwrap();
            assert!(!partial.learning.enabled && partial.learning.max_auto_learn_chars == 6);
            assert!(!partial.octagram.context_enabled);
            assert!(
                !partial.reranker.enabled
                    && !partial.reranker.context_enabled
                    && partial.reranker.min_chars == 6
                    && partial.reranker.min_code_len == 24
                    && partial.reranker.max_candidates == 8
            );
            assert_eq!(partial.pinyin.max_correction_edits, 0);

            for max_chars in [0u8, 1, LearningParameters::MAX_AUTO_LEARN_CHARS_LIMIT] {
                let json = format!(r#"{{"learning":{{"max_auto_learn_chars":{max_chars}}}}}"#);
                let parsed = parse_engine_parameters_json(json.as_bytes()).unwrap();
                assert_eq!(parsed.learning.max_auto_learn_chars, max_chars);
            }

            assert!(parse_engine_parameters_json(br#"{"unknown":1}"#).is_err());
            assert!(parse_engine_parameters_json(br#"{"pinyin":{"unknown":1}}"#).is_err());
            assert!(parse_engine_parameters_json(br#"{"reranker":{"unknown":1}}"#).is_err());
            assert!(parse_engine_parameters_json(b"{} extra").is_err());
            assert!(parse_engine_parameters_json(br#"{"pinyin":{"max_correction_edits":"wide"}}"#).is_err());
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

pub(crate) use yivacy_tests;
