//! Common candidate-page shortcuts projected onto runtime key mappings.

use serde::{Deserialize, Serialize};
use yivacy_ipc::engine::{
    InputMode, KeyMapping, KeyMappingTrigger, KeyModifiers, KeyOutput, KeyPattern,
};
use yivacy_ipc::CandidateNav;

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PagingShortcut {
    PageUpDown,
    MinusEquals,
}

fn mappings(preset: PagingShortcut) -> Vec<KeyMapping> {
    let keys: &[(u16, u16, i8)] = match preset {
        PagingShortcut::PageUpDown => &[
            (33, 0, -1),
            (34, 0, 1),
            (33, KeyModifiers::SHIFT, -1),
            (34, KeyModifiers::SHIFT, 1),
        ],
        PagingShortcut::MinusEquals => &[(189, 0, -1), (187, 0, 1)],
    };
    keys.iter()
        .map(|&(virtual_key, modifiers, delta)| KeyMapping {
            key: KeyPattern {
                virtual_key,
                scan_code: None,
                extended: None,
                unicode: None,
                modifiers: KeyModifiers(modifiers),
                input_mode: Some(InputMode::Chinese),
                when_composing: (preset == PagingShortcut::MinusEquals).then_some(true),
            },
            trigger: KeyMappingTrigger::Down,
            output: KeyOutput::Navigate {
                nav: CandidateNav::Page { delta },
            },
        })
        .collect()
}

pub(crate) fn selection(current: &[KeyMapping]) -> Vec<PagingShortcut> {
    [PagingShortcut::PageUpDown, PagingShortcut::MinusEquals]
        .into_iter()
        .filter(|preset| {
            mappings(*preset)
                .iter()
                .all(|mapping| current.contains(mapping))
        })
        .collect()
}

pub(crate) fn apply(current: &mut Vec<KeyMapping>, id: PagingShortcut, enabled: bool) {
    let preset = mappings(id);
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
