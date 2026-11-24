//! Default physical-key mappings, validation, and display labels for runtime configuration.

use yivacy_rules::key_codes::*;
use yivacy_rules::{
    CandidateNav, InputMode, KeyMapping, KeyMappingTrigger, KeyModifiers, KeyOutput, KeyPattern,
};

/// Maximum encoded key mappings carried in a runtime configuration.
pub const MAX_KEY_MAPPINGS_JSON_BYTES: usize = 32 * 1024;

/// Display labels for named virtual keys shared by settings and key-mapping views.
pub const VIRTUAL_KEY_LABELS: &[(u16, &str)] = &[
    (VK_BACK, "Backspace"),
    (VK_TAB, "Tab"),
    (VK_RETURN, "Enter"),
    (VK_SHIFT, "Shift"),
    (VK_CONTROL, "Ctrl"),
    (VK_MENU, "Alt"),
    (VK_CAPITAL, "Caps Lock"),
    (VK_ESCAPE, "Esc"),
    (VK_SPACE, "Space"),
    (VK_PRIOR, "Page Up"),
    (VK_NEXT, "Page Down"),
    (VK_END, "End"),
    (VK_HOME, "Home"),
    (VK_LEFT, "←"),
    (VK_UP, "↑"),
    (VK_RIGHT, "→"),
    (VK_DOWN, "↓"),
    (VK_SNAPSHOT, "Print Screen"),
    (VK_INSERT, "Insert"),
    (VK_DELETE, "Delete"),
    (VK_LWIN, "Win"),
    (VK_RWIN, "Win"),
    (VK_LSHIFT, "左 Shift"),
    (VK_RSHIFT, "右 Shift"),
    (VK_LCONTROL, "左 Ctrl"),
    (VK_RCONTROL, "右 Ctrl"),
    (VK_LMENU, "左 Alt"),
    (VK_RMENU, "右 Alt"),
    (VK_OEM_1, ";"),
    (VK_OEM_PLUS, "="),
    (VK_OEM_COMMA, ","),
    (VK_OEM_MINUS, "-"),
    (VK_OEM_PERIOD, "."),
    (VK_OEM_2, "/"),
    (VK_OEM_3, "`"),
    (VK_OEM_4, "["),
    (VK_OEM_5, "\\"),
    (VK_OEM_6, "]"),
    (VK_OEM_7, "'"),
];

/// Display order and labels for key modifier bits.
pub const KEY_MODIFIER_LABELS: &[(u16, &str)] = &[
    (KeyModifiers::CONTROL, "Ctrl"),
    (KeyModifiers::ALT, "Alt"),
    (KeyModifiers::SHIFT, "Shift"),
    (KeyModifiers::SUPER, "Win"),
];

/// Formats one non-zero virtual-key code using the shared display table.
pub fn virtual_key_label(virtual_key: u16) -> std::borrow::Cow<'static, str> {
    if matches!(virtual_key, VK_0..=VK_9 | VK_A..=VK_Z) {
        return std::borrow::Cow::Owned((virtual_key as u8 as char).to_string());
    }
    if matches!(virtual_key, VK_F1..=VK_F24) {
        return std::borrow::Cow::Owned(format!("F{}", virtual_key - VK_F1 + 1));
    }
    if let Some((_, label)) = VIRTUAL_KEY_LABELS
        .iter()
        .find(|(code, _)| *code == virtual_key)
    {
        return std::borrow::Cow::Borrowed(label);
    }
    std::borrow::Cow::Owned(format!("VK {:02X}", virtual_key))
}

/// Validates bounded key mappings and rejects patterns that can overlap.
pub fn validate_key_mappings(mappings: &[KeyMapping]) -> bool {
    if mappings.len() > 256
        || serde_json::to_vec(mappings)
            .map_or(true, |bytes| bytes.len() > MAX_KEY_MAPPINGS_JSON_BYTES)
    {
        return false;
    }
    for (index, mapping) in mappings.iter().enumerate() {
        let key = mapping.key;
        if key.virtual_key == 0
            || key.virtual_key > 0xff
            || key.scan_code.is_some_and(|scan| scan > 0xff)
            || !key.modifiers.is_valid()
            || mappings[..index].iter().any(|prior| {
                key_patterns_overlap(&prior.key, &key)
                    && !identical_modifier_alias_mappings(prior, mapping)
            })
        {
            return false;
        }
        match &mapping.output {
            KeyOutput::InsertCode { text }
            | KeyOutput::CommitText { text }
            | KeyOutput::CommitTextAfterComposition { text }
            | KeyOutput::EnterExtensionOrCommitText { text } => {
                if !valid_mapped_text(text) {
                    return false;
                }
            }
            KeyOutput::AlternateTextAfterComposition { first, second } => {
                if !valid_mapped_text(first) || !valid_mapped_text(second) {
                    return false;
                }
            }
            KeyOutput::MoveCursor { delta: 0 } => return false,
            KeyOutput::SelectCandidateAt { ordinal: 0 } => return false,
            KeyOutput::Navigate {
                nav: CandidateNav::Move { delta: 0 } | CandidateNav::Page { delta: 0 },
            } => return false,
            _ => {}
        }
    }
    true
}

