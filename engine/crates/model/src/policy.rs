//! Decisions shared by segmentation, recall and ranking. Tunable limits live in defaults.

use crate::defaults::{decoder_defaults, display, ranking_defaults};
use yivacy_pinyin::{
    canonicalize_query_code, has_single_vowel_final, is_pinyin_syllable, strip_code_separators,
};
use yivacy_rules::{PinyinParameters, RerankerParameters};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum QueryShape {
    SingleFinal,
    SingleSyllable,
    SingleInitial,
    MultiUnit,
}

/// Classify the raw input before constructing the correction graph.
pub(crate) struct Query<'a> {
    pub(crate) raw: &'a str,
    pub(crate) flat_raw: Option<String>,
    pub(crate) flat_alias: Option<String>,
    pub(crate) canonical: String,
    pub(crate) shape: QueryShape,
    pub(crate) len: usize,
    pub(crate) flat_len: usize,
}

impl<'a> Query<'a> {
    pub(crate) fn new(code: &'a str) -> Self {
        let canonical = canonicalize_query_code(code);
        let len = code.chars().count();
        let flat_len = len - code.matches('\'').count();
        let shape = if len != flat_len {
            QueryShape::MultiUnit
        } else if is_pinyin_syllable(&canonical) {
            if has_single_vowel_final(&canonical) {
                QueryShape::SingleFinal
            } else {
                QueryShape::SingleSyllable
            }
        } else if len == 1 {
            QueryShape::SingleInitial
        } else {
            QueryShape::MultiUnit
        };
        Self {
            raw: code,
            flat_raw: (len != flat_len).then(|| strip_code_separators(code)),
            flat_alias: (len != flat_len && canonical != code)
                .then(|| strip_code_separators(&canonical)),
            canonical,
            shape,
            len,
            flat_len,
        }
    }

    pub(crate) fn is_canonical_syllable(&self) -> bool {
        matches!(
            self.shape,
            QueryShape::SingleFinal | QueryShape::SingleSyllable
        )
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Spelling {
    Incomplete,
    Weak,
    Confident,
}

impl Spelling {
    pub(crate) fn is_full(self) -> bool {
        self != Self::Incomplete
    }

    /// Keep neighbor correction open for ambiguous readings such as fiaochajieguo.
    pub(crate) fn supports_confidence(part: &str, single: bool, start: usize) -> bool {
        is_pinyin_syllable(part)
            && !(single
                && (part == "fiao" || (start > 0 && matches!(part, "a" | "o" | "e" | "ang"))))
    }

    /// Sentence edit budget and whether edits must intersect a fragile token.
    pub(crate) fn correction_budget(self, len: usize, edits: u8, fragile: &[bool]) -> (u8, bool) {
        use decoder_defaults::{
            CONFIDENT_LOCAL_CORRECTION_MAX_LEN, FULL_SPELLING_CORRECTION_MAX_LEN,
        };
        if edits == 0 {
            return (0, false);
        }
        match self {
            Self::Incomplete => (
                edits.max(PinyinParameters::MAX_SENTENCE_CORRECTION_EDITS),
                false,
            ),
            _ if len <= FULL_SPELLING_CORRECTION_MAX_LEN => (edits, false),
            Self::Weak => (edits, true),
            Self::Confident
                if len <= CONFIDENT_LOCAL_CORRECTION_MAX_LEN && fragile.contains(&true) =>
            {
                (edits, true)
            }
            Self::Confident => (0, false),
        }
    }

    pub(crate) fn edit_penalty_q16(self) -> i32 {
        if self == Self::Confident {
            ranking_defaults::FULL_SPELLING_CORRECTION_EDIT_PENALTY_Q16
        } else {
            ranking_defaults::CORRECTION_EDIT_PENALTY_Q16
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RerankChannel {
    Variant,
    Long,
    Contextual,
}

impl RerankChannel {
    pub(crate) fn select(
        spelling: Spelling,
        len: usize,
        params: RerankerParameters,
        has_context: bool,
    ) -> Option<Self> {
        if !params.enabled {
            None
        } else if spelling != Spelling::Confident {
            Some(Self::Variant)
        } else if len >= usize::from(params.min_code_len) {
            Some(Self::Long)
        } else if params.context_enabled && has_context {
            Some(Self::Contextual)
        } else {
            None
        }
    }

    pub(crate) fn min_chars(self, params: RerankerParameters) -> usize {
        match self {
            Self::Variant => 2,
            Self::Long => usize::from(params.min_chars),
            Self::Contextual => display::SHORT_RERANK_MIN_CHARS,
        }
    }
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(policy);
}
