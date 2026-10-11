use super::*;

fn snapshot(revision: u64) -> CandidateSnapshot {
    CandidateSnapshot {
        protocol_version: CANDIDATE_PROTOCOL_VERSION,
        context_id: "ctx-1".to_owned(),
        revision,
        visible: true,
        anchor: ScreenRect {
            left: 10,
            top: 20,
            right: 30,
            bottom: 40,
        },
        candidates: vec![CandidateItem {
            id: 42,
            ordinal: 1,
            text: "书".to_owned(),
            annotation: Some("user".to_owned()),
        }],
    }
}

#[test]
fn candidate_snapshot_and_action_round_trip_with_revision() {
    let snapshot = snapshot(7);
    let encoded = encode_candidate_snapshot(&snapshot).expect("snapshot should encode");
    assert_eq!(decode_candidate_snapshot(&encoded).unwrap(), snapshot);
    let action = CandidateAction::Select {
        context_id: "ctx-1".to_owned(),
        revision: 7,
        candidate_id: 42,
    };
    let encoded = encode_candidate_action(&action).expect("action should encode");
    assert_eq!(decode_candidate_action(&encoded).unwrap(), action);
}

#[test]
fn candidate_protocol_rejects_bad_ordinals_and_zero_revisions() {
    let action = CandidateAction::Cancel {
        context_id: "ctx-1".to_owned(),
        revision: 0,
    };
    assert_eq!(
        action.validate(),
        Err(ProtocolErrorCode::InvalidCandidateAction)
    );
    let mut bad = snapshot(1);
    bad.candidates[0].ordinal = 2;
    assert_eq!(
        bad.validate(),
        Err(ProtocolErrorCode::InvalidCandidateSnapshot)
    );
}

#[test]
fn context_ids_reject_path_and_punctuation_bytes() {
    assert!(validate_context_id("ctx-01ab_CD-2"));
    assert!(!validate_context_id(""));
    assert!(!validate_context_id("ctx/1"));
    assert!(!validate_context_id("ctx.1"));
    assert!(!validate_context_id(&"c".repeat(MAX_CONTEXT_ID_BYTES + 1)));
}

#[test]
fn candidate_page_rejects_control_text_and_oversized_annotation() {
    let mut candidates = vec![CandidateItem {
        id: 1,
        ordinal: 1,
        text: "书".to_owned(),
        annotation: None,
    }];
    assert_eq!(validate_candidates(&candidates), Ok(()));
    candidates[0].text = "a\u{7}".to_owned();
    assert_eq!(
        validate_candidates(&candidates),
        Err(ProtocolErrorCode::InvalidCandidateSnapshot)
    );
    candidates[0].text = "书".to_owned();
    candidates[0].annotation = Some("x".repeat(MAX_CANDIDATE_TEXT_BYTES + 1));
    assert_eq!(
        validate_candidates(&candidates),
        Err(ProtocolErrorCode::InvalidCandidateSnapshot)
    );
}

#[test]
fn viewport_requires_a_numbered_page_and_a_visible_selection() {
    let good = CandidateViewport {
        context_id: "ctx-1".to_owned(),
        revision: 3,
        page_index: 0,
        page_count: 1,
        visible_ids: vec![4, 5],
        selected_id: Some(5),
    };
    assert_eq!(good.validate(), Ok(()));

    let mut empty_page = good.clone();
    empty_page.visible_ids.clear();
    assert_eq!(
        empty_page.validate(),
        Err(ProtocolErrorCode::InvalidCandidateViewport)
    );

    let mut hidden_selection = good.clone();
    hidden_selection.selected_id = Some(9);
    assert_eq!(
        hidden_selection.validate(),
        Err(ProtocolErrorCode::InvalidCandidateViewport)
    );

    let mut page_out_of_range = good;
    page_out_of_range.page_count = 1;
    page_out_of_range.page_index = 2;
    assert_eq!(
        page_out_of_range.validate(),
        Err(ProtocolErrorCode::InvalidCandidateViewport)
    );
}

#[test]
fn messages_round_trip_through_length_prefixed_frames() {
    let messages = [
        CandidateMessage::Snapshot {
            snapshot: snapshot(2),
        },
        CandidateMessage::Intent {
            intent: CandidateIntent::new(
                "ctx-1".to_owned(),
                2,
                CandidateNav::Move { delta: 1 },
            ),
        },
        CandidateMessage::SettingsOpen,
        CandidateMessage::Action {
            action: CandidateAction::Cancel {
                context_id: "ctx-1".to_owned(),
                revision: 2,
            },
        },
        CandidateMessage::Viewport {
            viewport: CandidateViewport {
                context_id: "ctx-1".to_owned(),
                revision: 2,
                page_index: 0,
                page_count: 1,
                visible_ids: vec![42],
                selected_id: None,
            },
        },
    ];
    let mut buffer = Vec::new();
    for message in &messages {
        write_candidate_frame(&mut buffer, message).expect("frame writes");
    }
    let mut reader = std::io::Cursor::new(buffer);
    for message in &messages {
        assert_eq!(
            read_candidate_frame(&mut reader).unwrap().as_ref(),
            Some(message)
        );
    }
    assert_eq!(read_candidate_frame(&mut reader).unwrap(), None);
}

#[test]
fn an_intent_without_movement_is_rejected() {
    let message = CandidateMessage::Intent {
        intent: CandidateIntent::new("ctx-1".to_owned(), 2, CandidateNav::Move { delta: 0 }),
    };
    assert_eq!(
        message.validate(),
        Err(ProtocolErrorCode::InvalidCandidateMessage)
    );
}
