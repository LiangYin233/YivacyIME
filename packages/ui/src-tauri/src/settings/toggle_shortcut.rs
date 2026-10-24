//! Input-mode toggle shortcut presets projected onto runtime key mappings.

use yivacy_ipc::engine::{KeyMapping, KeyMappingTrigger, KeyModifiers, KeyOutput, KeyPattern};

pub(crate) const LEFT_SHIFT: &str = "left_shift";
pub(crate) const RIGHT_SHIFT: &str = "right_shift";
pub(crate) const CTRL_SPACE: &str = "ctrl_space";

const VK_SHIFT: u16 = 16;
const VK_LSHIFT: u16 = 160;
const VK_RSHIFT: u16 = 161;
const VK_SPACE: u16 = 32;

fn toggle_mapping(virtual_key: u16, modifier: u16, trigger: KeyMappingTrigger) -> KeyMapping {
    KeyMapping {
        key: KeyPattern {
            virtual_key,
            scan_code: None,
            extended: None,
            unicode: None,
            modifiers: KeyModifiers(modifier),
            input_mode: None,
            when_composing: None,
        },
        trigger,
        output: KeyOutput::ToggleInputMode,
    }
}

/// The toggle mappings matching a preset key id, in canonical order.
fn canonical_toggles() -> [KeyMapping; 4] {
    [
        toggle_mapping(VK_SHIFT, KeyModifiers::SHIFT, KeyMappingTrigger::Tap),
        toggle_mapping(VK_LSHIFT, KeyModifiers::SHIFT, KeyMappingTrigger::Tap),
        toggle_mapping(VK_RSHIFT, KeyModifiers::SHIFT, KeyMappingTrigger::Tap),
        toggle_mapping(VK_SPACE, KeyModifiers::CONTROL, KeyMappingTrigger::Down),
    ]
}

fn is_toggle_output(mapping: &KeyMapping) -> bool {
    matches!(mapping.output, KeyOutput::ToggleInputMode)
}

/// Builds the toggle mappings for a selection of preset key ids. Returns
/// `None` for unknown ids or duplicates; an empty selection is valid and
/// removes every preset toggle.
pub(crate) fn toggle_shortcut_mappings(keys: &[String]) -> Option<Vec<KeyMapping>> {
    let canonical = canonical_toggles();
    let count_for = |key: &str| keys.iter().filter(|item| item.as_str() == key).count();
    let counts = [
        count_for(LEFT_SHIFT),
        count_for(RIGHT_SHIFT),
        count_for(CTRL_SPACE),
    ];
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
    if counts[2] == 1 {
        mappings.push(canonical[3].clone());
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
    let canonical = canonical_toggles();
    let mut has_generic = false;
    let mut has_left = false;
    let mut has_right = false;
    let mut has_ctrl_space = false;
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
        } else if mapping == &canonical[3] {
            has_ctrl_space = true;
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
    if has_ctrl_space {
        presets.push(CTRL_SPACE.to_owned());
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
    let canonical = canonical_toggles();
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
        8 => "Backspace".to_owned(),
        9 => "Tab".to_owned(),
        13 => "Enter".to_owned(),
        16 | 160 | 161 => "Shift".to_owned(),
        17 => "Ctrl".to_owned(),
        18 => "Alt".to_owned(),
        20 => "Caps Lock".to_owned(),
        27 => "Esc".to_owned(),
        32 => "Space".to_owned(),
        33 => "Page Up".to_owned(),
        34 => "Page Down".to_owned(),
        35 => "End".to_owned(),
        36 => "Home".to_owned(),
        37 => "←".to_owned(),
        38 => "↑".to_owned(),
        39 => "→".to_owned(),
        40 => "↓".to_owned(),
        45 => "Insert".to_owned(),
        46 => "Delete".to_owned(),
        91 | 92 => "Win".to_owned(),
        0x30..=0x39 | 0x41..=0x5a => (virtual_key as u8 as char).to_string(),
        0x70..=0x87 => format!("F{}", virtual_key - 0x6f),
        186 => ";".to_owned(),
        187 => "=".to_owned(),
        188 => ",".to_owned(),
        189 => "-".to_owned(),
        190 => ".".to_owned(),
        191 => "/".to_owned(),
        192 => "`".to_owned(),
        219 => "[".to_owned(),
        220 => "\\".to_owned(),
        221 => "]".to_owned(),
        222 => "'".to_owned(),
        _ => format!("VK {:02X}", virtual_key),
    }
}
