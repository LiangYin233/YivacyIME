//! Search budgets, display limits, score weights and cache sizes.

/// Internal beam search and recall budget constants.
pub(crate) mod decoder_defaults {
    pub(crate) const MAX_SEGMENT_EDGES: usize = 256;
    pub(crate) const FUZZY_EDGE_SHARE_DIVISOR: usize = 4;
    pub(crate) const MIN_PENALIZED_ASCII_LEN: usize = 2;
    pub(crate) const MIN_EMBEDDED_ASCII_LEN: usize = 3;
    pub(crate) const MIN_CORRECTION_SPAN_TO_DEMOTE_INITIAL: usize = 4;
    pub(crate) const MAX_CONFIDENT_FRAGILE_SYLLABLES: usize = 1;
    pub(crate) const MAX_EDGE_ENTRIES: usize = 16;
    /// Expanded bucket depth for high-conflict edges whose tail ranks are close.
    pub(crate) const EXTENDED_EDGE_ENTRIES: usize = 24;
    /// Maximum static score gap between ranks 16 and 24 that enables extension.
    pub(crate) const EDGE_ENTRY_EXTENSION_GAP_Q16: i32 = 8_192;
    pub(crate) const MAX_OCTAGRAM_EDGE_ENTRIES: usize = 24;
    pub(crate) const MAX_PREFIX_ENTRIES: usize = 16;
    pub(crate) const MAX_PREFIX_CODES: usize = 64;
    pub(crate) const MAX_BEAM_CANDIDATES: usize = 32;
    /// Extra complete paths reserved for correction candidates in the beam.
    pub(crate) const MAX_BEAM_CORRECTION_CANDIDATES: usize = 4;
    pub(crate) const ABBREVIATION_STRATA_RESERVE: usize = 2;
    // Short initial pairs often coincide with a transposed full spelling.
    pub(crate) const MIN_MIXED_HEAD_SYLLABLES: usize = 3;
    pub(crate) const MIN_MIXED_WORD_SYLLABLES: usize = 2;
    /// Shared limit for abbreviated heads paired with a known suffix reading.
    pub(crate) const MAX_MIXED_SPELLING_CANDIDATES: usize = 12;
    pub(crate) const MAX_PARTIAL_WORD_CANDIDATES: usize = 10;
    pub(crate) const MAX_CORRECTION_CANDIDATES: usize = 16;
    /// At most this many correction candidates share the same decoded first word.
    pub(crate) const MAX_CORRECTION_CANDIDATES_PER_FIRST_WORD: usize = 2;
    pub(crate) const MAX_ABBREVIATION_CODES: usize = 64;
    pub(crate) const MAX_SPELLING_STATES: usize = 4_096;
    pub(crate) const MAX_PINYIN_GRAPH_STATES_PER_START: usize = 4_096;
    pub(crate) const MAX_PINYIN_CODE_MATCHES: usize = 4_096;
    pub(crate) const MAX_LEARNED_WORDS_PER_SEARCH: usize = 256;
    // Beam diversity and recombination.
    pub(crate) const MIN_SEGMENTATION_PATHS: usize = 2;
    pub(crate) const MAX_RECOMBINED_ALTERNATIVES: usize = 16;
    pub(crate) const RECOMBINATION_MARGIN_Q16: i64 = 163_840;
    // Keep the allocation formulas together so shape and correction budgets can be tuned separately.
    pub(crate) const CORRECTION_SHARE_DIVISOR: usize = 3;
    pub(crate) fn embedded_ascii_slots(width: usize) -> usize {
        if width >= 8 { 2 } else { 0 }
    }
    pub(crate) fn omission_slots(width: usize) -> usize {
        if width >= 4 { (width / 8).max(1) } else { 0 }
    }
    pub(crate) fn prefix_slots(width: usize) -> usize {
        if width >= LONG_SENTENCE_BEAM_WIDTH {
            (width / 5).clamp(2, 8)
        } else {
            0
        }
    }
    pub(crate) fn segmentation_slots(width: usize) -> usize {
        (width / 8).clamp(2, 5).min(width / 3)
    }

    pub(crate) const PATHS_PER_CONTEXT: usize = 2;
    pub(crate) const BEAM_WIDTH: usize = 24;
    /// Inputs at least this long use a wider intermediate beam.
    pub(crate) const LONG_SENTENCE_BEAM_MIN_CODE_LEN: usize = 20;
    /// Inputs at least this long use the widest intermediate beam.
    pub(crate) const VERY_LONG_SENTENCE_BEAM_MIN_CODE_LEN: usize = 30;
    pub(crate) const LONG_SENTENCE_BEAM_WIDTH: usize = 32;
    pub(crate) const VERY_LONG_SENTENCE_BEAM_WIDTH: usize = 40;
    pub(crate) const LAST_WORD_LIMIT: usize = 8;
    pub(crate) const OCTAGRAM_START_BEAM_WIDTH: usize = 40;
    pub(crate) const PRUNE_BATCH_MULTIPLIER: usize = 2;
    pub(crate) const PRUNE_BATCH_MINIMUM: usize = 32;
    pub(crate) const LEARNED_MATCHES_PER_START: usize = 1;

