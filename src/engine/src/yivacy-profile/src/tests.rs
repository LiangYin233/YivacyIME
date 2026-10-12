use super::InputProfile;
use yivacy_types::ErrorCode;

#[test]
fn pinyin_profile_validates_and_rejects_unknown_ids() {
    let profile = InputProfile::pinyin();
    assert!(profile.validate().is_ok());
    assert_eq!(profile.max_code_length, 64);
    assert_eq!(
        InputProfile::builtin("unknown").err().map(|e| e.code()),
        Some(ErrorCode::UnsupportedProfile)
    );
}

#[test]
fn pinyin_abbreviation_forms_cover_initial_and_hybrid_queries() {
    let profile = InputProfile::pinyin();
    assert_eq!(
        profile.split_pinyin("nihao"),
        Some(vec!["ni".to_owned(), "hao".to_owned()])
    );
    let forms = profile.abbreviation_forms("nihao");
    assert!(forms.contains(&"nh".to_owned()));
    assert!(forms.contains(&"nhao".to_owned()));
}

#[test]
fn invalid_duplicate_alphabet_is_rejected() {
    let mut profile = InputProfile::pinyin();
    profile.alphabet = "aabc".to_owned();
    assert_eq!(
        profile.validate().err().map(|error| error.code()),
        Some(ErrorCode::InvalidProfile)
    );
}
