use super::{
    ascii_from_virtual_key, candidate_snapshot, connection_changed, ended_view,
    letter_from_virtual_key, literal_commit_view, route_for_key, route_for_mode, virtual_key,
    CompositionState, InputMode, KeyRoute, TsfAction, TsfKeyEvent,
};
use yivacy_ipc::engine::{KeyModifiers, KeyStrokeView, SessionView};
use yivacy_ipc::{CandidateItem, CandidateNav, ScreenRect};

const IDLE: CompositionState = CompositionState {
    composing: false,
    page_ordinals: 0,
    selected_ordinal: 0,
};

fn composing(page_ordinals: u16) -> CompositionState {
    CompositionState {
        composing: true,
        page_ordinals,
        selected_ordinal: 0,
    }
}

fn highlighted(page_ordinals: u16, selected_ordinal: u16) -> CompositionState {
    CompositionState {
        composing: true,
        page_ordinals,
        selected_ordinal,
    }
}

fn key(code: u16) -> TsfKeyEvent {
    TsfKeyEvent {
        virtual_key: code,
        ..TsfKeyEvent::default()
    }
}

fn shifted(code: u16) -> TsfKeyEvent {
    TsfKeyEvent {
        virtual_key: code,
        modifiers: KeyModifiers(KeyModifiers::SHIFT),
        ..TsfKeyEvent::default()
    }
}

fn caps_locked(character: char) -> TsfKeyEvent {
    TsfKeyEvent {
        unicode: Some(character),
        caps_lock: true,
        ..TsfKeyEvent::default()
    }
}

/// CapsLock on and Shift held, which types a lowercase letter.
fn caps_locked_shifted(character: char) -> TsfKeyEvent {
    TsfKeyEvent {
        unicode: Some(character),
        modifiers: KeyModifiers(KeyModifiers::SHIFT),
        caps_lock: true,
        ..TsfKeyEvent::default()
    }
}

fn view(composing: bool, candidates: Vec<CandidateItem>) -> SessionView {
    SessionView {
        revision: 7,
        composing,
        preedit_utf16: if composing {
            "shu".encode_utf16().collect()
        } else {
            Vec::new()
        },
        cursor_utf16: if composing { 3 } else { 0 },
        commit_utf16: None,
        end_composition: !composing,
        candidates,
    }
}

fn candidate(id: u32, ordinal: u16, text: &str) -> CandidateItem {
    CandidateItem {
        id,
        ordinal,
        text: text.to_owned(),
        annotation: None,
    }
}

#[test]
fn host_shortcuts_and_control_keys_are_never_claimed() {
    for state in [IDLE, composing(9)] {
        assert_eq!(
            route_for_key(TsfKeyEvent::text('s'), state),
            KeyRoute::Action(TsfAction::Key(KeyStrokeView::text('s')))
        );
        for modifier in [
            KeyModifiers::CONTROL,
            KeyModifiers::ALT,
            KeyModifiers::SUPER,
        ] {
            assert_eq!(
                route_for_key(
                    TsfKeyEvent {
                        unicode: Some('a'),
                        modifiers: KeyModifiers(modifier),
                        ..TsfKeyEvent::default()
                    },
                    state
                ),
                KeyRoute::PassThrough
            );
        }
        // An unassigned function key types no text at all.
        assert_eq!(route_for_key(key(0x70), state), KeyRoute::PassThrough);
    }
}

#[test]
fn input_mode_switch_controls_key_consumption() {
    assert!(matches!(
        route_for_mode(InputMode::Chinese, TsfKeyEvent::text('a'), IDLE),
        KeyRoute::Action(TsfAction::Key(_))
    ));
    assert_eq!(
        route_for_mode(InputMode::English, TsfKeyEvent::text('a'), IDLE),
        KeyRoute::PassThrough
    );
    assert_eq!(
        route_for_mode(
            InputMode::English,
            key(virtual_key::BACKSPACE),
            composing(9)
        ),
        KeyRoute::PassThrough
    );
    assert_eq!(
        route_for_mode(InputMode::Chinese, key(virtual_key::SHIFT), composing(9)),
        KeyRoute::ToggleMode
    );
    assert_eq!(
        route_for_mode(InputMode::English, key(virtual_key::SHIFT), IDLE),
        KeyRoute::ToggleMode
    );
}

#[test]
fn editing_keys_are_claimed_only_while_composing() {
    for (code, action) in [
        (virtual_key::BACKSPACE, TsfAction::Backspace),
        (virtual_key::DELETE, TsfAction::Delete),
        (virtual_key::ESCAPE, TsfAction::Cancel),
    ] {
        assert_eq!(route_for_key(key(code), IDLE), KeyRoute::PassThrough);
        assert_eq!(
            route_for_key(key(code), composing(9)),
            KeyRoute::Action(action)
        );
    }
    // Enter and the navigation keys depend on the page the window reports, so
    // they are covered separately.
    assert_eq!(
        route_for_key(key(virtual_key::ENTER), IDLE),
        KeyRoute::PassThrough
    );
    assert_eq!(
        route_for_key(key(virtual_key::ENTER), composing(9)),
        KeyRoute::Action(TsfAction::CommitCandidate { ordinal: 1 })
    );
}

