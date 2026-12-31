//! Settings controls for the built-in abbreviation rules.

use serde::Deserialize;
use yivacy_host::AbbreviationConfig;

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AbbreviationPreset {
    FirstLetter,
    Retroflex,
}

const RETROFLEX_PREFIXES: [&str; 3] = ["zh", "ch", "sh"];

pub(crate) fn selection(rules: &[AbbreviationConfig]) -> (bool, bool) {
    let first_letter = rules
        .iter()
        .any(|rule| matches!(rule, AbbreviationConfig::FirstLetter));
    let retroflex = RETROFLEX_PREFIXES.iter().all(|prefix| {
        rules.iter().any(|rule| {
            matches!(rule, AbbreviationConfig::InitialPrefixes { prefixes } if prefixes.iter().any(|item| item == *prefix))
        })
    });
    (first_letter, retroflex)
}

pub(crate) fn apply(
    rules: &mut Vec<AbbreviationConfig>,
    first_letter: bool,
    retroflex: bool,
) -> bool {
    let current = selection(rules);
    if current.0 != first_letter {
        rules.retain(|rule| !matches!(rule, AbbreviationConfig::FirstLetter));
        if first_letter {
            rules.insert(0, AbbreviationConfig::FirstLetter);
        }
    }
    if current.1 != retroflex {
        for rule in rules.iter_mut() {
            if let AbbreviationConfig::InitialPrefixes { prefixes } = rule {
                prefixes.retain(|prefix| !RETROFLEX_PREFIXES.contains(&prefix.as_str()));
            }
        }
        rules.retain(|rule| {
            !matches!(rule, AbbreviationConfig::InitialPrefixes { prefixes } if prefixes.is_empty())
        });
        if retroflex {
            rules.push(AbbreviationConfig::InitialPrefixes {
                prefixes: RETROFLEX_PREFIXES.map(str::to_owned).to_vec(),
            });
        }
    }
    current != (first_letter, retroflex)
}

#[cfg(test)]
mod tests {
    crate::settings::tests::yivacy_tests!(abbreviations);
}
