use super::{InputProfile, PinyinGraph};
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

#[test]
fn pinyin_graph_preserves_full_and_split_syllable_paths() {
    let profile = InputProfile::pinyin();
    let graph = PinyinGraph::new(&profile, "xian", 0);
    assert!(graph
        .edges_from(0)
        .iter()
        .any(|edge| edge.end == 4 && edge.syllable.as_deref() == Some("xian")));
    assert!(graph
        .edges_from(0)
        .iter()
        .any(|edge| edge.end == 2 && edge.syllable.as_deref() == Some("xi")));
    assert!(graph
        .edges_from(2)
        .iter()
        .any(|edge| edge.end == 4 && edge.syllable.as_deref() == Some("an")));
}

#[test]
fn apostrophes_are_hard_syllable_boundaries_and_invalid_syllables_make_no_edge() {
    let profile = InputProfile::pinyin();
    let separated = PinyinGraph::new(&profile, "xi'an", 0);
    assert!(separated.edges_from(0).iter().all(|edge| edge.end <= 2));
    assert!(separated
        .edges_from(2)
        .iter()
        .any(|edge| { edge.end == 3 && edge.syllable.is_none() }));
    assert!(separated
        .edges_from(3)
        .iter()
        .any(|edge| edge.syllable.as_deref() == Some("an")));

    let invalid = PinyinGraph::new(&profile, "xqz", 0);
    assert!(invalid.edges_from(0).is_empty());
}

#[test]
fn pinyin_graph_generates_only_same_row_adjacent_key_substitutions() {
    let profile = InputProfile::pinyin();
    let graph = PinyinGraph::new(&profile, "sji", 1);
    assert!(graph.edges_from(0).iter().any(|edge| {
        edge.end == 3 && edge.syllable.as_deref() == Some("shi") && edge.correction_edits == 1
    }));
    let cross_row = PinyinGraph::new(&profile, "xian", 1);
    assert!(!cross_row
        .edges_from(0)
        .iter()
        .any(|edge| edge.end == 4 && edge.syllable.as_deref() == Some("jian")));

    let two_edits = PinyinGraph::new(&profile, "dji", 2);
    assert!(two_edits.edges_from(0).iter().any(|edge| {
        edge.end == 3 && edge.syllable.as_deref() == Some("shi") && edge.correction_edits == 2
    }));
}

#[test]
fn pinyin_graph_limits_syllables_to_six_letters() {
    let profile = InputProfile::pinyin();
    let graph = PinyinGraph::new(&profile, "zhuang", 0);
    assert!(graph
        .edges_from(0)
        .iter()
        .any(|edge| edge.end == 6 && edge.syllable.as_deref() == Some("zhuang")));
    let longer = PinyinGraph::new(&profile, "zhuangn", 0);
    assert!(!longer.edges_from(0).iter().any(|edge| edge.end == 7));
}

#[test]
fn pinyin_split_handles_maximum_length_input_as_short_syllables() {
    let profile = InputProfile::pinyin();
    let code = "a".repeat(64);
    let syllables = profile
        .split_pinyin(&code)
        .expect("repeated one-letter syllables should split");
    assert_eq!(syllables, vec!["a".to_owned(); 64]);
}

#[test]
fn pinyin_aliases_are_canonicalized_without_crossing_apostrophes() {
    let profile = InputProfile::pinyin();
    assert_eq!(profile.canonicalize_code("lue"), "lve");
    assert_eq!(profile.canonicalize_code("nue"), "nve");
    assert_eq!(profile.canonicalize_code("luehao"), "lvehao");
    assert_eq!(profile.canonicalize_code("lu'e"), "lu'e");
    assert_eq!(profile.legacy_alias_code("lve"), Some("lue".to_owned()));
    assert_eq!(
        profile.legacy_alias_code("nvehao"),
        Some("nuehao".to_owned())
    );
    assert_eq!(profile.legacy_alias_code("lu'e"), None);
    assert_eq!(profile.split_pinyin("lve"), Some(vec!["lve".to_owned()]));
    assert_eq!(profile.split_pinyin("nve"), Some(vec!["nve".to_owned()]));
}

#[test]
fn pinyin_queries_distinguish_single_vowel_and_multi_syllable_paths() {
    let profile = InputProfile::pinyin();
    for syllable in ["a", "de", "shi", "ju", "wo", "lv", "nv"] {
        assert!(profile.is_single_vowel_syllable(syllable), "{syllable}");
    }
    for syllable in ["ai", "xian", "lve", "er"] {
        assert!(!profile.is_single_vowel_syllable(syllable), "{syllable}");
    }
    assert!(!profile.has_multi_syllable_path("de"));
    assert!(profile.has_multi_syllable_path("xian"));
    assert!(profile.has_multi_syllable_path("xi'an"));
}