    // Spelling coverage and correction budgets.
    pub(crate) const FULL_SPELLING_CORRECTION_MAX_LEN: usize = 10;
    /// Confident full-spelling inputs up to this length still keep one local
    /// correction edit around fragile tokens.
    pub(crate) const CONFIDENT_LOCAL_CORRECTION_MAX_LEN: usize = 16;
    pub(crate) const MAX_FULL_SPELLING_ABBREVIATION_LEN: usize = 12;

    pub(crate) const fn is_long_input(len: usize) -> bool {
        len >= LONG_SENTENCE_BEAM_MIN_CODE_LEN
    }

    /// Returns the intermediate beam width for an input of `code_len` letters.
    pub(crate) const fn beam_width_for_code_len(code_len: usize) -> usize {
        if code_len >= VERY_LONG_SENTENCE_BEAM_MIN_CODE_LEN {
            VERY_LONG_SENTENCE_BEAM_WIDTH
        } else if is_long_input(code_len) {
            LONG_SENTENCE_BEAM_WIDTH
        } else {
            BEAM_WIDTH
        }
    }
}

/// K-best expansion and diversity of completed paths.
pub(crate) mod k_best {
    pub(crate) const FORK_SLOT_PERCENT: usize = 60;
    pub(crate) fn deep_reserve(limit: usize) -> usize {
        (limit / 4).clamp(1, 8)
    }
    pub(crate) const STRUCTURAL_SLOTS: usize = 6;
    pub(crate) const FORK_ALTERNATIVES_PER_BRANCH: usize = 2;
    pub(crate) const POPS_PER_CANDIDATE: usize = 32;
    pub(crate) const MIN_POPS: usize = 128;
    pub(crate) const SIMILAR_PREFIX_PERCENT: usize = 75;
    pub(crate) const MAX_SIMILAR_PREFIX_VARIANTS: usize = 4;
    pub(crate) const MAX_SAME_TAIL_VARIANTS: usize = 12;
    pub(crate) const SIMILAR_TAIL_CHARS: usize = 2;
    pub(crate) const DEFERRED_FLUSH_THRESHOLD: usize = 64;
}

/// Display order, sentence diversity and neural batch limits.
pub(crate) mod display {
    pub(crate) const MAX_PREFIX_CANDIDATES: usize = 8;
    pub(crate) const WORDS_BEFORE_SINGLE_CHARS: usize = 5;
    pub(crate) const MAX_RESERVED_FRONT_ASCII_WORDS: usize = 2;
    pub(crate) const SINGLE_SYLLABLE_LEADING_EXACT: usize = 5;
    pub(crate) const SINGLE_SYLLABLE_INTERLEAVED_ABBREVIATIONS: usize = 2;

    pub(crate) const LONG_SENTENCE_MIN_SYLLABLES: usize = 6;
    /// Carry the shape policy through reranking even when both limits are equal.
    #[derive(Clone, Copy, Debug, Eq, PartialEq)]
    pub(crate) struct SentenceLimit {
        pub(crate) slots: usize,
        pub(crate) reserve_shape: bool,
    }
    /// Reranked composed sentences kept for long queries before the pagination tail.
    pub(crate) const LONG_SENTENCES: SentenceLimit = SentenceLimit {
        slots: 4,
        reserve_shape: false,
    };
    /// Short queries keep a slot for a different segmentation shape.
    pub(crate) const SHORT_SENTENCES: SentenceLimit = SentenceLimit {
        slots: 5,
        reserve_shape: true,
    };

    /// Composed sentences exposed to the Variant and Contextual rerank channels.
    pub(crate) const RERANK_SHORT_SENTENCE_CANDIDATES: usize =
        super::decoder_defaults::MAX_BEAM_CANDIDATES;
    /// Leading composed sentences Variant and Contextual reranking may reorder.
    pub(crate) const RERANK_SHORT_SENTENCE_INPUT: SentenceLimit = SentenceLimit {
        slots: 6,
        reserve_shape: true,
    };
    pub(crate) const MAX_EXTRA_MIXED_SENTENCE_CANDIDATES: usize = 2;
    pub(crate) const MAX_MIXED_CASE_VARIANTS: usize = 2;
    pub(crate) const MAX_MIXED_TAIL_STEM_VARIANTS: usize = 2;
    pub(crate) const MIXED_TAIL_HOMOPHONE_MARGIN_Q16: i32 = 24_576;
    pub(crate) const MAX_SENTENCES_PER_STEM: usize = 2;

    /// Lower bound of the margin-gated mid/short rerank channel.
    pub(crate) const SHORT_RERANK_MIN_CODE_LEN: usize = 10;
    /// Candidate cap for the margin-gated mid/short rerank channel.
    pub(crate) const SHORT_RERANK_MAX_CANDIDATES: usize = 5;
    /// Minimum display length for candidates reranked in the mid/short channel.
    pub(crate) const SHORT_RERANK_MIN_CHARS: usize = 3;

