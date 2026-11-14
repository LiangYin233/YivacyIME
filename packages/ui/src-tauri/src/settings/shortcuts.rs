//! Input-mode toggle and candidate-page shortcut presets projected onto runtime key mappings.

use serde::{Deserialize, Serialize};
use yivacy_host::key_mappings::{
    default_paging_mappings, default_toggle_mappings, page_navigation_mapping,
};
use yivacy_ipc::engine::key_codes::*;
use yivacy_ipc::engine::{KeyMapping, KeyModifiers, KeyOutput, KeyPattern};

pub(crate) const LEFT_SHIFT: &str = "left_shift";
pub(crate) const RIGHT_SHIFT: &str = "right_shift";

fn is_toggle_output(mapping: &KeyMapping) -> bool {
    matches!(mapping.output, KeyOutput::ToggleInputMode)
}

/// Builds the toggle mappings for a selection of preset key ids. Returns
/// `None` for unknown ids or duplicates; an empty selection is valid and
/// removes every preset toggle.
pub(crate) fn toggle_shortcut_mappings(keys: &[String]) -> Option<Vec<KeyMapping>> {
    let canonical = default_toggle_mappings();
    let count_for = |key: &str| keys.iter().filter(|item| item.as_str() == key).count();
    let counts = [count_for(LEFT_SHIFT), count_for(RIGHT_SHIFT)];
    if counts.iter().any(|count| *count > 1) || keys.len() != counts.iter().sum::<usize>() {
        return None;
    }
    let mut mappings = Vec::new();
    if counts[0] + counts[1] == 2 {
        mappings.push(canonical[0].clone());
    }
    if counts[0] == 1 {
        mappings.push(canonical[1].clone());
    }
    if counts[1] == 1 {
        mappings.push(canonical[2].clone());
    }
    Some(mappings)
}

/// Toggle shortcuts recognized in a runtime configuration: the enabled preset
/// key ids plus display labels for expert-edited toggle mappings. A generic
/// `VK_SHIFT` toggle counts as both Shift keys, mirroring the default layout.
#[derive(Debug, Default, Eq, PartialEq)]
pub(crate) struct ToggleShortcutSelection {
    pub(crate) presets: Vec<String>,
    pub(crate) custom: Vec<String>,
}

pub(crate) fn detect_toggle_shortcuts(mappings: &[KeyMapping]) -> ToggleShortcutSelection {
    let canonical = default_toggle_mappings();
    let mut has_generic = false;
    let mut has_left = false;
    let mut has_right = false;
    let mut selection = ToggleShortcutSelection::default();
    for mapping in mappings {
        if !is_toggle_output(mapping) {
            continue;
        }
        if mapping == &canonical[0] {
            has_generic = true;
        } else if mapping == &canonical[1] {
            has_left = true;
        } else if mapping == &canonical[2] {
            has_right = true;
        } else {
            selection.custom.push(toggle_label(mapping));
        }
    }
    let mut presets = Vec::new();
    if has_generic || has_left {
        presets.push(LEFT_SHIFT.to_owned());
    }
    if has_generic || has_right {
        presets.push(RIGHT_SHIFT.to_owned());
    }
    selection.presets = presets;
    selection
}

/// Expert-edited toggle mappings (kept verbatim when presets change) split
/// from the remaining mappings; preset-matching toggles are dropped.
pub(crate) struct ToggleMappingSplit {
    pub(crate) custom_toggles: Vec<KeyMapping>,
    pub(crate) others: Vec<KeyMapping>,
}

pub(crate) fn split_toggle_mappings(mappings: &[KeyMapping]) -> ToggleMappingSplit {
    let canonical = default_toggle_mappings();
    let mut split = ToggleMappingSplit {
        custom_toggles: Vec::new(),
        others: Vec::new(),
    };
    for mapping in mappings {
        if !is_toggle_output(mapping) {
            split.others.push(mapping.clone());
        } else if !canonical.contains(mapping) {
            split.custom_toggles.push(mapping.clone());
        }
    }
    split
}