fn valid_mapped_text(text: &str) -> bool {
    !text.is_empty() && text.chars().count() <= 256 && !text.chars().any(char::is_control)
}

fn key_patterns_overlap(left: &KeyPattern, right: &KeyPattern) -> bool {
    let modifier_overlap = [
        (VK_SHIFT, SC_LSHIFT, false),
        (VK_SHIFT, SC_RSHIFT, false),
        (VK_CONTROL, SC_CONTROL, false),
        (VK_CONTROL, SC_CONTROL, true),
        (VK_MENU, SC_ALT, false),
        (VK_MENU, SC_ALT, true),
    ]
    .into_iter()
    .any(|(virtual_key, scan_code, extended)| {
        yivacy_rules::virtual_key_matches(left.virtual_key, virtual_key, scan_code, extended)
            && yivacy_rules::virtual_key_matches(
                right.virtual_key,
                virtual_key,
                scan_code,
                extended,
            )
            && left.scan_code.is_none_or(|value| value == scan_code)
            && right.scan_code.is_none_or(|value| value == scan_code)
            && left.extended.is_none_or(|value| value == extended)
            && right.extended.is_none_or(|value| value == extended)
    });

    (left.virtual_key == right.virtual_key || modifier_overlap)
        && left.modifiers == right.modifiers
        && left
            .scan_code
            .zip(right.scan_code)
            .is_none_or(|(a, b)| a == b)
        && left
            .extended
            .zip(right.extended)
            .is_none_or(|(a, b)| a == b)
        && left.unicode.zip(right.unicode).is_none_or(|(a, b)| a == b)
        && left
            .when_composing
            .zip(right.when_composing)
            .is_none_or(|(a, b)| a == b)
        && left
            .input_mode
            .zip(right.input_mode)
            .is_none_or(|(a, b)| a == b)
}

fn identical_modifier_alias_mappings(left: &KeyMapping, right: &KeyMapping) -> bool {
    let mut left_key = left.key;
    left_key.virtual_key = right.key.virtual_key;
    left.key.virtual_key != right.key.virtual_key
        && left_key == right.key
        && left.trigger == right.trigger
        && left.output == right.output
}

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

/// Builds the three default Shift input-mode toggle mappings (`VK_SHIFT`, `VK_LSHIFT`, `VK_RSHIFT`).
pub fn default_toggle_mappings() -> [KeyMapping; 3] {
    [VK_SHIFT, VK_LSHIFT, VK_RSHIFT].map(|virtual_key| {
        default_key_mapping(
            virtual_key,
            KeyModifiers::SHIFT,
            None,
            KeyMappingTrigger::Tap,
            KeyOutput::ToggleInputMode,
        )
    })
}

/// Builds a composing Chinese-mode page navigation mapping for a virtual key and modifier mask.
pub fn page_navigation_mapping(virtual_key: u16, modifiers: u16, delta: i8) -> KeyMapping {
    default_composing_key_mapping(
        virtual_key,
        modifiers,
        Some(InputMode::Chinese),
        KeyMappingTrigger::Down,
        KeyOutput::Navigate {
            nav: CandidateNav::Page { delta },
        },
    )
}

/// Builds the four default `PageUp` / `PageDown` paging mappings.
pub fn default_paging_mappings() -> [KeyMapping; 4] {
    [
        (VK_PRIOR, KeyModifiers::SHIFT, -1),
        (VK_NEXT, KeyModifiers::SHIFT, 1),
        (VK_PRIOR, 0, -1),
        (VK_NEXT, 0, 1),
    ]
    .map(|(virtual_key, modifiers, delta)| page_navigation_mapping(virtual_key, modifiers, delta))
}

