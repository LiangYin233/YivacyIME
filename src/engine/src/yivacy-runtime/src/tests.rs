use super::{append_correction_candidates, merge_candidates, Engine};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use yivacy_dict::{DictionaryEntry, MemoryDictionary};
use yivacy_types::{
    Action, Candidate, CandidateSource, ErrorCode, KeyStroke, LearningEvent, LearningSink,
    SnapshotStatus,
};

#[derive(Default)]
struct RecordingSink(Mutex<Vec<LearningEvent>>);

impl LearningSink for RecordingSink {
    fn record(&self, event: LearningEvent) -> bool {
        self.0.lock().expect("sink lock should work").push(event);
        true
    }
}

fn type_code(session: &mut super::Session, code: &str) {
    for key in code.chars() {
        let expected = session.snapshot().revision;
        session
            .handle(expected, Action::Key(KeyStroke::text(key)))
            .expect("key should be accepted");
    }
}

fn dictionary_engine() -> Engine {
    Engine::with_dictionary(MemoryDictionary::new([
        DictionaryEntry::new("书", "shu", 100),
        DictionaryEntry::new("数", "shu", 90),
    ]))
}

#[test]
fn edits_keep_previous_candidates_until_the_requested_refresh() {
    let engine = dictionary_engine();
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    type_code(&mut session, "shu");
    let previous_candidates = session.snapshot().candidates.clone();
    let previous_last_id = previous_candidates
        .last()
        .expect("typed input has candidates")
        .id;

    let edited = session
        .edit(
            session.snapshot().revision,
            Action::Key(KeyStroke::text('a')),
        )
        .expect("edit should update preedit");
    assert_eq!(edited.snapshot.preedit, "shua");
    assert_eq!(edited.snapshot.candidates, previous_candidates);
    assert!(!session.candidates_current());
    assert_eq!(
        session.handle(edited.snapshot.revision, Action::Commit),
        Err(yivacy_types::YivacyError::new(ErrorCode::StaleSnapshot))
    );
    assert_eq!(
        session.refresh_candidates(edited.snapshot.revision - 1),
        Err(yivacy_types::YivacyError::new(ErrorCode::StaleSnapshot))
    );

    let refreshed = session
        .refresh_candidates(edited.snapshot.revision)
        .expect("latest input should refresh");
    assert_eq!(refreshed.snapshot.preedit, "shua");
    assert!(session.candidates_current());
    assert!(refreshed
        .snapshot
        .candidates
        .iter()
        .all(|candidate| candidate.id > previous_last_id));
}

#[test]
fn correction_candidate_requires_explicit_selection_and_is_not_learned() {
    let sink = Arc::new(RecordingSink::default());
    let engine = Engine::with_dictionary(MemoryDictionary::new([DictionaryEntry::new(
        "是", "shi", 100,
    )]))
    .with_learning_sink(Arc::clone(&sink));
    let mut explicit = engine.new_session("pinyin").expect("profile should exist");
    type_code(&mut explicit, "sji");
    let candidates = &explicit.snapshot().candidates;
    let correction_index = candidates
        .iter()
        .position(|candidate| candidate.annotation.as_deref() == Some("纠错"))
        .expect("the adjacent-key path should be shown");
    assert_eq!(candidates[correction_index].text, "是");
    assert_eq!(candidates[correction_index].code, "sji");
    assert!(candidates[correction_index + 1..]
        .iter()
        .all(|candidate| candidate.annotation.as_deref() == Some("纠错")));
    let correction_id = candidates[correction_index].id;

    let corrected = explicit
        .commit_candidate(explicit.snapshot().revision, correction_id)
        .expect("explicit correction selection should commit");
    assert_eq!(corrected.committed.unwrap().text, "是");
    assert!(sink.0.lock().expect("sink lock should work").is_empty());

    let mut plain_enter = engine.new_session("pinyin").expect("profile should exist");
    type_code(&mut plain_enter, "sji");
    let committed = plain_enter
        .handle(plain_enter.snapshot().revision, Action::Commit)
        .expect("plain Enter should commit the raw input");
    assert_eq!(committed.committed.unwrap().text, "sji");
}