fn toggle_label(mapping: &KeyMapping) -> String {
    let modifiers = mapping.key.modifiers;
    let mut parts: Vec<String> = [
        (KeyModifiers::CONTROL, "Ctrl"),
        (KeyModifiers::ALT, "Alt"),
        (KeyModifiers::SHIFT, "Shift"),
        (KeyModifiers::SUPER, "Win"),
    ]
    .iter()
    .filter(|(bit, _)| modifiers.0 & bit != 0)
    .map(|(_, name)| (*name).to_owned())
    .collect();
    parts.push(key_label(&mapping.key));
    parts.join(" + ")
}

fn key_label(pattern: &KeyPattern) -> String {
    let virtual_key = pattern.virtual_key;
    if virtual_key == 0 {
        return pattern
            .unicode
            .map_or_else(|| "未指定按键".to_owned(), |ch| ch.to_string());
    }
    match virtual_key {
        VK_BACK => "Backspace",
        VK_TAB => "Tab",
        VK_RETURN => "Enter",
        VK_SHIFT => "Shift",
        VK_LSHIFT => "左 Shift",
        VK_RSHIFT => "右 Shift",
        VK_CONTROL => "Ctrl",
        VK_LCONTROL => "左 Ctrl",
        VK_RCONTROL => "右 Ctrl",
        VK_MENU => "Alt",
        VK_LMENU => "左 Alt",
        VK_RMENU => "右 Alt",
        VK_CAPITAL => "Caps Lock",
        VK_ESCAPE => "Esc",
        VK_SPACE => "Space",
        VK_PRIOR => "Page Up",
        VK_NEXT => "Page Down",
        VK_END => "End",
        VK_HOME => "Home",
        VK_LEFT => "←",
        VK_UP => "↑",
        VK_RIGHT => "→",
        VK_DOWN => "↓",
        VK_INSERT => "Insert",
        VK_DELETE => "Delete",
        VK_LWIN | VK_RWIN => "Win",
        VK_0..=VK_9 | VK_A..=VK_Z => return (virtual_key as u8 as char).to_string(),
        VK_F1..=VK_F24 => return format!("F{}", virtual_key - VK_F1 + 1),
        VK_OEM_1 => ";",
        VK_OEM_PLUS => "=",
        VK_OEM_COMMA => ",",
        VK_OEM_MINUS => "-",
        VK_OEM_PERIOD => ".",
        VK_OEM_2 => "/",
        VK_OEM_3 => "`",
        VK_OEM_4 => "[",
        VK_OEM_5 => "\\",
        VK_OEM_6 => "]",
        VK_OEM_7 => "'",
        _ => return format!("VK {:02X}", virtual_key),
    }
    .to_owned()
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PagingShortcut {
    PageUpDown,
    MinusEquals,
}

fn paging_mappings(preset: PagingShortcut) -> Vec<KeyMapping> {
    match preset {
        PagingShortcut::PageUpDown => default_paging_mappings().to_vec(),
        PagingShortcut::MinusEquals => vec![
            page_navigation_mapping(VK_OEM_MINUS, 0, -1),
            page_navigation_mapping(VK_OEM_PLUS, 0, 1),
        ],
    }
}

pub(crate) fn paging_selection(current: &[KeyMapping]) -> Vec<PagingShortcut> {
    [PagingShortcut::PageUpDown, PagingShortcut::MinusEquals]
        .into_iter()
        .filter(|preset| {
            paging_mappings(*preset)
                .iter()
                .all(|mapping| current.contains(mapping))
        })
        .collect()
}

pub(crate) fn apply_paging_shortcut(
    current: &mut Vec<KeyMapping>,
    id: PagingShortcut,
    enabled: bool,
) {
    let preset = paging_mappings(id);
    // The default layout passes -/= through while composing. Replace those
    // entries when enabled, and restore them when the preset is disabled.
    current.retain(|mapping| {
        !preset.iter().any(|candidate| {
            mapping == candidate
                || (id == PagingShortcut::MinusEquals
                    && mapping.key == candidate.key
                    && mapping.trigger == candidate.trigger
                    && mapping.output == KeyOutput::PassThrough)
        })
    });
    if enabled {
        current.extend(preset);
    } else if id == PagingShortcut::MinusEquals {
        current.extend(preset.into_iter().map(|mut mapping| {
            mapping.output = KeyOutput::PassThrough;
            mapping
        }));
    }
}
