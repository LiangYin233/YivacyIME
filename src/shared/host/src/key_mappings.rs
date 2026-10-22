//! Default physical-key mappings for a new runtime configuration.

use yivacy_ipc::engine::{
    InputMode, KeyMapping, KeyMappingTrigger, KeyModifiers, KeyOutput, KeyPattern,
};
use yivacy_ipc::CandidateNav;

pub(crate) fn default_key_mapping(
    virtual_key: u16,
    modifiers: u16,
    input_mode: Option<InputMode>,
    trigger: KeyMappingTrigger,
    output: KeyOutput,
) -> KeyMapping {
    KeyMapping {
        key: KeyPattern {
            virtual_key,
            scan_code: None,
            extended: None,
            unicode: None,
            modifiers: KeyModifiers(modifiers),
            input_mode,
            when_composing: None,
        },
        trigger,
        output,
    }
}

pub(crate) fn default_key_mappings() -> Vec<KeyMapping> {
    use CandidateNav::Move;
    use KeyMappingTrigger::{Down, Tap};
    use KeyOutput::*;

    let chinese = Some(InputMode::Chinese);
    let mut separator = default_key_mapping(
        222,
        0,
        chinese,
        Down,
        InsertCode {
            text: "'".to_owned(),
        },
    );
    separator.key.unicode = Some('\'');
    separator.key.when_composing = Some(true);
    let mut single_quote = default_key_mapping(
        222,
        0,
        chinese,
        Down,
        AlternateTextAfterComposition {
            first: "‘".to_owned(),
            second: "’".to_owned(),
        },
    );
    single_quote.key.when_composing = Some(false);
    vec![
        default_key_mapping(16, 1, None, Tap, ToggleInputMode),
        default_key_mapping(160, 1, None, Tap, ToggleInputMode),
        default_key_mapping(161, 1, None, Tap, ToggleInputMode),
        default_key_mapping(32, 0, chinese, Down, Commit),
        default_key_mapping(13, 0, chinese, Down, Commit),
        default_key_mapping(13, 1, chinese, Down, Commit),
        default_key_mapping(37, 0, chinese, Down, MoveCursor { delta: -1 }),
        default_key_mapping(39, 0, chinese, Down, MoveCursor { delta: 1 }),
        default_key_mapping(
            38,
            0,
            chinese,
            Down,
            Navigate {
                nav: Move { delta: -1 },
            },
        ),
        default_key_mapping(
            40,
            0,
            chinese,
            Down,
            Navigate {
                nav: Move { delta: 1 },
            },
        ),
        default_key_mapping(
            188,
            0,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "，".to_owned(),
            },
        ),
        default_key_mapping(
            188,
            1,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "《".to_owned(),
            },
        ),
        default_key_mapping(
            190,
            0,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "。".to_owned(),
            },
        ),
        default_key_mapping(
            190,
            1,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "》".to_owned(),
            },
        ),
        default_key_mapping(
            191,
            0,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "/".to_owned(),
            },
        ),
        default_key_mapping(
            191,
            1,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "？".to_owned(),
            },
        ),
        default_key_mapping(
            186,
            0,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "；".to_owned(),
            },
        ),
        default_key_mapping(
            186,
            1,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "：".to_owned(),
            },
        ),
        separator,
        single_quote,
        default_key_mapping(
            222,
            1,
            chinese,
            Down,
            AlternateTextAfterComposition {
                first: "“".to_owned(),
                second: "”".to_owned(),
            },
        ),
        default_key_mapping(
            49,
            1,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "！".to_owned(),
            },
        ),
        default_key_mapping(
            57,
            1,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "（".to_owned(),
            },
        ),
        default_key_mapping(
            48,
            1,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "）".to_owned(),
            },
        ),
        default_key_mapping(
            219,
            0,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "【".to_owned(),
            },
        ),
        default_key_mapping(
            219,
            1,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "『".to_owned(),
            },
        ),
        default_key_mapping(
            221,
            0,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "】".to_owned(),
            },
        ),
        default_key_mapping(
            221,
            1,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "』".to_owned(),
            },
        ),
        default_key_mapping(
            220,
            0,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: "、".to_owned(),
            },
        ),
    ]
}
