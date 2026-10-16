use super::{Action, ContextScoreSnapshot, ErrorCode, KeyStroke, Modifiers};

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
}

#[test]
fn shortcut_modifiers_are_not_consumed_by_default() {
    assert!(!Modifiers(Modifiers::SHIFT).has_host_shortcut());
    assert!(Modifiers(Modifiers::CONTROL).has_host_shortcut());
}
