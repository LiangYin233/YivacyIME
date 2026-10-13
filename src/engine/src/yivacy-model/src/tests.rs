use super::{
    abbreviation_candidates, beam_candidates, best_segments, correction_candidates_with_context,
    exact_candidates, prefix_candidates, segment_edges, ContextModel, CORRECTION_EDIT_PENALTY_Q16,
    MAX_CORRECTION_CANDIDATES,
};
use yivacy_dict::{DictionaryEntry, MemoryDictionary};
use yivacy_types::SegmentKind;

#[test]
fn candidate_order_and_scores_are_independent_of_insertion_order() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("书", "shu", 10),
        DictionaryEntry::new("树", "shu", 20),
    ]);
    let candidates = exact_candidates(&dictionary, "shu", 9);
    assert_eq!(
        candidates
            .iter()
            .map(|value| value.text.as_str())
            .collect::<Vec<_>>(),
        ["树", "书"]
    );
    assert!(candidates[0].score_q16 > candidates[1].score_q16);
    assert!(candidates[0].score_q16 < i32::MAX);
}

#[test]
fn abbreviation_lookup_returns_complete_dictionary_text() {
    let dictionary = MemoryDictionary::new([DictionaryEntry::new("你好", "nihao", 332_885)]);
    let candidates = abbreviation_candidates(&dictionary, "nh", 16);
    assert_eq!(candidates[0].text, "你好");
    assert_eq!(candidates[0].annotation.as_deref(), Some("abbrev"));
    assert!(candidates[0].score_q16 < i32::MAX);
}

#[test]
fn abbreviation_candidates_cover_mixed_and_pure_initial_paths_with_penalties() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("今天吃什么", "jintianchishenme", 100_000),
        DictionaryEntry::new("当年也是", "dangnianyeshi", 100_000),
    ]);

    let mixed = abbreviation_candidates(&dictionary, "jtchishenme", 16);
    let mixed_candidate = mixed
        .iter()
        .find(|candidate| candidate.text == "今天吃什么")
        .expect("mixed spelling should recall the sentence");
    assert_eq!(mixed_candidate.code, "jtchishenme");
    assert_eq!(mixed_candidate.annotation.as_deref(), Some("abbrev"));

    let initials = abbreviation_candidates(&dictionary, "dnys", 16);
    assert_eq!(initials[0].text, "当年也是");
    assert_eq!(
        initials[0].score_q16,
        super::entry_score_q16(100_000, "当年也是") - 9 * super::SPELLING_OMISSION_PENALTY_Q16
    );
}

#[test]
fn unfinished_code_uses_bounded_prefix_recall_and_partial_segment() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("书", "shu", 10),
        DictionaryEntry::new("数", "shua", 20),
    ]);
    let candidates = prefix_candidates(&dictionary, "sh", 16);
    assert_eq!(candidates[0].text, "数");
    assert!(segment_edges(&dictionary, "sh")
        .iter()
        .any(|edge| { edge.kind == SegmentKind::Partial && edge.start == 0 && edge.end == 2 }));
    assert_eq!(
        best_segments(&dictionary, "sh").unwrap()[0].kind,
        SegmentKind::Partial
    );
}

#[test]
fn one_letter_initial_recall_only_returns_single_character_entries() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("我", "wo", 10),
        DictionaryEntry::new("我们", "women", 100_000),
        DictionaryEntry::new("哇", "wa", 20),
        DictionaryEntry::new("哇的一声", "wadeyisheng", 200_000),
    ]);

    let abbreviations = abbreviation_candidates(&dictionary, "w", 16);
    assert!(abbreviations.iter().any(|candidate| candidate.text == "我"));
    assert!(abbreviations
        .iter()
        .all(|candidate| candidate.text.chars().count() == 1));

    let prefixes = prefix_candidates(&dictionary, "w", 16);
    assert!(!prefixes.is_empty());
    assert!(prefixes.iter().any(|candidate| candidate.text == "我"));
    assert!(prefixes
        .iter()
        .all(|candidate| candidate.text.chars().count() == 1));
}

#[test]
fn beam_composes_complete_multi_entry_paths_with_stable_ties() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("词", "ci", 10),
        DictionaryEntry::new("界", "jie", 20),
        DictionaryEntry::new("借", "jie", 5),
    ]);
    let candidates = beam_candidates(&dictionary, "cijie", 8, 8);
    assert_eq!(candidates[0].text, "词界");
    assert!(candidates[0].score_q16 < i32::MAX);
    assert!(candidates[0].score_q16 > i32::MIN);
    assert_eq!(candidates[0].code, "cijie");
    assert!(beam_candidates(&dictionary, "cij", 8, 8).is_empty());
}

