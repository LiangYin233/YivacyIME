//! Unicode-safe code-buffer editing primitives for the core hot path.

use yivacy_profile::InputProfile;
use yivacy_types::{Action, ErrorCode, KeyStroke, YivacyError};

/// Mutable session-local code buffer. It never stores dictionary text.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct InputBuffer {
    symbols: Vec<char>,
    cursor: usize,
}

impl InputBuffer {
    /// Creates an empty input buffer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Returns the user-visible raw code without its cursor metadata.
    pub fn as_string(&self) -> String {
        self.symbols.iter().collect()
    }

    /// Returns the number of Unicode scalars in the code buffer.
    pub fn len(&self) -> usize {
        self.symbols.len()
    }

    /// Returns true when the buffer has no input.
    pub fn is_empty(&self) -> bool {
        self.symbols.is_empty()
    }

    /// Returns the cursor in Unicode-scalar positions.
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    /// Returns the UTF-16 code-unit cursor required by Windows text services.
    pub fn cursor_utf16(&self) -> u32 {
        self.symbols[..self.cursor]
            .iter()
            .map(|ch| ch.len_utf16() as u32)
            .sum()
    }

    /// Applies a textual key or one cursor/edit operation to a draft buffer.
    pub fn apply(&mut self, profile: &InputProfile, action: &Action) -> Result<bool, YivacyError> {
        match action {
            Action::Key(stroke) => self.insert_key(profile, *stroke),
            Action::Backspace => Ok(self.backspace()),
            Action::Delete => Ok(self.delete()),
            Action::MoveCursor { delta } => Ok(self.move_cursor(*delta)),
            Action::Reset | Action::Cancel => Ok(self.clear()),
            Action::SelectCandidate { .. } | Action::Page { .. } | Action::Commit => Ok(false),
        }
    }

    /// Deletes the scalar immediately preceding the cursor, when present.
    pub fn backspace(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        self.cursor -= 1;
        self.symbols.remove(self.cursor);
        true
    }

    /// Deletes the scalar immediately at the cursor, when present.
    pub fn delete(&mut self) -> bool {
        if self.cursor >= self.symbols.len() {
            return false;
        }
        self.symbols.remove(self.cursor);
        true
    }

    /// Moves the cursor by scalar boundaries and clamps it to the buffer.
    pub fn move_cursor(&mut self, delta: i32) -> bool {
        let old = self.cursor;
        let next = (self.cursor as i64 + i64::from(delta)).clamp(0, self.symbols.len() as i64);
        self.cursor = next as usize;
        old != self.cursor
    }

    /// Clears input and cursor state.
    pub fn clear(&mut self) -> bool {
        if self.is_empty() && self.cursor == 0 {
            return false;
        }
        self.symbols.clear();
        self.cursor = 0;
        true
    }

    fn insert_key(
        &mut self,
        profile: &InputProfile,
        stroke: KeyStroke,
    ) -> Result<bool, YivacyError> {
        if stroke.modifiers.has_host_shortcut() {
            return Ok(false);
        }
        let Some(unicode) = stroke.unicode else {
            return Ok(false);
        };
        if self.symbols.len() >= usize::from(profile.max_code_length) {
            return Err(YivacyError::new(ErrorCode::InputTooLong));
        }
        let normalized = profile.normalize_code_char(unicode);
        self.symbols.insert(self.cursor, normalized);
        self.cursor += 1;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::InputBuffer;
    use yivacy_profile::InputProfile;
    use yivacy_types::{Action, KeyStroke, Modifiers};

    #[test]
    fn insertion_deletion_and_cursor_never_split_utf8() {
        let profile = InputProfile::pinyin();
        let mut input = InputBuffer::new();
        input
            .apply(&profile, &Action::Key(KeyStroke::text('你')))
            .expect("key should be accepted");
        input
            .apply(&profile, &Action::Key(KeyStroke::text('😀')))
            .expect("key should be accepted");
        assert_eq!(input.cursor_utf16(), 3);
        input.move_cursor(-1);
        input.backspace();
        assert_eq!(input.as_string(), "😀");
        input.delete();
        assert!(input.is_empty());
    }

    #[test]
    fn non_printable_and_host_shortcuts_are_not_consumed() {
        let profile = InputProfile::pinyin();
        let mut input = InputBuffer::new();
        let ctrl_a = KeyStroke {
            unicode: Some('a'),
            modifiers: Modifiers(Modifiers::CONTROL),
            ..KeyStroke::default()
        };
        assert!(!input
            .apply(&profile, &Action::Key(ctrl_a))
            .expect("shortcut should be ignored"));
        assert!(!input
            .apply(&profile, &Action::Key(KeyStroke::default()))
            .expect("non-text key should be ignored"));
        assert!(input.is_empty());
    }

    #[test]
    fn profile_length_limit_is_enforced_before_mutation() {
        let mut profile = InputProfile::pinyin();
        profile.max_code_length = 1;
        let mut input = InputBuffer::new();
        input
            .apply(&profile, &Action::Key(KeyStroke::text('a')))
            .expect("first key should fit");
        assert!(input
            .apply(&profile, &Action::Key(KeyStroke::text('b')))
            .is_err());
        assert_eq!(input.as_string(), "a");
    }
}