#[test]
fn page_keys_and_arrows_forward_navigation_to_the_window() {
    for (code, nav) in [
        (virtual_key::PAGE_UP, CandidateNav::Page { delta: -1 }),
        (virtual_key::PAGE_DOWN, CandidateNav::Page { delta: 1 }),
        (virtual_key::LEFT, CandidateNav::Move { delta: -1 }),
        (virtual_key::UP, CandidateNav::Move { delta: -1 }),
        (virtual_key::RIGHT, CandidateNav::Move { delta: 1 }),
        (virtual_key::DOWN, CandidateNav::Move { delta: 1 }),
    ] {
        // Without a live page the key keeps its host meaning.
        assert_eq!(route_for_key(key(code), IDLE), KeyRoute::PassThrough);
        assert_eq!(
            route_for_key(key(code), composing(0)),
            KeyRoute::PassThrough
        );
        assert_eq!(
            route_for_key(key(code), composing(9)),
            KeyRoute::Action(TsfAction::Navigate { nav })
        );
    }
}

#[test]
fn number_keys_put_the_candidate_they_number_on_screen() {
    assert_eq!(
        route_for_key(key(b'3' as u16), composing(9)),
        KeyRoute::Action(TsfAction::CommitCandidate { ordinal: 3 })
    );
    // A digit the page does not number cannot pick a candidate.
    assert_eq!(
        route_for_key(key(b'3' as u16), composing(2)),
        KeyRoute::EndComposition
    );
    // Without a composition a digit belongs to the host.
    assert_eq!(route_for_key(key(b'3' as u16), IDLE), KeyRoute::PassThrough);
    // Shift turns the digit into a symbol, which ends the composition.
    assert_eq!(
        route_for_key(shifted(b'3' as u16), composing(9)),
        KeyRoute::EndComposition
    );
}

#[test]
fn enter_commits_the_row_the_window_reports_highlighted() {
    assert_eq!(
        route_for_key(key(virtual_key::ENTER), highlighted(9, 4)),
        KeyRoute::Action(TsfAction::CommitCandidate { ordinal: 4 })
    );
    // With no highlight the first row is the implicit commit target.
    assert_eq!(
        route_for_key(key(virtual_key::ENTER), composing(9)),
        KeyRoute::Action(TsfAction::CommitCandidate { ordinal: 1 })
    );
    // Without a page there is nothing to resolve, so the engine picks.
    assert_eq!(
        route_for_key(key(virtual_key::ENTER), composing(0)),
        KeyRoute::Action(TsfAction::Commit)
    );
}

#[test]
fn shift_ends_the_composition() {
    for code in [
        virtual_key::SHIFT,
        virtual_key::LEFT_SHIFT,
        virtual_key::RIGHT_SHIFT,
    ] {
        assert_eq!(
            route_for_key(key(code), composing(9)),
            KeyRoute::EndComposition
        );
        assert_eq!(route_for_key(key(code), IDLE), KeyRoute::PassThrough);
    }
}

#[test]
fn text_keys_outside_the_code_alphabet_end_the_composition() {
    // `0`, an OEM punctuation key, an apostrophe, and the space bar all type
    // text the pinyin code alphabet does not contain.
    for event in [
        key(b'0' as u16),
        key(0xbb),
        key(0xde),
        key(0x20),
        TsfKeyEvent::text('😀'),
    ] {
        assert_eq!(
            route_for_key(event, composing(9)),
            KeyRoute::EndComposition,
            "{event:?} must end the composition"
        );
        assert_eq!(
            route_for_key(event, IDLE),
            KeyRoute::PassThrough,
            "{event:?} belongs to the host while nothing is composing"
        );
    }
}

#[test]
fn a_letter_only_starts_a_composition_when_the_code_alphabet_takes_it() {
    assert_eq!(
        route_for_key(TsfKeyEvent::text('a'), IDLE),
        KeyRoute::Action(TsfAction::Key(KeyStrokeView::text('a')))
    );
    // CapsLock on, or Shift held, types English text: the host gets the
    // letter and no composition starts. CapsLock decides on its own, so a
    // shifted letter under CapsLock is host text as well.
    for event in [
        TsfKeyEvent::text('A'),
        caps_locked('A'),
        caps_locked('a'),
        caps_locked_shifted('a'),
    ] {
        assert_eq!(
            route_for_key(event, IDLE),
            KeyRoute::PassThrough,
            "{event:?}"
        );
    }
}