#[test]
fn correction_limit_zero_disables_correction_candidates() {
    let engine = Engine::with_dictionary(MemoryDictionary::new([DictionaryEntry::new(
        "是", "shi", 100,
    )]))
    .with_max_correction_edits(0);
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    type_code(&mut session, "sji");
    assert!(session
        .snapshot()
        .candidates
        .iter()
        .all(|candidate| candidate.annotation.as_deref() != Some("纠错")));
}

#[test]
fn session_runs_candidate_fallback_commit_and_returns_to_idle() {
    let engine = dictionary_engine();
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    assert_eq!(session.snapshot().status, SnapshotStatus::Idle);

    type_code(&mut session, "shu");
    assert_eq!(session.snapshot().preedit, "shu");
    assert_eq!(session.snapshot().candidates[0].text, "书");
    assert_eq!(
        session.snapshot().segments[0].kind,
        yivacy_types::SegmentKind::Exact
    );

    let result = session
        .handle(session.snapshot().revision, Action::Commit)
        .expect("commit should work");
    assert_eq!(
        result.committed.as_ref().map(|commit| commit.text.as_str()),
        Some("书")
    );
    assert_eq!(result.snapshot.status, SnapshotStatus::Idle);
    assert!(result.snapshot.preedit.is_empty());
    assert!(result.snapshot.candidates.is_empty());
}

#[test]
fn empty_input_cancel_and_repeated_reset_are_deterministic() {
    let engine = dictionary_engine();
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    let empty = session
        .handle(0, Action::Backspace)
        .expect("empty backspace is a no-op");
    assert_eq!(empty.snapshot.preedit, "");
    let reset = session
        .handle(1, Action::Reset)
        .expect("reset is idempotent");
    assert_eq!(reset.snapshot.revision, 2);
    assert_eq!(reset.snapshot.status, SnapshotStatus::Idle);
    let cancelled = session
        .handle(2, Action::Cancel)
        .expect("cancel on idle is safe");
    assert_eq!(cancelled.snapshot.revision, 3);
}

#[test]
fn raw_input_fallback_and_stale_actions_are_explicit() {
    let engine = dictionary_engine();
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    type_code(&mut session, "zzq");
    let current_revision = session.snapshot().revision;
    assert_eq!(
        session.snapshot().candidates[0].source,
        CandidateSource::Fallback
    );
    assert_eq!(session.snapshot().candidates[0].text, "zzq");
    assert_eq!(
        session
            .handle(current_revision - 1, Action::Backspace)
            .err()
            .map(|e| e.code()),
        Some(ErrorCode::StaleSnapshot)
    );
    assert_eq!(session.snapshot().revision, current_revision);
}

#[test]
fn candidates_refresh_when_an_edit_changes_the_code() {
    let engine = dictionary_engine();
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    type_code(&mut session, "shu");
    assert_eq!(session.snapshot().candidates[0].text, "书");
    session
        .handle(
            session.snapshot().revision,
            Action::Key(KeyStroke::text('r')),
        )
        .expect("key can be appended");
    assert_eq!(session.snapshot().preedit, "shur");
    assert_eq!(session.snapshot().status, SnapshotStatus::CandidateVisible);
}

