//! Built-in profile definitions and their validation boundary.

use serde::{Deserialize, Serialize};
use yivacy_types::{ErrorCode, YivacyError};

/// Validated input and dictionary policy used by the core session.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct InputProfile {
    /// Stable, lowercase profile id.
    pub id: String,
    /// Allowed code characters.
    pub alphabet: String,
    /// Input-code length cap in Unicode scalars.
    pub max_code_length: u16,
    /// Maximum candidates displayed on one page.
    pub candidate_page_size: u16,
}

impl InputProfile {
    /// Returns the built-in full-pinyin profile.
    pub fn pinyin() -> Self {
        Self {
            id: "pinyin".to_owned(),
            alphabet: "abcdefghijklmnopqrstuvwxyz'".to_owned(),
            max_code_length: 32,
            candidate_page_size: 9,
        }
    }

    /// Loads the built-in profile by its stable id and validates its contract.
    pub fn builtin(id: &str) -> Result<Self, YivacyError> {
        let profile = match id {
            "pinyin" => Self::pinyin(),
            _ => return Err(YivacyError::new(ErrorCode::UnsupportedProfile)),
        };
        profile.validate()?;
        Ok(profile)
    }

    /// Validates every bounded field before the profile enters a session.
    pub fn validate(&self) -> Result<(), YivacyError> {
        let valid_id = !self.id.is_empty()
            && self.id.len() <= 64
            && self.id.bytes().all(|byte| {
                byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"_-".contains(&byte)
            });
        let mut seen = [false; 128];
        let valid_alphabet = !self.alphabet.is_empty()
            && self.alphabet.len() <= 64
            && self.alphabet.bytes().all(|byte| {
                let index = usize::from(byte);
                let ascii = index < seen.len();
                if !ascii || seen[index] || byte.is_ascii_whitespace() || byte.is_ascii_control() {
                    return false;
                }
                seen[index] = true;
                true
            });
        if !valid_id
            || !valid_alphabet
            || self.max_code_length == 0
            || self.max_code_length > 64
            || self.candidate_page_size == 0
            || self.candidate_page_size > 16
        {
            return Err(YivacyError::new(ErrorCode::InvalidProfile));
        }
        Ok(())
    }

    /// Normalizes one input scalar without changing the original fallback text.
    pub fn normalize_code_char(&self, ch: char) -> char {
        if !ch.is_ascii_alphabetic() {
            return ch;
        }
        ch.to_ascii_lowercase()
    }

    /// Returns whether one scalar belongs to this profile's alphabet.
    pub fn contains_code_char(&self, ch: char) -> bool {
        self.alphabet.contains(self.normalize_code_char(ch))
    }
}

#[cfg(test)]
mod tests {
    use super::InputProfile;
    use yivacy_types::ErrorCode;

    #[test]
    fn pinyin_profile_validates_and_rejects_unknown_ids() {
        assert!(InputProfile::pinyin().validate().is_ok());
        assert_eq!(
            InputProfile::builtin("unknown").err().map(|e| e.code()),
            Some(ErrorCode::UnsupportedProfile)
        );
    }

    #[test]
    fn invalid_duplicate_alphabet_is_rejected() {
        let mut profile = InputProfile::pinyin();
        profile.alphabet = "aabc".to_owned();
        assert_eq!(
            profile.validate().err().map(|error| error.code()),
            Some(ErrorCode::InvalidProfile)
        );
    }
}