#[test]
fn long_sentence_prefers_semantic_phrase_path_over_single_character_frequency() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("今天", "jintian", 501_272),
        DictionaryEntry::new("今天是", "jintianshi", 208_995),
        DictionaryEntry::new("是", "shi", 31_422_712),
        DictionaryEntry::new("你", "ni", 1_422_192),
        DictionaryEntry::new("你的", "nide", 502_307),
        DictionaryEntry::new("的", "de", 76_938_354),
        DictionaryEntry::new("进", "jin", 2_706_350),
        DictionaryEntry::new("天", "tian", 6_797_499),
    ]);
    let candidates = beam_candidates(&dictionary, "jintianshinide", 64, 8);
    assert_eq!(candidates[0].text, "今天是你的");
}

#[test]
fn context_model_falls_back_from_trigram_to_unknown() {
    let model = ContextModel::new(
        [("的".to_owned(), 12_000)],
        [(("是".to_owned(), "你的".to_owned()), 24_000)],
        [(
            ("今天".to_owned(), "是".to_owned(), "你的".to_owned()),
            48_000,
        )],
    );
    assert_eq!(model.score_q16("今天", "是", "你的"), 48_000);
    assert_eq!(model.score_q16("别的", "是", "你的"), 24_000);
    assert_eq!(model.score_q16("别的", "别的", "的"), 12_000);
    assert!(model.score_q16("别的", "别的", "未知") < 0);
}

#[test]
fn best_segments_prefers_exact_edges_and_keeps_raw_tail() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("词", "ci", 10),
        DictionaryEntry::new("界", "jie", 10),
    ]);
    let segments = best_segments(&dictionary, "cijiex").unwrap();
    assert_eq!(
        segments
            .iter()
            .map(|segment| (segment.code.as_str(), segment.kind))
            .collect::<Vec<_>>(),
        vec![
            ("ci", SegmentKind::Exact),
            ("jie", SegmentKind::Exact),
            ("x", SegmentKind::Raw)
        ]
    );
}

#[test]
fn correction_paths_obey_the_whole_input_edit_budget_and_fixed_penalty() {
    let dictionary = MemoryDictionary::new([DictionaryEntry::new("是", "shi", 100)]);

    assert!(correction_candidates_with_context(&dictionary, "dji", 64, 8, 0, None).is_empty());
    assert!(correction_candidates_with_context(&dictionary, "dji", 64, 8, 1, None).is_empty());
    let two_edits = correction_candidates_with_context(&dictionary, "dji", 64, 8, 2, None);
    assert_eq!(two_edits.len(), 1);
    assert_eq!(two_edits[0].text, "是");
    assert_eq!(two_edits[0].annotation.as_deref(), Some("纠错"));
    assert_eq!(two_edits[0].code, "dji");
    assert_eq!(
        two_edits[0].score_q16,
        super::entry_score_q16(100, "是") - 2 * CORRECTION_EDIT_PENALTY_Q16
    );

    let two_syllables = correction_candidates_with_context(&dictionary, "sjidhi", 64, 8, 2, None);
    assert!(two_syllables
        .iter()
        .any(|candidate| candidate.text == "是是"));
    assert!(
        !correction_candidates_with_context(&dictionary, "sjidhi", 64, 8, 1, None)
            .iter()
            .any(|candidate| candidate.text == "是是")
    );
}

#[test]
fn correction_candidate_limit_is_eight_and_exact_beam_order_stays_separate() {
    let dictionary = MemoryDictionary::new(
        (0..12).map(|index| DictionaryEntry::new(format!("候选{index}"), "shi", 100 - index)),
    );
    let exact = beam_candidates(&dictionary, "shi", 64, 64);
    let corrected = correction_candidates_with_context(&dictionary, "sji", 64, 64, 1, None);
    assert_eq!(exact[0].code, "shi");
    assert_eq!(corrected.len(), MAX_CORRECTION_CANDIDATES);
    assert!(corrected
        .iter()
        .all(|candidate| candidate.annotation.as_deref() == Some("纠错")));
}

#[test]
fn apostrophe_pinyin_paths_reach_the_canonical_dictionary_code() {
    let dictionary = MemoryDictionary::new([DictionaryEntry::new("西安", "xian", 100)]);
    let candidates = beam_candidates(&dictionary, "xi'an", 64, 8);
    assert_eq!(candidates[0].text, "西安");
}
