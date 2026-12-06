//! Built-in candidate extensions: Emoji lookup, `OpenCC` output conversion, and `<command>\` modes.

mod emoji;
mod mode;
mod num_mode;
mod opencc;
mod presentation;
mod symbol;
mod time_mode;

pub use emoji::{EmojiTable, EmojiValue};
pub use mode::{ModeCandidate, ModeMatch, ModeProvider, ModeRegistry};
pub use num_mode::NumModeProvider;
use opencc::CandidateTextConverter;
use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;
pub use symbol::{SymbolTable, SymbolValue};
pub use time_mode::{LocalDateTime, TimeModeProvider};
pub use yivacy_rules::{ExtensionConfig, OpenCcProfile, TeardownPolicy};
use yivacy_types::{
    is_cancelled, Candidate, CandidateSource, ErrorCode, YivacyError, MAX_COMMIT_UTF16,
};

/// Immutable extension tables, text converter, and mode providers shared across sessions.
pub struct ExtensionResources {
    pub emoji_table: EmojiTable,
    pub symbol_table: SymbolTable,
    text_converter: CandidateTextConverter,
    pub mode_registry: ModeRegistry,
}

impl ExtensionResources {
    /// Creates extension resources from explicit emoji/symbol tables and mode registry.
    #[must_use]
    pub fn new(
        emoji_table: EmojiTable,
        symbol_table: SymbolTable,
        mode_registry: ModeRegistry,
    ) -> Self {
        Self {
            emoji_table,
            symbol_table,
            text_converter: CandidateTextConverter::new(),
            mode_registry,
        }
    }

    /// Creates built-in extension resources (`emoji.json`, `symbol.json`, and `num\` mode).
    #[must_use]
    pub fn builtin() -> Self {
        Self::new(
            EmojiTable::builtin(),
            SymbolTable::builtin(),
            ModeRegistry::builtin(),
        )
    }

    /// Creates built-in extension resources including `time\` powered by `clock`.
    #[must_use]
    pub fn builtin_with_clock<F>(clock: F) -> Self
    where
        F: Fn() -> LocalDateTime + Send + Sync + 'static,
    {
        Self::new(
            EmojiTable::builtin(),
            SymbolTable::builtin(),
            ModeRegistry::builtin_with_clock(clock),
        )
    }

    /// Builds extension resources from optional JSON override strings and a `time\` clock.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if parsing an override JSON string fails.
    pub fn from_overrides_with_clock<F>(
        emoji_overrides_json: Option<&str>,
        symbol_overrides_json: Option<&str>,
        clock: F,
    ) -> Result<Self, YivacyError>
    where
        F: Fn() -> LocalDateTime + Send + Sync + 'static,
    {
        let emoji_table = EmojiTable::from_overrides_json(emoji_overrides_json)?;
        let symbol_table = SymbolTable::from_overrides_json(symbol_overrides_json)?;
        Ok(Self::new(
            emoji_table,
            symbol_table,
            ModeRegistry::builtin_with_clock(clock),
        ))
    }

    /// Returns whether `command` is registered in the mode registry.
    #[must_use]
    pub fn contains_mode_command(&self, command: &str) -> bool {
        self.mode_registry.contains_command(command)
    }

    /// Parses `<command>\<query>` when `command` is registered.
    #[must_use]
    pub fn resolve_mode<'a>(&self, raw_input: &'a str) -> Option<ModeMatch<'a>> {
        self.mode_registry.resolve(raw_input)
    }

    /// Projects candidate text through the `OpenCC` conversion profile.
    #[must_use]
    pub fn convert_text(&self, text: &str, profile: OpenCcProfile) -> String {
        self.text_converter.convert(text, profile)
    }

    /// Queries an active `<command>\` extension mode and applies output projection and deduplication.
    ///
    /// Returns `Ok(None)` if `cancellation` is signaled.
    ///
    /// # Errors
    ///
    /// Propagates mode provider errors or returns [`ErrorCode::ResourceLimit`] if `code` exceeds `u16` length.
    pub fn query_mode_candidates(
        &self,
        mode: &ModeMatch<'_>,
        code: &str,
        profile: OpenCcProfile,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Option<Vec<Candidate>>, YivacyError> {
        let results = self.mode_registry.query(mode, cancellation)?;
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let consumed_code_len = u16::try_from(code.chars().count())
            .map_err(|_| YivacyError::new(ErrorCode::ResourceLimit))?;
        let mut seen = BTreeSet::new();
        let mut candidates = Vec::new();
        for result in results {
            if is_cancelled(cancellation) {
                return Ok(None);
            }
            let text = self.convert_text(&result.text, profile);
            if text.is_empty()
                || text.encode_utf16().count() > MAX_COMMIT_UTF16
                || !seen.insert(text.clone())
            {
                continue;
            }
            let annotation = result
                .annotation
                .map(|annotation| self.convert_text(&annotation, profile));
            candidates.push(Candidate {
                id: 0,
                text,
                consumed_code_len,
                code: code.to_owned(),
                source: CandidateSource::Generated,
                score_q16: 0,
                attributes: Vec::new(),
                annotation,
            });
        }
        Ok(Some(candidates))
    }

    /// Builds presentation-only emoji candidates when `config.emoji_enabled` is true.
    ///
    /// Returns `Ok(None)` if `cancellation` is signaled.
    ///
    /// # Errors
    ///
    /// Propagates length-limit errors from emoji candidate construction.
    pub fn emoji_candidates(
        &self,
        code: &str,
        selected_utf16: usize,
        config: ExtensionConfig,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Option<Vec<Candidate>>, YivacyError> {
        if !config.emoji_enabled {
            return Ok(Some(Vec::new()));
        }
        self.project_presentation_annotations(
            self.emoji_table
                .candidates_for_code(code, selected_utf16, cancellation)?,
            config.opencc_profile,
        )
    }

    /// Builds presentation-only symbol candidates when `config.symbol_enabled` is true.
    ///
    /// Returns `Ok(None)` if `cancellation` is signaled.
    ///
    /// # Errors
    ///
    /// Propagates length-limit errors from symbol candidate construction.
    pub fn symbol_candidates(
        &self,
        code: &str,
        selected_utf16: usize,
        config: ExtensionConfig,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Option<Vec<Candidate>>, YivacyError> {
        if !config.symbol_enabled {
            return Ok(Some(Vec::new()));
        }
        self.project_presentation_annotations(
            self.symbol_table
                .candidates_for_code(code, selected_utf16, cancellation)?,
            config.opencc_profile,
        )
    }

    fn project_presentation_annotations(
        &self,
        candidates: Option<Vec<Candidate>>,
        profile: OpenCcProfile,
    ) -> Result<Option<Vec<Candidate>>, YivacyError> {
        let Some(mut candidates) = candidates else {
            return Ok(None);
        };
        if profile != OpenCcProfile::Unchanged {
            for candidate in &mut candidates {
                if let Some(annotation) = candidate.annotation.as_mut() {
                    *annotation = self.convert_text(annotation, profile);
                }
            }
        }
        Ok(Some(candidates))
    }
}

impl Default for ExtensionResources {
    fn default() -> Self {
        Self::builtin()
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(resources);
}
