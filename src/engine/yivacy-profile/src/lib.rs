//! Built-in profile definitions and their validation boundary.

use serde::{Deserialize, Serialize};
use yivacy_types::{ErrorCode, YivacyError};

/// Case-normalization rule for dictionary codes.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CaseMode {
    /// Convert ASCII letters to lowercase before lookup.
    Lowercase,
    /// Preserve input case.
    Preserve,
    /// Convert ASCII letters to uppercase before lookup.
    Uppercase,
}

/// Code segmentation contract selected by the profile.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SegmentationMode {
    /// A single full code is looked up as an exact key.
    Exact,
    /// Variable-length table code, reserved for later segmentation support.
    Table,
}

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
    /// ASCII case normalization applied before lookup.
    pub case_mode: CaseMode,
    /// Code segmentation policy.
    pub segmentation: SegmentationMode,
}

impl InputProfile {
    /// Returns the first built-in full-code profile.
    pub fn pinyin() -> Self {
        Self {
            id: "pinyin".to_owned(),
            alphabet: "abcdefghijklmnopqrstuvwxyz'".to_owned(),
            max_code_length: 32,
            candidate_page_size: 9,
            case_mode: CaseMode::Lowercase,
            segmentation: SegmentationMode::Exact,
        }
    }

    /// Returns a built-in generic table-code profile.
    pub fn table() -> Self {
        Self {
            id: "table".to_owned(),
            alphabet: "abcdefghijklmnopqrstuvwxyz0123456789".to_owned(),
            max_code_length: 32,
            candidate_page_size: 9,
            case_mode: CaseMode::Lowercase,
            segmentation: SegmentationMode::Table,
        }
    }

    /// Loads a built-in profile by its stable id and validates its contract.
    pub fn builtin(id: &str) -> Result<Self, YivacyError> {
        let profile = match id {
            "pinyin" => Self::pinyin(),
            "table" => Self::table(),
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
        match self.case_mode {
            CaseMode::Lowercase => ch.to_ascii_lowercase(),
            CaseMode::Preserve => ch,
            CaseMode::Uppercase => ch.to_ascii_uppercase(),
        }
    }

    /// Returns whether one scalar belongs to this profile's alphabet.
    pub fn contains_code_char(&self, ch: char) -> bool {
        self.alphabet.contains(self.normalize_code_char(ch))
    }
}

#[cfg(test)]
mod tests {
    use super::{InputProfile, SegmentationMode};
    use yivacy_types::ErrorCode;

    #[test]
    fn builtins_have_unique_ascii_alphabets() {
        assert!(InputProfile::pinyin().validate().is_ok());
        assert_eq!(InputProfile::table().segmentation, SegmentationMode::Table);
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
