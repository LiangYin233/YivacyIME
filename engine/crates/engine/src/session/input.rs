//! Unicode-safe code-buffer editing primitives for the core hot path.

use yivacy_rules::PinyinParameters;
use yivacy_types::{Action, ErrorCode, KeyStroke, YivacyError};

/// Mutable session-local code buffer. It never stores dictionary text.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(super) struct InputBuffer {
    symbols: Vec<char>,
    cursor: usize,
}

impl InputBuffer {
    /// Returns the user-visible raw code without its cursor metadata.
    pub(super) fn as_string(&self) -> String {
        self.symbols.iter().collect()
    }

    pub(super) fn append_to(&self, text: &mut String) {
        text.extend(&self.symbols);
    }

    /// Returns the number of Unicode scalars in the code buffer.
    pub(super) fn len(&self) -> usize {
        self.symbols.len()
    }

    /// Removes and returns a leading run of raw code scalars.
    pub(super) fn consume_prefix(&mut self, count: usize) -> Option<String> {
        if count > self.symbols.len() {
            return None;
        }
        let consumed = self.symbols.drain(..count).collect::<String>();
        self.cursor = self.cursor.saturating_sub(count);
        Some(consumed)
    }

    /// Restores raw code before the current buffer and shifts the cursor with it.
    /// Returns `InputTooLong` without mutation when the restored code exceeds the limit.
    pub(super) fn prepend(&mut self, prefix: &str) -> Result<(), YivacyError> {
        let count = prefix.chars().count();
        if self.symbols.len().saturating_add(count) > PinyinParameters::DEFAULT_MAX_CODE_LENGTH {
            return Err(YivacyError::new(ErrorCode::InputTooLong));
        }
        self.symbols.splice(0..0, prefix.chars());
        self.cursor = self.cursor.saturating_add(count);
        Ok(())
    }

    /// Returns true when the buffer has no input.
    pub(super) fn is_empty(&self) -> bool {
        self.symbols.is_empty()
    }

    /// Returns the Unicode scalar cursor index inside the raw code buffer.
    pub(super) fn cursor(&self) -> usize {
        self.cursor
    }

    /// Maps a UTF-8 byte offset within the raw code buffer to the nearest
    /// preceding Unicode scalar boundary, clamped to `0..=self.symbols.len()`.
    pub(super) fn scalar_index_for_utf8_bytes(&self, byte_offset: usize) -> usize {
        let mut byte_pos = 0usize;
        for (index, &ch) in self.symbols.iter().enumerate() {
            let next_byte = byte_pos + ch.len_utf8();
            if byte_offset < next_byte {
                return index;
            }
            byte_pos = next_byte;
        }
        self.symbols.len()
    }

    /// Returns the UTF-16 code-unit cursor required by Windows text services.
    pub(super) fn cursor_utf16(&self) -> u32 {
        self.symbols[..self.cursor]
            .iter()
            .map(|ch| ch.len_utf16() as u32)
            .sum()
    }

    /// Returns the UTF-16 code-unit length of the buffer without allocating a string.
    pub(super) fn utf16_len(&self) -> usize {
        self.symbols.iter().map(|ch| ch.len_utf16()).sum()
    }

    /// Applies a textual key or one cursor/edit operation to a draft buffer.
    pub(super) fn apply(&mut self, action: &Action) -> Result<bool, YivacyError> {
        match action {
            Action::Key(stroke) => self.insert_key(*stroke),
            Action::InsertText(text) => self.insert_text(text),
            Action::Backspace => Ok(self.backspace()),
            Action::Delete => Ok(self.delete()),
            Action::MoveCursor { delta } => Ok(self.move_cursor(*delta)),
            Action::Reset | Action::Cancel => Ok(self.clear()),
            Action::Commit | Action::CommitText(_) => Ok(false),
        }
    }

    /// Deletes the scalar immediately preceding the cursor, when present.
    fn backspace(&mut self) -> bool {
        if self.cursor == 0 {
            return false;
        }
        self.cursor -= 1;
        self.symbols.remove(self.cursor);
        true
    }

    /// Deletes the scalar immediately at the cursor, when present.
    fn delete(&mut self) -> bool {
        if self.cursor >= self.symbols.len() {
            return false;
        }
        self.symbols.remove(self.cursor);
        true
    }

    /// Moves the cursor by scalar boundaries and clamps it to the buffer.
    pub(super) fn move_cursor(&mut self, delta: i32) -> bool {
        let old = self.cursor;
        let next = (self.cursor as i64 + i64::from(delta)).clamp(0, self.symbols.len() as i64);
        self.cursor = next as usize;
        old != self.cursor
    }

    /// Clears input and cursor state.
    pub(super) fn clear(&mut self) -> bool {
        if self.is_empty() && self.cursor == 0 {
            return false;
        }
        self.symbols.clear();
        self.cursor = 0;
        true
    }

    fn insert_key(&mut self, stroke: KeyStroke) -> Result<bool, YivacyError> {
        if stroke.modifiers.has_host_shortcut() {
            return Ok(false);
        }
        let Some(unicode) = stroke.unicode else {
            return Ok(false);
        };
        self.insert_chars(std::iter::once(unicode), 1)
    }

    fn insert_text(&mut self, text: &str) -> Result<bool, YivacyError> {
        let count = text.chars().count();
        self.insert_chars(text.chars(), count)
    }

    fn insert_chars(
        &mut self,
        chars: impl Iterator<Item = char>,
        count: usize,
    ) -> Result<bool, YivacyError> {
        if count == 0 {
            return Ok(false);
        }
        if self.symbols.len().saturating_add(count) > PinyinParameters::DEFAULT_MAX_CODE_LENGTH {
            return Err(YivacyError::new(ErrorCode::InputTooLong));
        }
        self.symbols.splice(self.cursor..self.cursor, chars);
        self.cursor += count;
        Ok(true)
    }
}