#[test]
fn rejected_actions_preserve_input_snapshot_and_learning() {
    let sink = Arc::new(RecordingSink::default());
    let engine = dictionary_engine().with_learning_sink(Arc::clone(&sink));
    let mut session = engine.new_session("pinyin").unwrap();
    session.profile.max_code_length = 3;
    type_code(&mut session, "shu");
    let snapshot = session.snapshot().clone();
    let input = session.input.clone();
    let next_id = session.next_candidate_id;
    let unchanged = |session: &super::Session| {
        assert_eq!(session.snapshot(), &snapshot);
        assert_eq!(session.input, input);
        assert_eq!(session.next_candidate_id, next_id);
        assert_eq!(session.timestamp_bucket, 0);
        assert!(sink.0.lock().unwrap().is_empty());
    };

    assert_eq!(
        session
            .handle(snapshot.revision - 1, Action::Backspace)
            .unwrap_err()
            .code(),
        ErrorCode::StaleSnapshot
    );
    unchanged(&session);
    assert_eq!(
        session
            .commit_candidate(snapshot.revision, u32::MAX)
            .unwrap_err()
            .code(),
        ErrorCode::StaleSnapshot
    );
    unchanged(&session);
    let mut stroke = KeyStroke::text('r');
    stroke.timestamp_ms = 60_000;
    assert_eq!(
        session
            .handle(snapshot.revision, Action::Key(stroke))
            .unwrap_err()
            .code(),
        ErrorCode::InputTooLong
    );
    unchanged(&session);

    session.next_candidate_id = u32::MAX - 1;
    assert_eq!(
        session
            .handle(snapshot.revision, Action::Backspace)
            .unwrap_err()
            .code(),
        ErrorCode::ResourceLimit
    );
    assert_eq!(session.next_candidate_id, u32::MAX - 1);
    session.next_candidate_id = next_id;
    unchanged(&session);

    let committed = session
        .commit_candidate(snapshot.revision, snapshot.candidates[0].id)
        .unwrap();
    assert_eq!(committed.committed.unwrap().text, "书");
    assert_eq!(sink.0.lock().unwrap().len(), 1);
}

#[test]
fn cursor_moves_reuse_candidates_and_return_independent_snapshots() {
    let mut session = dictionary_engine().new_session("pinyin").unwrap();
    type_code(&mut session, "shu");
    let before = session.snapshot().clone();
    let mut moved = session
        .handle(before.revision, Action::MoveCursor { delta: -1 })
        .unwrap();
    assert_eq!(moved.snapshot.candidates, before.candidates);
    assert_eq!(moved.snapshot.cursor_utf16, 2);
    assert_eq!(moved.snapshot.revision, before.revision + 1);
    let current = session.snapshot().clone();
    moved.snapshot.candidates.clear();
    assert_eq!(session.snapshot(), &current);
    assert_eq!(
        session
            .commit_candidate(before.revision, before.candidates[0].id)
            .unwrap_err()
            .code(),
        ErrorCode::StaleSnapshot
    );
    assert_eq!(session.snapshot(), &current);
    let committed = session
        .commit_candidate(current.revision, before.candidates[0].id)
        .unwrap();
    assert_eq!(committed.committed.unwrap().text, "书");
}

#[test]
fn revision_exhaustion_preserves_the_composition() {
    let mut session = dictionary_engine().new_session("pinyin").unwrap();
    type_code(&mut session, "shu");
    session.snapshot.revision = u64::MAX;
    let before = session.snapshot().clone();
    let input = session.input.clone();
    let next_id = session.next_candidate_id;
    assert_eq!(
        session
            .handle(u64::MAX, Action::Backspace)
            .unwrap_err()
            .code(),
        ErrorCode::ResourceLimit
    );
    assert_eq!(session.snapshot(), &before);
    assert_eq!(session.input, input);
    assert_eq!(session.next_candidate_id, next_id);
}

#[test]
fn candidate_merge_keeps_the_best_score_and_any_complete_commit_path() {
    let exact = Candidate {
        id: 1,
        text: "书".to_owned(),
        code: "shu".to_owned(),
        source: CandidateSource::Dictionary,
        score_q16: 10,
        annotation: None,
    };
    let prefix = Candidate {
        id: 2,
        code: "shuru".to_owned(),
        score_q16: 30,
        ..exact.clone()
    };
    let abbreviation = Candidate {
        id: 3,
        code: "sh".to_owned(),
        annotation: Some("abbrev".to_owned()),
        ..exact.clone()
    };
    let other_prefix = Candidate {
        id: 4,
        text: "输入".to_owned(),
        score_q16: 40,
        ..prefix.clone()
    };
    for complete in [exact, abbreviation] {
        for duplicate in [
            vec![complete.clone(), prefix.clone()],
            vec![prefix.clone(), complete.clone()],
        ] {
            let mut candidates = duplicate;
            candidates.push(other_prefix.clone());
            let merged = merge_candidates(candidates, "shu", 2);
            assert_eq!(merged[0], other_prefix);
            assert_eq!(
                merged[1],
                Candidate {
                    code: "shu".to_owned(),
                    ..prefix.clone()
                }
            );
            assert_eq!(
                merge_candidates(merged, "shu", 1),
                vec![other_prefix.clone()]
            );
        }
    }
}

