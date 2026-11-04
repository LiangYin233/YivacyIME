use super::{
    Action, ContextScoreSnapshot, ErrorCode, KeyStroke, LearnedWord, LearnedWordIndex, Modifiers,
};

#[test]
fn learned_word_index_groups_readings_and_sorts_each_bucket() {
    let index = LearnedWordIndex::new(vec![
        LearnedWord {
            code: "ni".to_owned(),
            text: "你".to_owned(),
            reading: vec!["ni".to_owned()],
            preference_q16: 2,
            permanent: false,
        },
        LearnedWord {
            code: "nihao".to_owned(),
            text: "你好".to_owned(),
            reading: vec!["ni".to_owned(), "hao".to_owned()],
            preference_q16: 1,
            permanent: true,
        },
        LearnedWord {
            code: "ni".to_owned(),
            text: "妮".to_owned(),
            reading: vec!["ni".to_owned()],
            preference_q16: 3,
            permanent: false,
        },
        LearnedWord {
            code: "legacy".to_owned(),
            text: "旧词".to_owned(),
            reading: Vec::new(),
            preference_q16: 4,
            permanent: true,
        },
    ]);

    let ni_groups = index.groups_for_first_syllable("ni").collect::<Vec<_>>();
    assert_eq!(ni_groups.len(), 2);
    let ni = ni_groups
        .iter()
        .find(|group| group.reading == ["ni"])
        .expect("single-syllable group should exist");
    assert_eq!(ni.words[0].text, "妮");
    assert_eq!(ni.words[1].text, "你");
    assert_eq!(
        index
            .groups()
            .iter()
            .map(|group| group.words.len())
            .sum::<usize>(),
        3
    );
    assert!(index.is_permanent_phrase("legacy", "旧词"));
}

#[test]
fn learned_word_index_enforces_the_entry_text_limit() {
    let allowed = "😀".repeat(256);
    let oversized = "😀".repeat(257);
    let index = LearnedWordIndex::new(
        [&allowed, &oversized]
            .map(|text| LearnedWord {
                code: "ci".into(),
                text: text.clone(),
                reading: vec!["ci".into()],
                preference_q16: 1,
                permanent: true,
            })
            .into(),
    );

    assert_eq!(index.groups()[0].words.len(), 1);
    assert!(index.is_permanent_phrase("ci", &allowed));
    assert!(!index.is_permanent_phrase("ci", &oversized));
}

struct CustomContextScorer;

impl ContextScoreSnapshot for CustomContextScorer {
    fn score_q16(&self, _previous_word: &str, _next_word: &str) -> i32 {
        0
    }
}

#[test]
fn custom_context_scorers_keep_the_full_history_cache_contract_by_default() {
    let scorer = CustomContextScorer;
    assert_eq!(scorer.context_history_window(&[]), None);
    assert_eq!(scorer.context_history_window(&["词".to_owned()]), None);
    assert!(scorer.has_ranking_data());
}

#[test]
fn error_codes_remain_stable() {
    assert_eq!(ErrorCode::NoComposition.as_u32(), 2002);
    assert_eq!(ErrorCode::CorruptPack.as_u32(), 4002);
}

#[test]
fn action_json_is_versionable_and_round_trips() {
    let action = Action::Key(KeyStroke::text('你'));
    let json = serde_json::to_string(&action).expect("action JSON should serialize");
    assert_eq!(
        json,
        r#"{"type":"key","value":{"virtual_key":0,"unicode":"你","modifiers":0}}"#
    );
    let decoded: Action = serde_json::from_str(&json).expect("action JSON should deserialize");
    assert_eq!(decoded, action);

    let modifiers: Modifiers = super::KeyModifiers(Modifiers::SHIFT | Modifiers::CONTROL);
    let action = Action::Key(KeyStroke {
        modifiers,
        ..KeyStroke::text('a')
    });
    let json = serde_json::to_value(&action).unwrap();
    assert_eq!(json["value"]["modifiers"], 3);
    assert_eq!(serde_json::from_value::<Action>(json).unwrap(), action);
}

#[test]
fn candidate_json_keeps_properties_separate_from_extension_text() {
    use super::{Candidate, CandidateAttribute, CandidateSource};
    let candidate = Candidate {
        id: 1,
        text: "你好".into(),
        consumed_code_len: 2,
        code: "nh".into(),
        source: CandidateSource::Dictionary,
        score_q16: 10,
        attributes: vec![CandidateAttribute::Abbreviation, CandidateAttribute::User],
        annotation: None,
    };
    let json = serde_json::to_value(&candidate).unwrap();
    assert_eq!(
        json["attributes"],
        serde_json::json!(["abbreviation", "user"])
    );
    assert!(json["annotation"].is_null());
    assert_eq!(
        serde_json::from_value::<Candidate>(json).unwrap(),
        candidate
    );
}

#[test]
fn shortcut_modifiers_are_not_consumed_by_default() {
    assert!(!Modifiers(Modifiers::SHIFT).has_host_shortcut());
    assert!(Modifiers(Modifiers::CONTROL).has_host_shortcut());
}
