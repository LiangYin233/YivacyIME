//! Built-in candidate extensions: Emoji/symbol lookup, `OpenCC` output conversion, and the `uu` mode selector.

mod mode;
mod num_mode;
mod opencc;
mod presentation;
mod time_mode;

pub use mode::{EXTENSION_ENTRY, ExtensionModeKind, ExtensionTrigger};
pub use opencc::convert as convert_opencc;
use presentation::{PresentationKind, PresentationTable};
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
pub use time_mode::LocalDateTime;
pub use yivacy_rules::{ExtensionConfig, OpenCcProfile, TeardownPolicy};
use yivacy_types::{
    Candidate, CandidateSource, ErrorCode, MAX_COMMIT_UTF16, YivacyError, is_cancelled,
};

pub(crate) fn consumed_code_len(code: &str) -> Result<u16, YivacyError> {
    u16::try_from(code.chars().count()).map_err(|_| YivacyError::new(ErrorCode::ResourceLimit))
}

pub(crate) fn generated_candidate(
    text: String,
    code: &str,
    consumed_code_len: u16,
    annotation: Option<String>,
) -> Candidate {
    Candidate {
        id: 0,
        text,
        consumed_code_len,
        code: code.to_owned(),
        source: CandidateSource::Generated,
        score_q16: 0,
        attributes: Vec::new(),
        annotation,
    }
}

type ClockFn = Arc<dyn Fn() -> LocalDateTime + Send + Sync>;

/// Immutable extension tables, text converter, and optional clock shared across sessions.
pub struct ExtensionResources {
    emoji_table: PresentationTable,
    symbol_table: PresentationTable,
    clock: Option<ClockFn>,
}

impl ExtensionResources {
    /// Creates built-in extension resources (`emoji.json`, `symbol.json`, and `uusz`).
    #[must_use]
    pub fn builtin() -> Self {
        Self {
            emoji_table: PresentationTable::builtin(PresentationKind::Emoji),
            symbol_table: PresentationTable::builtin(PresentationKind::Symbol),
            clock: None,
        }
    }

    /// Creates built-in extension resources including `uusj`/`uurq` powered by `clock`.
    #[must_use]
    pub fn builtin_with_clock<F>(clock: F) -> Self
    where
        F: Fn() -> LocalDateTime + Send + Sync + 'static,
    {
        Self {
            clock: Some(Arc::new(clock)),
            ..Self::builtin()
        }
    }

    /// Builds extension resources from JSON overrides and an optional clock.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if parsing an override JSON string fails.
    pub fn from_overrides(
        emoji_overrides_json: Option<&str>,
        symbol_overrides_json: Option<&str>,
        clock: Option<ClockFn>,
    ) -> Result<Self, YivacyError> {
        let emoji_table =
            PresentationTable::from_overrides_json(PresentationKind::Emoji, emoji_overrides_json)?;
        let symbol_table = PresentationTable::from_overrides_json(
            PresentationKind::Symbol,
            symbol_overrides_json,
        )?;
        Ok(Self {
            emoji_table,
            symbol_table,
            clock,
        })
    }

    /// Parses the `uu` extension namespace from `raw_input`.
    #[must_use]
    pub fn resolve_trigger<'a>(&self, raw_input: &'a str) -> Option<ExtensionTrigger<'a>> {
        mode::resolve(raw_input, self.clock.is_some())
    }

    /// Returns the category registered for `selector`.
    #[must_use]
    pub fn selector_kind(&self, selector: &str) -> Option<ExtensionModeKind> {
        mode::selector_kind(selector, self.clock.is_some())
    }

    /// Projects candidate text through the `OpenCC` conversion profile.
    #[must_use]
    pub fn convert_text(&self, text: &str, profile: OpenCcProfile) -> String {
        opencc::convert(text, profile)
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
        let results = mode::query(self.clock.as_deref(), selector, query, cancellation)?;
        if is_cancelled(cancellation) {
            return Ok(None);
        }
        let consumed_code_len = consumed_code_len(code)?;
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
            candidates.push(generated_candidate(
                text,
                code,
                consumed_code_len,
                annotation,
            ));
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
        let consumed_code_len = consumed_code_len(code)?;
        let mut candidates = Vec::new();
        for option in mode::options(prefix, self.clock.is_some()) {
            if is_cancelled(cancellation) {
                return Ok(None);
            }
            let text = self.convert_text(option.label, profile);
            if text.is_empty() || text.encode_utf16().count() > MAX_COMMIT_UTF16 {
                continue;
            }
            candidates.push((
                generated_candidate(
                    text,
                    code,
                    consumed_code_len,
                    Some(option.selector.to_owned()),
                ),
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