#[test]
fn gram_annotation_tracks_positive_score_contribution_and_preserves_other_labels() {
    let base = Candidate {
        id: 1,
        text: "甲乙".to_owned(),
        code: "ab".to_owned(),
        source: CandidateSource::Dictionary,
        score_q16: 10,
        annotation: None,
    };
    let lower_gram = Candidate {
        score_q16: 9,
        annotation: Some("gram".to_owned()),
        ..base.clone()
    };
    let merged = merge_candidates(vec![base.clone(), lower_gram], "ab", 8);
    assert_eq!(merged[0].annotation, None);

    let tied_gram = Candidate {
        score_q16: 10,
        annotation: Some("gram".to_owned()),
        ..base.clone()
    };
    let merged = merge_candidates(vec![base, tied_gram], "ab", 8);
    assert_eq!(merged[0].annotation.as_deref(), Some("gram"));

    let combined = super::append_annotation(Some("user"), "gram");
    assert_eq!(combined.as_deref(), Some("gram · user"));
    assert!(super::has_annotation(combined.as_deref(), "gram"));
    assert!(super::has_annotation(combined.as_deref(), "user"));
    let abbreviation = super::append_annotation(Some("abbrev"), "gram");
    assert!(super::has_annotation(abbreviation.as_deref(), "abbrev"));
}

#[test]
fn correction_candidates_use_reserved_slots_after_existing_candidates() {
    let regular: Vec<_> = (0..64)
        .map(|index| Candidate {
            id: index + 1,
            text: format!("普通{index}"),
            code: "input".to_owned(),
            source: CandidateSource::Dictionary,
            score_q16: 64 - index as i32,
            annotation: None,
        })
        .collect();
    let corrections: Vec<_> = (0..8)
        .map(|index| Candidate {
            id: 100 + index,
            text: format!("纠正{index}"),
            code: "input".to_owned(),
            source: CandidateSource::Dictionary,
            score_q16: 0,
            annotation: Some("纠错".to_owned()),
        })
        .collect();

    let combined = append_correction_candidates(regular.clone(), corrections.clone(), 64);
    assert_eq!(combined.len(), 64);
    assert_eq!(
        combined[..56],
        regular[..56],
        "existing candidate order should remain intact"
    );
    assert_eq!(
        combined[56..]
            .iter()
            .map(|candidate| candidate.annotation.as_deref())
            .collect::<Vec<_>>(),
        vec![Some("纠错"); 8]
    );
    assert_eq!(
        append_correction_candidates(regular.clone(), Vec::new(), 64),
        regular
    );
}

#[test]
fn candidate_ids_are_monotonic_across_snapshot_revisions() {
    let engine = dictionary_engine();
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    type_code(&mut session, "shu");
    let old_ids: Vec<_> = session
        .snapshot()
        .candidates
        .iter()
        .map(|candidate| candidate.id)
        .collect();
    session
        .handle(session.snapshot().revision, Action::Backspace)
        .expect("backspace should update code");
    let new_ids: Vec<_> = session
        .snapshot()
        .candidates
        .iter()
        .map(|candidate| candidate.id)
        .collect();
    assert!(new_ids
        .iter()
        .all(|id| *id > *old_ids.iter().max().unwrap()));
}

#[test]
fn full_candidate_list_is_returned_without_paging() {
    let dictionary = MemoryDictionary::new(
        (0..11).map(|index| DictionaryEntry::new(format!("词{index}"), "ci", index)),
    );
    let engine = Engine::with_dictionary(dictionary);
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    type_code(&mut session, "ci");
    // The engine hands the window the whole ranked list; the window paginates.
    assert_eq!(session.snapshot().candidates.len(), 11);
    let candidate_id = session.snapshot().candidates[10].id;
    let committed = session
        .commit_candidate(session.snapshot().revision, candidate_id)
        .expect("any candidate in the full list should commit");
    assert_eq!(
        committed
            .committed
            .as_ref()
            .map(|result| result.candidate_id),
        Some(candidate_id)
    );
}

