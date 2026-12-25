//! Committed left-context windows for Octagram, reranking, and user learning.

use super::{PartialSelection, Session};
use std::sync::Arc;
use yivacy_types::{CandidateSource, LearningToken, YivacyError};

/// Text immediately before the caret, with its source and lifetime.
pub enum LeftContext<'a> {
    /// Portable callers supply context as part of the session's rolling history.
    Provided(&'a str),
    /// The host supplies the authoritative prefix for this composition, even if empty.
    Host(&'a str),
}

/// Whether `ch` ends a sentence for reranker-context purposes.
fn is_reranker_context_break(ch: char) -> bool {
    matches!(ch, '。' | '！' | '？' | '!' | '?' | '\n')
}

/// Whether `ch` ends an Octagram context word.
fn is_gram_context_break(ch: char) -> bool {
    !ch.is_alphanumeric()
}

#[derive(Clone, Copy)]
pub(super) enum CommittedContext {
    Gram,
    Reranker,
}

/// Keeps at most `max_chars` trailing characters in `text`.
fn truncate_trailing_chars(text: &mut String, max_chars: usize) {
    if let Some((start_byte, _)) = text.char_indices().rev().nth(max_chars - 1)
        && start_byte > 0
    {
        text.drain(..start_byte);
    }
}

/// Appends `text` onto a rolling context buffer, clearing everything before the
/// last break character and retaining at most `max_chars` trailing characters.
fn push_context_text(
    buffer: &mut String,
    text: &str,
    max_chars: usize,
    is_break: impl Fn(char) -> bool,
) {
    let tail = match text.char_indices().rfind(|(_, ch)| is_break(*ch)) {
        Some((idx, ch)) => {
            buffer.clear();
            &text[idx + ch.len_utf8()..]
        }
        None => text,
    };
    if tail.is_empty() {
        return;
    }
    buffer.push_str(tail);
    truncate_trailing_chars(buffer, max_chars);
}

pub(super) fn selected_token_context(selections: &[PartialSelection]) -> Vec<LearningToken> {
    let mut context = Vec::with_capacity(yivacy_lm::OCTAGRAM_CONTEXT_CHARS);
    for selection in selections.iter().rev() {
        for token in selection.token_path.iter().rev() {
            context.push(token.clone());
            if context.len() == yivacy_lm::OCTAGRAM_CONTEXT_CHARS {
                context.reverse();
                return context;
            }
        }
    }
    context.reverse();
    context
}

impl Session {
    pub(super) fn gram_context(&self) -> &str {
        &self.committed_gram_context
    }

    /// Replaces the committed left-context windows from an external surrounding-text
    /// prefix before the caret (e.g. Android `SurroundingText`).
    ///
    /// Applies the engine's Octagram and neural-reranker truncation/break rules
    /// and invalidates any stale candidate list when currently composing.
    ///
    /// # Errors
    ///
    /// Returns [`YivacyError`] if called off the session owner thread.
    pub fn set_left_context(&mut self, left_context: LeftContext<'_>) -> Result<(), YivacyError> {
        self.ensure_owner_thread()?;
        self.clear_model_left_context();
        let text = match left_context {
            LeftContext::Provided(text) => {
                self.host_context_authoritative = false;
                self.last_committed_learning_word = None;
                text
            }
            LeftContext::Host(text) => {
                self.host_context_authoritative = true;
                text
            }
        };
        if self.engine.parameters.octagram.context_enabled {
            push_context_text(
                &mut self.committed_gram_context,
                text,
                yivacy_lm::OCTAGRAM_CONTEXT_CHARS,
                is_gram_context_break,
            );
        }
        if self.reranker_context_enabled() {
            push_context_text(
                &mut self.committed_reranker_context,
                text,
                yivacy_lm::RERANKER_CONTEXT_CHARS,
                is_reranker_context_break,
            );
        }
        if !self.input.is_empty() {
            self.input_changed();
            self.candidates_current = false;
        }
        Ok(())
    }

    pub(super) fn clear_committed_contexts(&mut self) {
        self.clear_model_left_context();
        self.last_committed_learning_word = None;
    }

    fn clear_model_left_context(&mut self) {
        self.committed_gram_context.clear();
        self.committed_reranker_context.clear();
        let shared = Arc::strong_count(&self.char_logits_cache) > 1;
        if shared || !self.char_logits_cache.is_empty() {
            if shared {
                self.char_logits_cache.clear();
            }
            self.char_logits_cache = Arc::new(yivacy_lm::CharLogitsCache::new());
        }
        if self.host_context_authoritative {
            self.refresh_cache = None;
        }
    }

    pub(super) fn expire_host_context_if_idle(&mut self) {
        if self.host_context_authoritative
            && self.input.is_empty()
            && self.selection_history.is_empty()
        {
            self.clear_model_left_context();
        }
    }

    fn reranker_context_enabled(&self) -> bool {
        self.engine.parameters.reranker.enabled && self.engine.parameters.reranker.context_enabled
    }

    /// Keeps the trailing committed text one model conditions on.
    ///
    /// Strong sentence terminators drop everything before them so a new topic
    /// does not inherit the previous one's context.
    pub(super) fn record_committed_context(
        &mut self,
        context: CommittedContext,
        source: CandidateSource,
        canonical_text: &str,
        suffix: &str,
    ) {
        let (enabled, max_chars, is_break): (bool, usize, fn(char) -> bool) = match context {
            CommittedContext::Gram => (
                self.engine.parameters.octagram.context_enabled,
                yivacy_lm::OCTAGRAM_CONTEXT_CHARS,
                is_gram_context_break,
            ),
            CommittedContext::Reranker => (
                self.reranker_context_enabled(),
                yivacy_lm::RERANKER_CONTEXT_CHARS,
                is_reranker_context_break,
            ),
        };
        let buffer = match context {
            CommittedContext::Gram => &mut self.committed_gram_context,
            CommittedContext::Reranker => &mut self.committed_reranker_context,
        };
        if self.host_context_authoritative
            || !enabled
            || matches!(
                source,
                CandidateSource::Fallback | CandidateSource::Generated
            )
        {
            buffer.clear();
            return;
        }
        push_context_text(buffer, canonical_text, max_chars, is_break);
        push_context_text(buffer, suffix, max_chars, is_break);
    }

    pub(super) fn reranker_context(&self, selection_history: &[PartialSelection]) -> String {
        if !self.reranker_context_enabled() {
            return String::new();
        }
        let mut context = self.committed_reranker_context.clone();
        for selection in selection_history {
            context.push_str(&selection.canonical_text);
        }
        truncate_trailing_chars(&mut context, yivacy_lm::RERANKER_CONTEXT_CHARS);
        context
    }
}