    pub(crate) const VARIANT_RERANK_MIN_CHARS: usize = 2;
    pub(crate) const MAX_RERANK_WORD_CHARS: usize = 4;
    pub(crate) const MAX_RERANK_CHARACTERS: usize = 32;
    pub(crate) const MAX_RERANK_LEXICAL_WORDS: usize = 8;
    pub(crate) const MAX_RERANK_VARIANT_WORDS: usize = 16;

    /// Pre-rerank leaders that must remain visible even if neural ordering demotes them.
    pub(crate) const RERANK_PROTECTED_TOP_RANKS: usize = 3;
}

/// Internal Q16 scoring weights and penalties.
pub(crate) mod ranking_defaults {
    pub(crate) use yivacy_pinyin::scoring_penalties::{
        CORRECTION_EDIT_PENALTY_Q16, PARTIAL_PREFIX_PENALTY_Q16, SPELLING_ABBREVIATION_PENALTY_Q16,
    };
    pub(crate) use yivacy_types::Q16_SCORE_UNIT;

    pub(crate) const USER_CONTEXT_WEIGHT_PERCENT: u8 = 20;
    pub(crate) const BOUNDARY_PENALTY_UNITS: u8 = 20;
    pub(crate) const ASCII_BOUNDARY_PENALTY_UNITS: u8 = 32;
    pub(crate) const OCTAGRAM_BOUNDARY_PENALTY_UNITS: u8 = 56;
    /// Milder boundary baseline when Octagram has no positive collocation support.
    pub(crate) const OCTAGRAM_MISS_BOUNDARY_PENALTY_UNITS: u8 = 28;
    pub(crate) const FULL_SPELLING_CORRECTION_EDIT_PENALTY_Q16: i32 = 81_920;
    /// A single-syllable full-spelling token is fragile below this share of
    /// dictionary mass (about 2^-14.9, normalized from the former weight 40k).
    pub(crate) const FRAGILE_SINGLE_SYLLABLE_LOG2_MASS_Q16: i32 = -61_179;
    /// A two-syllable compound is fragile below this share of dictionary mass
    /// (about 2^-14.4, normalized from the former weight 60k).
    pub(crate) const FRAGILE_COMPOUND_LOG2_MASS_Q16: i32 = -58_783;
    /// A whole-input dictionary word only proves confidence above this mass share.
    pub(crate) const WHOLE_SPAN_CONFIDENT_LOG2_MASS_Q16: i32 = -106_000;
    pub(crate) const EMBEDDED_LITERAL_PENALTY_Q16: i32 = 131_072;
    pub(crate) const PREFIX_COMPLETION_PENALTY_PER_LETTER_Q16: i32 = 1 << 8;
    pub(crate) const COMPLETE_CODE_EXTENSION_PENALTY_Q16: i32 = 1 << 16;
    pub(crate) const SEGMENT_BOUNDARY_Q16_PER_UNIT: i32 = 1_024;
    pub(crate) const ZERO_WEIGHT_MASS_RATIO: f64 = 0.5;
    pub(crate) const INCOMPLETE_CODE_PENALTY_Q16: i32 = 131_072;
    pub(crate) const MAX_USER_CONTEXT_WEIGHT_PERCENT: u8 = 50;
    pub(crate) const MAX_BOUNDARY_PENALTY_UNITS: u8 = 64;
    pub(crate) const JUNK_SENTENCE_MARGIN_Q16: i32 = 65_536;
    /// Wider margin when reranking or scoring can use surrounding context.
    pub(crate) const CONTEXTUAL_JUNK_SENTENCE_MARGIN_Q16: i32 = 98_304;
    pub(crate) const PENALIZED_EMBEDDED_ASCII_MARGIN_Q16: i32 = 53_248;
    /// Top-2 engine score gap at or below which the mid/short channel reranks.
    pub(crate) const SHORT_RERANK_MARGIN_Q16: i32 = 8_192;
    pub(crate) const FUNCTION_WORD_BONUS_Q16: i32 = 12_288;
    pub(crate) const OCTAGRAM_FUNCTION_WORD_BONUS_Q16: i32 = 8_192;
}

/// Internal per-refresh decoder cache limits.
pub(crate) mod cache_defaults {
    pub(crate) const MAX_BEAM_RANKS: usize = 1024;
    pub(crate) const MAX_STATIC_BEAM_RANKS: usize = 2048;
    pub(crate) const MAX_BEAM_USER_SCORES: usize = 16384;
    pub(crate) const MAX_PREPARED_BUCKETS: usize = 2048;
    /// Maximum number of retained incremental beam prefix snapshots per session.
    pub(crate) const MAX_PREFIX_SNAPSHOTS: usize = 16;
    /// Maximum number of retained segmentation analyses for backspace reuse.
    pub(crate) const MAX_ANALYSIS_SNAPSHOTS: usize = 16;
}
