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
    LeftCtrl,
    RightCtrl,
}

/// Settings group the two physical keys of each modifier.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToggleModifier {
    Shift,
    Ctrl,
}

impl ToggleModifier {
    pub const ALL: [Self; 2] = [Self::Shift, Self::Ctrl];

    pub const fn keys(self) -> [ToggleShortcutKey; 2] {
        use ToggleShortcutKey::*;
        match self {
            Self::Shift => [LeftShift, RightShift],
            Self::Ctrl => [LeftCtrl, RightCtrl],
        }
    }

    pub fn enabled(self, keys: &[ToggleShortcutKey]) -> bool {
        self.keys().iter().any(|key| keys.contains(key))
    }
}

/// Preset shortcuts that page through candidate lists while composing.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PagingShortcut {
    PageUpDown,
    MinusEquals,
    Brackets,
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
    paired_symbols: bool,
) -> Vec<KeyMapping> {
    use CandidateNav::Move;
    use KeyMappingTrigger::Down;
    use KeyOutput::*;

    let chinese = Some(InputMode::Chinese);
    let mut separator = default_composing_key_mapping(
        VK_OEM_7,
        0,
        chinese,
        Down,
        InsertCode {
            text: "'".to_owned(),
        },
    );
    separator.key.unicode = Some('\'');
    let quote = |first: char, second: char| {
        if paired_symbols {
            Symbol {
                symbol: first,
                paired: true,
                page_delta: None,
            }
        } else {
            AlternateTextAfterComposition {
                first: first.to_string(),
                second: second.to_string(),
            }
        }
    };
    let mut single_quote = default_key_mapping(VK_OEM_7, 0, chinese, Down, quote('‘', '’'));
    single_quote.key.when_composing = Some(false);

    let mut mappings = Vec::new();
    for (group, modifier, keys) in [
        (
            ToggleModifier::Shift,
            KeyModifiers::SHIFT,
            [VK_SHIFT, VK_LSHIFT, VK_RSHIFT],
        ),
        (
            ToggleModifier::Ctrl,
            KeyModifiers::CONTROL,
            [VK_CONTROL, VK_LCONTROL, VK_RCONTROL],
        ),
    ] {
        if group.enabled(toggle_shortcuts) {
            mappings.extend(keys.map(|key| {
                default_key_mapping(key, modifier, None, KeyMappingTrigger::Tap, ToggleInputMode)
            }));
        }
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
        (VK_OEM_PERIOD, 0, "。"),
        (VK_OEM_2, 0, "/"),
        (VK_OEM_2, KeyModifiers::SHIFT, "？"),
        (VK_OEM_1, 0, "；"),
        (VK_OEM_1, KeyModifiers::SHIFT, "："),
        (VK_OEM_MINUS, KeyModifiers::SHIFT, "——"),
        (VK_1, KeyModifiers::SHIFT, "！"),
        (VK_4, KeyModifiers::SHIFT, "￥"),
        (VK_6, KeyModifiers::SHIFT, "……"),
        (VK_OEM_5, 0, "、"),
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
    let brackets = paging_shortcuts.contains(&PagingShortcut::Brackets);
    for (key, modifiers, symbol, page_delta) in [
        (VK_OEM_COMMA, KeyModifiers::SHIFT, '《', None),
        (VK_OEM_PERIOD, KeyModifiers::SHIFT, '》', None),
        (VK_9, KeyModifiers::SHIFT, '（', None),
        (VK_0, KeyModifiers::SHIFT, '）', None),
        (VK_OEM_4, 0, '【', brackets.then_some(-1)),
        (VK_OEM_6, 0, '】', brackets.then_some(1)),
        (VK_OEM_4, KeyModifiers::SHIFT, '「', None),
        (VK_OEM_6, KeyModifiers::SHIFT, '」', None),
    ] {
        mappings.push(default_key_mapping(
            key,
            modifiers,
            chinese,
            Down,
            Symbol {
                symbol,
                paired: paired_symbols,
                page_delta,
            },
        ));
    }
    mappings.extend([separator, single_quote]);
    mappings.push(default_key_mapping(
        VK_OEM_7,
        KeyModifiers::SHIFT,
        chinese,
        Down,
        quote('“', '”'),
    ));
    for (virtual_key, output) in [
        (VK_BACK, Backspace),
        (VK_DELETE, Delete),
        (VK_ESCAPE, Cancel),
    ] {
        for modifiers in [0, KeyModifiers::SHIFT] {
            mappings.push(default_composing_key_mapping(
                virtual_key,
                modifiers,
                chinese,
                Down,
                output.clone(),
            ));
        }
    }
    for ordinal in 1..=9 {
        mappings.push(default_composing_key_mapping(
            VK_0 + u16::from(ordinal),
            0,
            chinese,
            Down,
            SelectCandidateAt { ordinal },
        ));
    }
    for virtual_key in [VK_0, VK_NUMPAD0, VK_NUMPAD8, VK_NUMPAD9] {
        mappings.push(default_composing_key_mapping(
            virtual_key,
            0,
            chinese,
            Down,
            Consume,
        ));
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
            mappings.push(default_composing_key_mapping(
                virtual_key,
                modifiers,
                chinese,
                Down,
                PassThrough,
            ));
        }
    }
    mappings
}