#[test]
fn learning_sink_receives_only_successful_commit_events() {
    let sink = Arc::new(RecordingSink::default());
    let engine = dictionary_engine().with_learning_sink(Arc::clone(&sink));
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    type_code(&mut session, "shu");
    assert!(sink.0.lock().expect("sink lock should work").is_empty());
    session
        .handle(session.snapshot().revision, Action::Commit)
        .expect("commit should work");
    let events = sink.0.lock().expect("sink lock should work");
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].profile_id, "pinyin");
    assert_eq!(events[0].code, "shu");
    assert_eq!(events[0].text, "书");
}

#[test]
fn learning_event_uses_key_timestamp_bucket() {
    let sink = Arc::new(RecordingSink::default());
    let engine = dictionary_engine().with_learning_sink(Arc::clone(&sink));
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    for (index, key) in "shu".chars().enumerate() {
        let stroke = KeyStroke {
            unicode: Some(key),
            timestamp_ms: 120_000 + (index as u64 * 10),
            ..KeyStroke::default()
        };
        session
            .handle(session.snapshot().revision, Action::Key(stroke))
            .expect("key should be accepted");
    }
    session
        .handle(session.snapshot().revision, Action::Commit)
        .expect("commit should work");
    let events = sink.0.lock().expect("sink lock should work");
    assert_eq!(events[0].timestamp_bucket, 2);
}

#[test]
fn learning_bonus_reorders_equal_code_candidates() {
    #[derive(Default)]
    struct RankingSink;
    impl LearningSink for RankingSink {
        fn record(&self, _event: LearningEvent) -> bool {
            true
        }

        fn rank_bonus_q16(
            &self,
            _profile_id: &str,
            _code: &str,
            text: &str,
            _timestamp_bucket: i64,
        ) -> i32 {
            if text == "书" {
                4_096
            } else {
                0
            }
        }
    }
    let sink = Arc::new(RankingSink);
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("树", "shu", 20),
        DictionaryEntry::new("书", "shu", 20),
    ]);
    let engine = Engine::with_dictionary(dictionary).with_learning_sink(Arc::clone(&sink));
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    type_code(&mut session, "shu");
    assert_eq!(session.snapshot().candidates[0].text, "书");
}

#[test]
fn sessions_share_dictionary_but_isolate_input_and_revision() {
    let engine = Engine::with_dictionary(MemoryDictionary::new([
        DictionaryEntry::new("树", "shu", 80),
        DictionaryEntry::new("字", "ci", 80),
    ]));
    let mut first = engine.new_session("pinyin").expect("profile should exist");
    let mut second = engine.new_session("pinyin").expect("profile should exist");
    type_code(&mut first, "shu");
    assert_eq!(first.snapshot().preedit, "shu");
    assert_eq!(first.snapshot().revision, 3);
    assert_eq!(second.snapshot().preedit, "");
    assert_eq!(second.snapshot().revision, 0);
    type_code(&mut second, "ci");
    assert_eq!(second.snapshot().preedit, "ci");
    assert_eq!(second.snapshot().candidates[0].text, "字");
    assert_eq!(first.snapshot().preedit, "shu");
}

#[test]
fn exact_segmentation_covers_multiple_dictionary_codes_and_raw_tail() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("词", "ci", 10),
        DictionaryEntry::new("界", "jie", 10),
    ]);
    let engine = Engine::with_dictionary(dictionary);
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    type_code(&mut session, "cijiex");
    assert_eq!(
        session
            .snapshot()
            .segments
            .iter()
            .map(|segment| (segment.code.as_str(), segment.kind))
            .collect::<Vec<_>>(),
        vec![
            ("ci", yivacy_types::SegmentKind::Exact),
            ("jie", yivacy_types::SegmentKind::Exact),
            ("x", yivacy_types::SegmentKind::Raw),
        ]
    );
}

