use super::{
    is_single_candidate_char, text_unit_len, Action, Candidate, CandidateAttribute,
    CandidateSource, ErrorCode, KeyModifiers, KeyStroke, LearnedWord, LearnedWordIndex,
    MAX_ENTRY_CHARS,
};

fn learned_word(
    code: &str,
    text: &str,
    reading: &[&str],
    preference_q16: i32,
    permanent: bool,
) -> LearnedWord {
    LearnedWord {
        code: code.to_owned(),
        text: text.to_owned(),
        reading: reading.iter().map(|s| (*s).to_owned()).collect(),
        preference_q16,
        permanent,
    }
}

#[test]
fn error_codes_keep_abi_values() {
    for (code, expected) in [
        (ErrorCode::Ok, 0),
        (ErrorCode::InvalidInput, 1001),
        (ErrorCode::InputTooLong, 1004),
        (ErrorCode::CandidateOutOfRange, 1005),
        (ErrorCode::NoComposition, 2002),
        (ErrorCode::InvalidHandle, 3002),
        (ErrorCode::BufferTooSmall, 3003),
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
fn learned_word_index_groups_sorts_and_validates_scalar_limits() {
    let max_text = "😀".repeat(MAX_ENTRY_CHARS);
    let oversized_text = "😀".repeat(MAX_ENTRY_CHARS + 1);
    let index = LearnedWordIndex::new(vec![
        learned_word("ni", "你", &["ni"], 10, false),
        learned_word("ni", "妮", &["ni"], 20, false),
        learned_word("ni", "泥", &["ni"], 20, false),
        learned_word("nihao", "你好", &["ni", "hao"], 5, true),
        learned_word("legacy", "旧词", &[], 50, true),
        learned_word("", "空码", &["kong"], 100, true),
        learned_word("ci", "", &["ci"], 100, true),
        learned_word("ci", &max_text, &["ci"], 1, true),
        learned_word("ci", &oversized_text, &["ci"], 999, true),
    ]);

    let ni_groups: Vec<_> = index.groups_for_first_syllable("ni").collect();
    assert_eq!(ni_groups.len(), 2);
    let ni_bucket = ni_groups.iter().find(|g| g.reading == ["ni"]).unwrap();
    let ni_texts: Vec<_> = ni_bucket.words.iter().map(|w| w.text.as_str()).collect();
    assert_eq!(ni_texts, ["妮", "泥", "你"]);

    assert!(index.is_permanent_phrase("nihao", "你好"));
    assert!(index.is_permanent_phrase("legacy", "旧词"));
    assert!(index.is_permanent_phrase("ci", &max_text));
    assert!(!index.is_permanent_phrase("ci", &oversized_text));
    assert!(!index.is_permanent_phrase("", "空码"));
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
fn candidate_text_metrics_and_non_pinyin_learned_tokens_match_contract() {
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

    let pure_chinese = LearnedWordIndex::new(vec![
        learned_word("ni", "你", &["ni"], 10, false),
        learned_word("nihao", "你好", &["ni", "hao"], 20, true),
    ]);
    assert!(pure_chinese.non_pinyin_first_tokens().is_empty());

    let mixed = LearnedWordIndex::new(vec![
        learned_word("nihao", "你好", &["ni", "hao"], 20, true),
        learned_word("adgainai", "AD钙奶", &["ad", "gai", "nai"], 30, false),
        learned_word("adben", "AD本", &["ad", "ben"], 15, false),
        learned_word("bluetooth", "bluetooth", &["bluetooth"], 10, false),
        learned_word("agux", "A股好", &["a", "gu", "hao"], 10, false),
    ]);
    assert_eq!(mixed.non_pinyin_first_tokens(), &["ad", "bluetooth"]);
}
