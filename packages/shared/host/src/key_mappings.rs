//! Default physical-key mappings and shortcut presets for runtime configuration.

use serde::{Deserialize, Serialize};
use yivacy_rules::key_codes::*;
use yivacy_rules::{
    CandidateNav, InputMode, KeyMapping, KeyMappingTrigger, KeyModifiers, KeyOutput, KeyPattern,
};

/// Preset keys that toggle Chinese/English input mode on tap.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToggleShortcutKey {
    LeftShift,
    RightShift,
}

/// Preset shortcuts that page through candidate lists while composing.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PagingShortcut {
    PageUpDown,
    MinusEquals,
}

/// Default input-mode toggle shortcuts.
pub fn default_toggle_input_shortcuts() -> Vec<ToggleShortcutKey> {
    vec![ToggleShortcutKey::LeftShift, ToggleShortcutKey::RightShift]
}

/// Default candidate paging shortcuts.
pub fn default_paging_shortcuts() -> Vec<PagingShortcut> {
    vec![PagingShortcut::PageUpDown, PagingShortcut::MinusEquals]
}

/// Reports whether every element in `items` is unique.
pub(crate) fn has_unique_items<T: Eq>(items: &[T]) -> bool {
    items
        .iter()
        .enumerate()
        .all(|(index, item)| !items[..index].contains(item))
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

fn default_toggle_mappings() -> [KeyMapping; 3] {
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

fn page_navigation_mapping(virtual_key: u16, modifiers: u16, delta: i8) -> KeyMapping {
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

fn default_paging_mappings() -> [KeyMapping; 4] {
    [
        (VK_PRIOR, KeyModifiers::SHIFT, -1),
        (VK_NEXT, KeyModifiers::SHIFT, 1),
        (VK_PRIOR, 0, -1),
        (VK_NEXT, 0, 1),
    ]
    .map(|(virtual_key, modifiers, delta)| page_navigation_mapping(virtual_key, modifiers, delta))
}

/// Builds the complete engine key-mapping table from the user's shortcut selections.
pub fn build_key_mappings(
    toggle_shortcuts: &[ToggleShortcutKey],
    paging_shortcuts: &[PagingShortcut],
) -> Vec<KeyMapping> {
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

    let toggle_canonical = default_toggle_mappings();
    let left_shift = toggle_shortcuts.contains(&ToggleShortcutKey::LeftShift);
    let right_shift = toggle_shortcuts.contains(&ToggleShortcutKey::RightShift);
    let mut mappings = Vec::new();
    if left_shift && right_shift {
        mappings.push(toggle_canonical[0].clone());
    }
    if left_shift {
        mappings.push(toggle_canonical[1].clone());
    }
    if right_shift {
        mappings.push(toggle_canonical[2].clone());
    }

    mappings.extend([
        default_key_mapping(VK_SPACE, 0, chinese, Down, Commit),
        default_key_mapping(VK_RETURN, 0, chinese, Down, Commit),
        default_key_mapping(VK_RETURN, KeyModifiers::SHIFT, chinese, Down, Commit),
    ]);
    if paging_shortcuts.contains(&PagingShortcut::PageUpDown) {
        mappings.extend(default_paging_mappings());
    }
    if paging_shortcuts.contains(&PagingShortcut::MinusEquals) {
        mappings.extend([
            page_navigation_mapping(VK_OEM_MINUS, 0, -1),
            page_navigation_mapping(VK_OEM_PLUS, 0, 1),
        ]);
    }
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
        CommitTextAfterComposition {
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