#[test]
fn partial_prefix_candidates_are_displayed_but_commit_keeps_raw_code() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("书", "shu", 10),
        DictionaryEntry::new("数", "shua", 20),
    ]);
    let engine = Engine::with_dictionary(dictionary);
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    type_code(&mut session, "sh");
    assert_eq!(session.snapshot().candidates[0].text, "数");
    assert_eq!(
        session.snapshot().segments[0].kind,
        yivacy_types::SegmentKind::Partial
    );
    let result = session
        .handle(session.snapshot().revision, Action::Commit)
        .expect("partial input should fall back on commit");
    assert_eq!(result.committed.expect("commit result").text, "sh");
    assert_eq!(result.snapshot.status, SnapshotStatus::Idle);
}

#[test]
fn abbreviation_inputs_recall_and_commit_hello() {
    let dictionary = MemoryDictionary::new([DictionaryEntry::new("你好", "nihao", 332_885)]);
    let engine = Engine::with_dictionary(dictionary);
    for input in ["nh", "nhao"] {
        let mut session = engine.new_session("pinyin").expect("profile should exist");
        type_code(&mut session, input);
        assert_eq!(session.snapshot().candidates[0].text, "你好");
        assert_eq!(
            session.snapshot().candidates[0].annotation.as_deref(),
            Some("abbrev")
        );
        let result = session
            .handle(session.snapshot().revision, Action::Commit)
            .expect("abbreviation candidate should commit");
        assert_eq!(result.committed.expect("commit result").text, "你好");
    }
}

#[test]
fn mixed_initial_and_exact_paths_share_one_deduplicated_candidate_list() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("今天吃什么", "jintianchishenme", 500_000),
        DictionaryEntry::new("当年也是", "dangnianyeshi", 300_000),
        DictionaryEntry::new("电脑艺术", "diannaoyishu", 400_000),
        DictionaryEntry::new("精确候选", "nhao", 1_000),
        DictionaryEntry::new("你好", "nihao", 1_000),
    ]);
    let engine = Engine::with_dictionary(dictionary);

    for (input, expected) in [
        ("jtchishenme", vec!["今天吃什么"]),
        ("dnys", vec!["当年也是", "电脑艺术"]),
        ("nhao", vec!["精确候选", "你好"]),
        ("nihao", vec!["你好"]),
    ] {
        let mut session = engine.new_session("pinyin").expect("profile should exist");
        type_code(&mut session, input);
        let candidates = &session.snapshot().candidates;
        for text in expected {
            assert!(
                candidates.iter().any(|candidate| candidate.text == text),
                "{text} should be recalled for {input}"
            );
        }
        assert!(candidates.len() <= 64);
        assert_eq!(
            candidates
                .iter()
                .map(|candidate| candidate.text.as_str())
                .collect::<BTreeSet<_>>()
                .len(),
            candidates.len(),
            "candidate text should be deduplicated for {input}"
        );
        if input == "nhao" {
            assert_eq!(candidates[0].text, "精确候选");
            assert!(candidates
                .iter()
                .any(|candidate| candidate.annotation.as_deref() == Some("abbrev")));
        }
    }
}

#[test]
fn exact_full_code_ranks_above_longer_prefix_continuations() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("我去", "woqu", 10),
        DictionaryEntry::new(
            "我却用它来寻找光明",
            "woqueyongtalaixunzhaoguangming",
            1_000_000,
        ),
        DictionaryEntry::new("我去上班了", "woqushangbanle", 1_000_000),
    ]);
    let engine = Engine::with_dictionary(dictionary);
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    type_code(&mut session, "woqu");

    let candidates = &session.snapshot().candidates;
    assert_eq!(candidates[0].text, "我去");
    assert!(candidates
        .iter()
        .any(|candidate| candidate.text == "我却用它来寻找光明"));
}

#[test]
fn one_letter_input_only_displays_single_character_candidates() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("我", "wo", 10),
        DictionaryEntry::new("我们", "women", 100_000),
        DictionaryEntry::new("哇", "wa", 20),
        DictionaryEntry::new("哇的一声哭出来", "wadeyishengkuchulai", 1_000_000),
    ]);
    let engine = Engine::with_dictionary(dictionary);
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    type_code(&mut session, "w");

    let candidates = &session.snapshot().candidates;
    assert!(!candidates.is_empty());
    assert!(candidates
        .iter()
        .all(|candidate| candidate.text.chars().count() == 1));
}

