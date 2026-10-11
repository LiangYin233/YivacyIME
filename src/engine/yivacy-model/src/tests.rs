use super::{
    abbreviation_candidates, beam_candidates, best_segments, exact_candidates,
    prefix_candidates, segment_edges, ContextModel,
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
