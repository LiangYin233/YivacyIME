//! Decisions shared by segmentation, recall and ranking. Tunable limits live in defaults.

use crate::defaults::{decoder_defaults, display, ranking_defaults};
use crate::entry::RankedEntry;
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
    // Merge keys also fold ASCII case and strip whitespace on separated input.
    pub(crate) flat_raw: Option<String>,
    pub(crate) flat_alias: Option<String>,
    pub(crate) canonical: String,
    pub(crate) shape: QueryShape,
    pub(crate) len: usize,
    /// Character count excluding only apostrophes, used for prefix and rerank lengths.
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

    /// Whether to recall abbreviations and whole-query prefix completions.
    pub(crate) fn supplemental_recall(
        &self,
        spelling: Spelling,
        user_context: bool,
    ) -> (bool, bool) {
        if self.shape == QueryShape::SingleFinal && !user_context {
            return (false, false);
        }
        let incomplete = !spelling.is_full();
        let abbreviations =
            incomplete || self.raw.len() <= decoder_defaults::MAX_FULL_SPELLING_ABBREVIATION_LEN;
        let prefixes = incomplete || self.shape != QueryShape::MultiUnit;
        (abbreviations, prefixes)
    }

    pub(crate) fn has_separator(&self) -> bool {
        self.flat_raw.is_some()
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
    /// Try an equal-length lexical batch first, then fall back to short sentences.
    Contextual,
    Lexical(usize),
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

    /// Expand the pre-rerank pool and decide whether same-stem tails can compete.
    pub(crate) fn preselection(
        self,
        params: RerankerParameters,
        candidates: &[RankedEntry],
    ) -> (usize, bool) {
        let limit = display::RERANK_SHORT_SENTENCE_CANDIDATES;
        match self {
            Self::Variant => {
                let mixed = candidates
                    .iter()
                    .filter(|entry| entry.mixed_spelling)
                    .count();
                (limit + mixed, mixed > 0)
            }
            Self::Long => (
                usize::from(params.max_candidates).max(decoder_defaults::MAX_BEAM_CANDIDATES),
                true,
            ),
            Self::Contextual | Self::Lexical(_) => (limit, false),
        }
    }

    pub(crate) fn lexical(chars: usize) -> Option<Self> {
        (1..=display::MAX_RERANK_WORD_CHARS)
            .contains(&chars)
            .then_some(Self::Lexical(chars))
    }

    pub(crate) fn check_length(
        self,
        len: usize,
        params: RerankerParameters,
    ) -> Result<(), &'static str> {
        match self {
            Self::Lexical(chars) if len != chars => Err("length_mismatch"),
            Self::Variant if len < display::VARIANT_RERANK_MIN_CHARS => Err("min_chars"),
            Self::Long if len < usize::from(params.min_chars) => Err("min_chars"),
            Self::Contextual if len < display::SHORT_RERANK_MIN_CHARS => Err("min_chars"),
            _ => Ok(()),
        }
    }

    pub(crate) fn batch_limit(self, params: RerankerParameters) -> usize {
        let max = usize::from(params.max_candidates);
        match self {
            Self::Variant => display::MAX_RERANK_VARIANT_WORDS.min(max),
            Self::Long => max,
            Self::Contextual => display::SHORT_RERANK_MAX_CANDIDATES,
            Self::Lexical(1) => display::MAX_RERANK_CHARACTERS,
            Self::Lexical(_) => display::MAX_RERANK_LEXICAL_WORDS.min(max),
        }
    }

    pub(crate) fn sentence_limit(self, params: RerankerParameters) -> display::SentenceLimit {
        if self == Self::Long {
            display::SentenceLimit {
                slots: usize::from(params.max_candidates)
                    .min(decoder_defaults::MAX_BEAM_CANDIDATES),
                reserve_shape: false,
            }
        } else {
            display::RERANK_SHORT_SENTENCE_INPUT
        }
    }
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(policy);
}
