macro_rules! yivacy_tests {
    (error) => {
        use super::*;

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
        use yivacy_rules::KeyModifiers;

        #[test]
        fn wire_types_round_trip_and_classify_host_shortcuts() {
            let action = Action::Key(KeyStroke {
                modifiers: KeyModifiers(KeyModifiers::SHIFT | KeyModifiers::CONTROL),
                ..KeyStroke::text('你')
            });
            let encoded = serde_json::to_value(&action).unwrap();
            assert_eq!(encoded["type"], "key");
            assert_eq!(encoded["value"]["modifiers"], 3);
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

            assert!(!KeyModifiers(0).has_host_shortcut());
            assert!(!KeyModifiers(KeyModifiers::SHIFT).has_host_shortcut());
            for bit in [
                KeyModifiers::CONTROL,
                KeyModifiers::ALT,
                KeyModifiers::SUPER,
            ] {
                assert!(KeyModifiers(bit).has_host_shortcut(), "bit {bit:#x}");
            }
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

    (learning) => {
        use super::*;

        #[test]
        fn learning_keys_match_contract() {
            assert!(
                yivacy_rules::PINYIN_RULES
                    .syllables
                    .windows(2)
                    .all(|pair| pair[0] < pair[1])
            );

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
}

pub(crate) use yivacy_tests;