#[test]
fn a_literal_commit_inserts_the_pending_preedit_verbatim() {
    let preedit: Vec<u16> = "shu".encode_utf16().collect();
    let view = literal_commit_view(preedit.clone(), 3);
    assert!(view.validate().is_ok());
    assert_eq!(view.commit_utf16, Some(preedit.clone()));
    assert_eq!(view.preedit_utf16, preedit);
    assert!(view.end_composition);
    assert!(!view.composing);
    assert_eq!(view.cursor_utf16, 3);
    // The document write is the same pre-edit, so ending a composition never
    // loses what the user typed, and the surface hides with it.
    let snapshot = candidate_snapshot(&view, "ctx-1", ScreenRect::default())
        .expect("a literal commit publishes");
    assert!(!snapshot.visible);

    // A cursor past the pre-edit cannot produce an invalid update.
    let clamped = literal_commit_view("shu".encode_utf16().collect(), 99);
    assert_eq!(clamped.cursor_utf16, 3);
    assert!(clamped.validate().is_ok());
}

#[test]
fn caps_mode_never_pushes_a_live_composition_on_screen() {
    // A letter in caps mode keeps feeding the open code buffer instead of
    // ending the composition.
    for event in [caps_locked('A'), caps_locked('a')] {
        assert_eq!(
            route_for_key(event, composing(9)),
            KeyRoute::Action(TsfAction::Key(KeyStrokeView::text('a'))),
            "{event:?}"
        );
    }
    // CapsLock itself types no text, so the composition stays untouched.
    assert_eq!(
        route_for_key(key(0x14), composing(9)),
        KeyRoute::PassThrough
    );
}

#[test]
fn letter_case_follows_the_uppercase_state() {
    assert_eq!(letter_from_virtual_key(0x41, false, false), Some('a'));
    assert_eq!(letter_from_virtual_key(0x41, true, false), Some('A'));
    assert_eq!(letter_from_virtual_key(0x41, false, true), Some('A'));
    assert_eq!(letter_from_virtual_key(0x41, true, true), Some('a'));
    assert_eq!(letter_from_virtual_key(b'1' as u16, true, true), None);
    assert_eq!(ascii_from_virtual_key(0x41), Some('a'));
    assert_eq!(ascii_from_virtual_key(b'7' as u16), Some('7'));
    assert_eq!(ascii_from_virtual_key(0xbb), None);
}

#[test]
fn keys_that_type_no_text_stay_outside_the_composition() {
    // Tab, Home, End, Insert, and function keys keep their host meaning.
    for code in [0x09, 0x23, 0x24, 0x2d, 0x70] {
        assert_eq!(
            route_for_key(key(code), composing(9)),
            KeyRoute::PassThrough
        );
    }
}

#[test]
fn an_ended_view_hides_the_candidate_surface() {
    let view = ended_view(4);
    assert!(view.validate().is_ok());
    let snapshot = candidate_snapshot(&view, "ctx-1", ScreenRect::default())
        .expect("an ended view publishes");
    assert!(!snapshot.visible);
    assert!(snapshot.candidates.is_empty());
    assert_eq!(snapshot.revision, 4);
}

#[test]
fn candidate_snapshot_preserves_revision_ids_anchor_and_visibility() {
    let snapshot = candidate_snapshot(
        &view(true, vec![candidate(4, 1, "书"), candidate(5, 2, "数")]),
        "ctx-1",
        ScreenRect {
            left: 10,
            top: 20,
            right: 30,
            bottom: 40,
        },
    )
    .expect("candidate snapshot should validate");
    assert_eq!(snapshot.revision, 7);
    assert!(snapshot.visible);
    assert_eq!(snapshot.candidates[0].id, 4);
    assert_eq!(snapshot.anchor.bottom, 40);

    let empty_page =
        candidate_snapshot(&view(true, Vec::new()), "ctx-1", ScreenRect::default())
            .expect("empty page should validate");
    assert!(empty_page.visible, "an empty page still shows the surface");
    assert!(empty_page.candidates.is_empty());

    let ended = candidate_snapshot(&view(false, Vec::new()), "ctx-1", ScreenRect::default())
        .expect("ended composition should validate");
    assert!(!ended.visible);
}

#[test]
fn candidate_snapshot_rejects_an_invalid_context_id() {
    assert!(
        candidate_snapshot(&view(true, Vec::new()), "ctx 1", ScreenRect::default()).is_err()
    );
}

#[test]
fn cached_state_is_only_valid_for_the_same_live_connection() {
    assert!(!connection_changed(3, 3, true));
    assert!(connection_changed(3, 3, false));
    assert!(connection_changed(3, 4, true));
    assert!(connection_changed(0, 1, true));
}