#[test]
fn runtime_prefers_semantic_sentence_path_with_weak_dictionary_weights() {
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
    let engine = Engine::with_dictionary(dictionary);
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    type_code(&mut session, "jintianshinide");
    assert_eq!(session.snapshot().candidates[0].text, "今天是你的");
}

#[test]
fn runtime_uses_beam_for_complete_multi_entry_input() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("词", "ci", 10),
        DictionaryEntry::new("界", "jie", 20),
    ]);
    let engine = Engine::with_dictionary(dictionary);
    let mut session = engine.new_session("pinyin").expect("profile should exist");
    type_code(&mut session, "cijie");
    assert_eq!(session.snapshot().candidates[0].text, "词界");
    assert_eq!(
        session.snapshot().candidates[0].source,
        CandidateSource::Dictionary
    );
    let result = session
        .handle(session.snapshot().revision, Action::Commit)
        .expect("beam candidate should commit");
    assert_eq!(result.committed.expect("commit event").text, "词界");
}

#[test]
fn attached_octagram_model_reranks_multi_entry_paths() {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_GRAM: AtomicU64 = AtomicU64::new(1);

    struct TemporaryGrammar(PathBuf);

    impl Drop for TemporaryGrammar {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn grammar_for_甲乙() -> Vec<u8> {
        // Octagram encodes these two CJK characters as [b5, 32, 8e, 59].
        // A one-key Darts trie with offset 1 at each node stores a 30.0
        // collocation value for 甲乙.
        let key = [0xb5u8, 0x32, 0x8e, 0x59];
        let mut array = vec![1u32 << 10];
        let mut base = 0u32;
        for (index, byte) in key.iter().copied().enumerate() {
            let transition_base = if index == 0 { base ^ 1 } else { base };
            let target = transition_base ^ u32::from(byte);
            let next_base = target ^ 1;
            let required = usize::try_from(target.max(next_base)).unwrap();
            if array.len() <= required {
                array.resize(required + 1, 0);
            }
            array[target as usize] =
                (1 << 10) | u32::from(byte) | if index + 1 == key.len() { 1 << 8 } else { 0 };
            base = next_base;
        }
        let required = usize::try_from(base).unwrap();
        if array.len() <= required {
            array.resize(required + 1, 0);
        }
        array[required] = 300_000;

        let mut bytes = vec![0u8; 44];
        const FORMAT: &[u8] = b"Rime::Grammar/1.0";
        bytes[..FORMAT.len()].copy_from_slice(FORMAT);
        bytes[36..40].copy_from_slice(&(array.len() as u32).to_le_bytes());
        bytes[40..44].copy_from_slice(&4i32.to_le_bytes());
        for unit in array {
            bytes.extend_from_slice(&unit.to_le_bytes());
        }
        bytes
    }

    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("甲", "a", 100),
        DictionaryEntry::new("乙", "b", 100),
        DictionaryEntry::new("丙", "b", 150),
    ]);
    let mut baseline = Engine::with_dictionary(dictionary.clone())
        .new_session("pinyin")
        .expect("profile should exist");
    type_code(&mut baseline, "ab");
    assert_eq!(baseline.snapshot().candidates[0].text, "甲丙");

    let path = std::env::temp_dir().join(format!(
        "yivacy-runtime-octagram-{}-{}.gram",
        std::process::id(),
        NEXT_GRAM.fetch_add(1, Ordering::Relaxed)
    ));
    let _temporary = TemporaryGrammar(path.clone());
    std::fs::write(&path, grammar_for_甲乙()).expect("grammar fixture should be written");
    let model = Arc::new(
        yivacy_model::OctagramModel::open(&path).expect("grammar fixture should validate"),
    );
    let mut ranked = Engine::with_dictionary(dictionary)
        .with_octagram_model(model)
        .new_session("pinyin")
        .expect("profile should exist");
    type_code(&mut ranked, "ab");

    assert_eq!(ranked.snapshot().candidates[0].text, "甲乙");
    assert_eq!(
        ranked.snapshot().candidates[0].annotation.as_deref(),
        Some("gram")
    );
}