pub(crate) fn default_key_mappings() -> Vec<KeyMapping> {
    use CandidateNav::Move;
    use KeyMappingTrigger::Down;
    use KeyOutput::*;

    let chinese = Some(InputMode::Chinese);
    let mut separator = default_key_mapping(
        VK_OEM_7,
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
        VK_OEM_7,
        0,
        chinese,
        Down,
        AlternateTextAfterComposition {
            first: "‘".to_owned(),
            second: "’".to_owned(),
        },
    );
    single_quote.key.when_composing = Some(false);
    let mut mappings = Vec::from(default_toggle_mappings());
    mappings.extend([
        default_key_mapping(VK_SPACE, 0, chinese, Down, Commit),
        default_key_mapping(VK_RETURN, 0, chinese, Down, Commit),
        default_key_mapping(VK_RETURN, KeyModifiers::SHIFT, chinese, Down, Commit),
    ]);
    mappings.extend(default_paging_mappings());
    mappings.extend([
        page_navigation_mapping(VK_OEM_MINUS, 0, -1),
        page_navigation_mapping(VK_OEM_PLUS, 0, 1),
    ]);
    mappings.extend([(VK_LEFT, -1), (VK_RIGHT, 1)].map(|(virtual_key, delta)| {
        default_composing_key_mapping(virtual_key, 0, chinese, Down, MoveCursor { delta })
    }));
    mappings.extend([(VK_UP, -1), (VK_DOWN, 1)].map(|(virtual_key, delta)| {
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
        (VK_OEM_COMMA, 0, "，"),
        (VK_OEM_COMMA, KeyModifiers::SHIFT, "《"),
        (VK_OEM_PERIOD, 0, "。"),
        (VK_OEM_PERIOD, KeyModifiers::SHIFT, "》"),
        (VK_OEM_2, 0, "/"),
        (VK_OEM_2, KeyModifiers::SHIFT, "？"),
        (VK_OEM_1, 0, "；"),
        (VK_OEM_1, KeyModifiers::SHIFT, "："),
        (VK_OEM_MINUS, KeyModifiers::SHIFT, "——"),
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
        VK_OEM_7,
        KeyModifiers::SHIFT,
        chinese,
        Down,
        AlternateTextAfterComposition {
            first: "“".to_owned(),
            second: "”".to_owned(),
        },
    ));
    for (virtual_key, modifiers, text) in [
        (VK_1, KeyModifiers::SHIFT, "！"),
        (VK_4, KeyModifiers::SHIFT, "￥"),
        (VK_6, KeyModifiers::SHIFT, "……"),
        (VK_9, KeyModifiers::SHIFT, "（"),
        (VK_0, KeyModifiers::SHIFT, "）"),
        (VK_OEM_4, 0, "【"),
        (VK_OEM_4, KeyModifiers::SHIFT, "「"),
        (VK_OEM_6, 0, "】"),
        (VK_OEM_6, KeyModifiers::SHIFT, "」"),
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
    mappings.push(default_key_mapping(
        VK_OEM_5,
        0,
        chinese,
        Down,
        EnterExtensionOrCommitText {
            text: "、".to_owned(),
        },
    ));
    for (virtual_key, output) in [
        (VK_BACK, Backspace),
        (VK_DELETE, Delete),
        (VK_ESCAPE, Cancel),
    ] {
        for modifiers in [0, KeyModifiers::SHIFT] {
            let mut mapping =
                default_key_mapping(virtual_key, modifiers, chinese, Down, output.clone());
            mapping.key.when_composing = Some(true);
            mappings.push(mapping);
        }
    }
    for ordinal in 1..=9 {
        let mut mapping = default_key_mapping(
            VK_0 + u16::from(ordinal),
            0,
            chinese,
            Down,
            SelectCandidateAt { ordinal },
        );
        mapping.key.when_composing = Some(true);
        mappings.push(mapping);
    }
    for virtual_key in [VK_0, VK_NUMPAD0, VK_NUMPAD8, VK_NUMPAD9] {
        let mut mapping = default_key_mapping(virtual_key, 0, chinese, Down, Consume);
        mapping.key.when_composing = Some(true);
        mappings.push(mapping);
    }
    for letter in b'a'..=b'z' {
        for (modifiers, unicode, when_composing, code_char) in [
            (0, Some(char::from(letter)), Some(false), char::from(letter)),
            (0, None, Some(true), char::from(letter)),
            (
                KeyModifiers::SHIFT,
                None,
                Some(true),
                char::from(letter.to_ascii_uppercase()),
            ),
        ] {
            let mut mapping = default_key_mapping(
                u16::from(letter.to_ascii_uppercase()),
                modifiers,
                chinese,
                Down,
                InsertCode {
                    text: code_char.to_string(),
                },
            );
            mapping.key.unicode = unicode;
            mapping.key.when_composing = when_composing;
            mappings.push(mapping);
        }
    }
    for virtual_key in std::iter::once(VK_SPACE)
        .chain(VK_0..=VK_9)
        .chain(VK_NUMPAD0..=VK_DIVIDE)
        .chain(VK_OEM_1..=VK_OEM_3)
        .chain(VK_OEM_4..=VK_OEM_7)
        .chain(std::iter::once(VK_OEM_102))
    {
        for modifiers in [0, KeyModifiers::SHIFT] {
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
