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

    /// Removes and returns a leading run of raw code scalars.
    pub fn consume_prefix(&mut self, count: usize) -> Option<String> {
        if count > self.symbols.len() {
            return None;
        }
        let consumed = self.symbols.drain(..count).collect::<String>();
        self.cursor = self.cursor.saturating_sub(count);
        Some(consumed)
    }

    /// Restores raw code before the current buffer and shifts the cursor with it.
    pub fn prepend(&mut self, prefix: &str) {
        let chars = prefix.chars().collect::<Vec<_>>();
        let count = chars.len();
        self.symbols.splice(0..0, chars);
        self.cursor = self.cursor.saturating_add(count);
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
            Action::InsertText(text) => self.insert_text(profile, text),
            Action::Backspace => Ok(self.backspace()),
            Action::Delete => Ok(self.delete()),
            Action::MoveCursor { delta } => Ok(self.move_cursor(*delta)),
            Action::Reset | Action::Cancel => Ok(self.clear()),
            Action::Commit | Action::CommitText(_) => Ok(false),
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

    fn insert_text(&mut self, profile: &InputProfile, text: &str) -> Result<bool, YivacyError> {
        let chars = text.chars().collect::<Vec<_>>();
        if chars.is_empty() {
            return Ok(false);
        }
        if self.symbols.len().saturating_add(chars.len()) > usize::from(profile.max_code_length) {
            return Err(YivacyError::new(ErrorCode::InputTooLong));
        }
        let normalized = chars
            .into_iter()
            .map(|ch| profile.normalize_code_char(ch))
            .collect::<Vec<_>>();
        let count = normalized.len();
        self.symbols.splice(self.cursor..self.cursor, normalized);
        self.cursor += count;
        Ok(true)
    }
}

#[cfg(test)]
mod tests;
