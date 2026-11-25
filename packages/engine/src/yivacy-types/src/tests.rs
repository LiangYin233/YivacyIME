use super::{
    is_single_candidate_char, text_unit_len, Action, Candidate, CandidateAttribute,
    CandidateSource, ErrorCode, KeyModifiers, KeyStroke,
};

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
fn candidate_text_metrics_match_contract() {
    assert!(yivacy_rules::PINYIN_RULES
        .syllables
        .windows(2)
        .all(|pair| pair[0] < pair[1]));

    assert!(is_single_candidate_char("你"));
    assert!(is_single_candidate_char("😀"));
    assert!(!is_single_candidate_char("A"));
    assert!(!is_single_candidate_char("1"));
    assert!(!is_single_candidate_char("你好"));
    assert!(!is_single_candidate_char(""));

    assert_eq!(text_unit_len(""), 0);
    assert_eq!(text_unit_len("你"), 1);
    assert_eq!(text_unit_len("你好"), 2);
    assert_eq!(text_unit_len("make"), 1);
    assert_eq!(text_unit_len("5G"), 1);
    assert_eq!(text_unit_len("5G手机"), 3);
    assert_eq!(text_unit_len("AD钙奶"), 3);
    assert_eq!(text_unit_len("Bluetooth耳机"), 3);
    assert_eq!(text_unit_len("哆啦A梦"), 4);
    assert_eq!(text_unit_len("Model S"), 2);
}
