//! Built-in candidate extensions: Emoji/symbol lookup, `OpenCC` output conversion, and the `uu` mode selector.

mod mode;
mod num_mode;
mod opencc;
mod presentation;
mod time_mode;

pub use mode::{
    ExtensionModeKind, ExtensionTrigger, ModeCandidate, ModeOption, ModeRegistry, EXTENSION_ENTRY,
};
use opencc::CandidateTextConverter;
pub use presentation::{PresentationEntry, PresentationKind, PresentationTable};
use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
pub use time_mode::LocalDateTime;
pub use yivacy_rules::{ExtensionConfig, OpenCcProfile, TeardownPolicy};
use yivacy_types::{
    is_cancelled, Candidate, CandidateSource, ErrorCode, YivacyError, MAX_COMMIT_UTF16,
};

/// Immutable extension tables, text converter, and mode providers shared across sessions.
pub struct ExtensionResources {
    pub emoji_table: PresentationTable,
    pub symbol_table: PresentationTable,
    text_converter: CandidateTextConverter,
    pub mode_registry: ModeRegistry,
}

impl ExtensionResources {
    /// Creates extension resources from explicit emoji/symbol tables and mode registry.
    #[must_use]
    pub fn new(
        emoji_table: PresentationTable,
        symbol_table: PresentationTable,
        mode_registry: ModeRegistry,
    ) -> Self {
        Self {
            emoji_table,
            symbol_table,
            text_converter: CandidateTextConverter::new(),
            mode_registry,
        }
    }

    /// Creates built-in extension resources (`emoji.json`, `symbol.json`, and `uusz`).
    #[must_use]
    pub fn builtin() -> Self {
        Self::new(
            PresentationTable::builtin(PresentationKind::Emoji),
            PresentationTable::builtin(PresentationKind::Symbol),
            ModeRegistry::default(),
        )
    }

    /// Creates built-in extension resources including `uusj`/`uurq` powered by `clock`.
    #[must_use]
    pub fn builtin_with_clock<F>(clock: F) -> Self
    where
        F: Fn() -> LocalDateTime + Send + Sync + 'static,
    {
        Self::new(
            PresentationTable::builtin(PresentationKind::Emoji),
            PresentationTable::builtin(PresentationKind::Symbol),
            ModeRegistry {
                clock: Some(Arc::new(clock)),
            },
        )
    }

    /// Builds extension resources with a host-provided local clock.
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
        Self::from_overrides(
            emoji_overrides_json,
            symbol_overrides_json,
            Some(Arc::new(clock)),
        )
    }

    /// Builds extension resources from JSON overrides and an optional clock.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if parsing an override JSON string fails.
    pub fn from_overrides(
        emoji_overrides_json: Option<&str>,
        symbol_overrides_json: Option<&str>,
        clock: Option<Arc<dyn Fn() -> LocalDateTime + Send + Sync>>,
    ) -> Result<Self, YivacyError> {
        let emoji_table =
            PresentationTable::from_overrides_json(PresentationKind::Emoji, emoji_overrides_json)?;
        let symbol_table = PresentationTable::from_overrides_json(
            PresentationKind::Symbol,
            symbol_overrides_json,
        )?;
        Ok(Self::new(emoji_table, symbol_table, ModeRegistry { clock }))
    }

    /// Projects candidate text through the `OpenCC` conversion profile.
    #[must_use]
    pub fn convert_text(&self, text: &str, profile: OpenCcProfile) -> String {
        self.text_converter.convert(text, profile)
    }

    /// Queries an active `uu<selector>` extension mode and applies output projection and deduplication.
    ///
    /// Returns `Ok(None)` if `cancellation` is signaled.
    ///
    /// # Errors
    ///
    /// Propagates mode provider errors or returns [`ErrorCode::ResourceLimit`] if `code` exceeds `u16` length.
    pub fn query_mode_candidates(
        &self,
        selector: &str,
        query: &str,
        code: &str,
        profile: OpenCcProfile,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Option<Vec<Candidate>>, YivacyError> {
        let results = self.mode_registry.query(selector, query, cancellation)?;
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

    /// Builds selectable mode-menu candidates for the current `uu` selector prefix.
    ///
    /// Each returned candidate carries the selector it activates so the session can
    /// replace the selector region instead of committing the menu label.
    ///
    /// Returns `Ok(None)` if `cancellation` is signaled.
    ///
    /// # Errors
    ///
    /// Returns [`ErrorCode::ResourceLimit`] if `code` exceeds `u16` length.
    pub fn mode_option_candidates(
        &self,
        prefix: &str,
        code: &str,
        profile: OpenCcProfile,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Option<Vec<(Candidate, String)>>, YivacyError> {
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let consumed_code_len = u16::try_from(code.chars().count())
            .map_err(|_| YivacyError::new(ErrorCode::ResourceLimit))?;
        let mut candidates = Vec::new();
        for option in self.mode_registry.options(prefix) {
            if is_cancelled(cancellation) {
                return Ok(None);
            }
            let text = self.convert_text(option.label, profile);
            if text.is_empty() || text.encode_utf16().count() > MAX_COMMIT_UTF16 {
                continue;
            }
            candidates.push((
                Candidate {
                    id: 0,
                    text,
                    consumed_code_len,
                    code: code.to_owned(),
                    source: CandidateSource::Generated,
                    score_q16: 0,
                    attributes: Vec::new(),
                    annotation: Some(option.selector.to_owned()),
                },
                option.selector.to_owned(),
            ));
        }
        Ok(Some(candidates))
    }

    /// Builds presentation-only symbol and emoji candidates enabled in `config`.
    ///
    /// Returns `Ok(None)` if `cancellation` is signaled.
    ///
    /// # Errors
    ///
    /// Propagates length-limit errors from presentation candidate construction.
    pub fn presentation_candidates(
        &self,
        code: &str,
        selected_utf16: usize,
        config: ExtensionConfig,
        cancellation: Option<&AtomicBool>,
    ) -> Result<Option<Vec<Candidate>>, YivacyError> {
        let mut candidates = Vec::new();
        for (enabled, table) in [
            (config.symbol_enabled, &self.symbol_table),
            (config.emoji_enabled, &self.emoji_table),
        ] {
            if !enabled {
                continue;
            }
            let Some(items) = table.candidates_for_code(code, selected_utf16, cancellation)? else {
                return Ok(None);
            };
            candidates.extend(items);
        }
        if config.opencc_profile != OpenCcProfile::Unchanged {
            for candidate in &mut candidates {
                if let Some(annotation) = candidate.annotation.as_mut() {
                    *annotation = self.convert_text(annotation, config.opencc_profile);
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
