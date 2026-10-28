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

fn default_composing_key_mapping(
    virtual_key: u16,
    modifiers: u16,
    input_mode: Option<InputMode>,
    trigger: KeyMappingTrigger,
    output: KeyOutput,
) -> KeyMapping {
    let mut mapping = default_key_mapping(virtual_key, modifiers, input_mode, trigger, output);
    mapping.key.when_composing = Some(true);
    mapping
}

pub(crate) fn default_key_mappings() -> Vec<KeyMapping> {
    use CandidateNav::{Move, Page};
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
    let mut mappings = vec![
        default_key_mapping(16, 1, None, Tap, ToggleInputMode),
        default_key_mapping(160, 1, None, Tap, ToggleInputMode),
        default_key_mapping(161, 1, None, Tap, ToggleInputMode),
        default_key_mapping(32, 0, chinese, Down, Commit),
        default_key_mapping(13, 0, chinese, Down, Commit),
        default_key_mapping(13, 1, chinese, Down, Commit),
    ];
    mappings.extend([(33, 1, -1), (34, 1, 1), (33, 0, -1), (34, 0, 1)].map(
        |(virtual_key, modifiers, delta)| {
            default_composing_key_mapping(
                virtual_key,
                modifiers,
                chinese,
                Down,
                Navigate {
                    nav: Page { delta },
                },
            )
        },
    ));
    mappings.extend([(37, -1), (39, 1)].map(|(virtual_key, delta)| {
        default_composing_key_mapping(virtual_key, 0, chinese, Down, MoveCursor { delta })
    }));
    mappings.extend([(38, -1), (40, 1)].map(|(virtual_key, delta)| {
        default_composing_key_mapping(
            virtual_key,
            0,
            chinese,
            Down,
            Navigate {
                nav: Move { delta },
            },
        )
    }));
    for (virtual_key, modifiers, text) in [
        (188, 0, "，"),
        (188, 1, "《"),
        (190, 0, "。"),
        (190, 1, "》"),
        (191, 0, "/"),
        (191, 1, "？"),
        (186, 0, "；"),
        (186, 1, "："),
    ] {
        mappings.push(default_key_mapping(
            virtual_key,
            modifiers,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: text.to_owned(),
            },
        ));
    }
    mappings.extend([separator, single_quote]);
    mappings.push(default_key_mapping(
        222,
        1,
        chinese,
        Down,
        AlternateTextAfterComposition {
            first: "“".to_owned(),
            second: "”".to_owned(),
        },
    ));
    for (virtual_key, modifiers, text) in [
        (49, 1, "！"),
        (57, 1, "（"),
        (48, 1, "）"),
        (219, 0, "【"),
        (219, 1, "『"),
        (221, 0, "】"),
        (221, 1, "』"),
        (220, 0, "、"),
    ] {
        mappings.push(default_key_mapping(
            virtual_key,
            modifiers,
            chinese,
            Down,
            CommitTextAfterComposition {
                text: text.to_owned(),
            },
        ));
    }
    for (virtual_key, output) in [(8, Backspace), (46, Delete), (27, Cancel)] {
        for modifiers in [0, 1] {
            let mut mapping =
                default_key_mapping(virtual_key, modifiers, chinese, Down, output.clone());
            mapping.key.when_composing = Some(true);
            mappings.push(mapping);
        }
    }
    for ordinal in 1..=9 {
        let mut mapping = default_key_mapping(
            0x30 + u16::from(ordinal),
            0,
            chinese,
            Down,
            SelectCandidateAt { ordinal },
        );
        mapping.key.when_composing = Some(true);
        mappings.push(mapping);
    }
    for virtual_key in [0x30, 0x60, 0x68, 0x69] {
        let mut mapping = default_key_mapping(virtual_key, 0, chinese, Down, Consume);
        mapping.key.when_composing = Some(true);
        mappings.push(mapping);
    }
    for letter in b'a'..=b'z' {
        for (modifiers, unicode, when_composing) in [
            (0, Some(char::from(letter)), Some(false)),
            (0, None, Some(true)),
            (1, None, Some(true)),
        ] {
            let mut mapping = default_key_mapping(
                u16::from(letter.to_ascii_uppercase()),
                modifiers,
                chinese,
                Down,
                InsertCode {
                    text: char::from(letter).to_string(),
                },
            );
            mapping.key.unicode = unicode;
            mapping.key.when_composing = when_composing;
            mappings.push(mapping);
        }
    }
    for virtual_key in std::iter::once(0x20)
        .chain(0x30..=0x39)
        .chain(0x60..=0x6f)
        .chain(0xba..=0xc0)
        .chain(0xdb..=0xde)
        .chain(std::iter::once(0xe2))
    {
        for modifiers in [0, 1] {
            if mappings.iter().any(|mapping| {
                mapping.key.virtual_key == virtual_key
                    && mapping.key.modifiers.0 == modifiers
                    && mapping.key.when_composing != Some(false)
            }) {
                continue;
            }
            let mut mapping =
                default_key_mapping(virtual_key, modifiers, chinese, Down, PassThrough);
            mapping.key.when_composing = Some(true);
            mappings.push(mapping);
        }
    }
    mappings
}
