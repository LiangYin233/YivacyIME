//! Internal beam search, ranking, and cache defaults owned by the decoder.

/// Internal beam search and recall budget constants.
pub(crate) mod decoder_defaults {
    pub(crate) const MAX_SEGMENT_EDGES: usize = 256;
    pub(crate) const MAX_EDGE_ENTRIES: usize = 16;
    /// Expanded bucket depth for high-conflict edges whose tail ranks are close.
    pub(crate) const EXTENDED_EDGE_ENTRIES: usize = 24;
    /// Maximum static score gap between ranks 16 and 24 that enables extension.
    pub(crate) const EDGE_ENTRY_EXTENSION_GAP_Q16: i32 = 8_192;
    pub(crate) const MAX_OCTAGRAM_SINGLE_SYLLABLE_ENTRIES: usize = 24;
    pub(crate) const MAX_OCTAGRAM_MULTI_SYLLABLE_ENTRIES: usize = 24;
    pub(crate) const OCTAGRAM_START_EDGE_ENTRIES: usize = 24;
    pub(crate) const MAX_PREFIX_ENTRIES: usize = 16;
    pub(crate) const MAX_PREFIX_CODES: usize = 64;
    pub(crate) const MAX_BEAM_CANDIDATES: usize = 32;
    /// Extra complete paths reserved for correction candidates in the beam.
    pub(crate) const MAX_BEAM_CORRECTION_CANDIDATES: usize = 4;
    pub(crate) const LONG_SENTENCE_MIN_SYLLABLES: usize = 6;
    /// Reranked composed sentences kept for long queries before the pagination tail.
    pub(crate) const MAX_LONG_SENTENCE_CANDIDATES: usize = 4;
    /// Composed-sentence cap for short queries, applied after reranking when enabled.
    pub(crate) const MAX_SHORT_SENTENCE_CANDIDATES: usize = 5;
    /// Composed sentences exposed to the Variant and Contextual rerank channels.
    pub(crate) const RERANK_SHORT_SENTENCE_CANDIDATES: usize = MAX_BEAM_CANDIDATES;
    /// Leading composed sentences Variant and Contextual reranking may reorder.
    pub(crate) const RERANK_SHORT_SENTENCE_INPUT_CANDIDATES: usize = 6;
    pub(crate) const MAX_PARTIAL_WORD_CANDIDATES: usize = 10;
    pub(crate) const MAX_PREFIX_CANDIDATES: usize = 8;
    pub(crate) const MAX_CORRECTION_CANDIDATES: usize = 16;
    /// At most this many correction candidates share the same decoded first word.
    pub(crate) const MAX_CORRECTION_CANDIDATES_PER_FIRST_WORD: usize = 2;
    /// At most this many correction candidates share a first word and corrected span.
    pub(crate) const MAX_CORRECTION_CANDIDATES_PER_EDIT_POSITION: usize = 2;
    pub(crate) const WORDS_BEFORE_SINGLE_CHARS: usize = 5;
    pub(crate) const MAX_ABBREVIATION_CODES: usize = 64;
    pub(crate) const MAX_SPELLING_STATES: usize = 4_096;
    pub(crate) const MAX_PINYIN_GRAPH_STATES_PER_START: usize = 4_096;
    pub(crate) const MAX_PINYIN_CODE_MATCHES: usize = 4_096;
    pub(crate) const MAX_LEARNED_WORDS_PER_SEARCH: usize = 256;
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
    pub(crate) const FULL_SPELLING_CORRECTION_MAX_LEN: usize = 10;
    /// Confident full-spelling inputs up to this length still keep one local
    /// correction edit around fragile tokens.
    pub(crate) const CONFIDENT_LOCAL_CORRECTION_MAX_LEN: usize = 16;
    pub(crate) const MAX_FULL_SPELLING_ABBREVIATION_LEN: usize = 12;
    /// Lower bound of the margin-gated mid/short rerank channel.
    pub(crate) const SHORT_RERANK_MIN_CODE_LEN: usize = 10;
    /// Candidate cap for the margin-gated mid/short rerank channel.
    pub(crate) const SHORT_RERANK_MAX_CANDIDATES: usize = 5;
    /// Minimum display length for candidates reranked in the mid/short channel.
    pub(crate) const SHORT_RERANK_MIN_CHARS: usize = 3;

    /// Returns the intermediate beam width for an input of `code_len` letters.
    pub(crate) const fn beam_width_for_code_len(code_len: usize) -> usize {
        if code_len >= VERY_LONG_SENTENCE_BEAM_MIN_CODE_LEN {
            VERY_LONG_SENTENCE_BEAM_WIDTH
        } else if code_len >= LONG_SENTENCE_BEAM_MIN_CODE_LEN {
            LONG_SENTENCE_BEAM_WIDTH
        } else {
            BEAM_WIDTH
        }
    }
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
    pub(crate) const MAX_USER_BUCKET_ROWS: usize = 65536;
    pub(crate) const MAX_BEAM_USER_SCORES: usize = 16384;
    pub(crate) const MAX_PREPARED_BUCKETS: usize = 2048;
    /// Maximum number of retained incremental beam prefix snapshots per session.
    pub(crate) const MAX_PREFIX_SNAPSHOTS: usize = 16;
    /// Soft cap on deduplicated memory retained across beam prefix snapshots.
    pub(crate) const MAX_PREFIX_SNAPSHOT_BYTES: usize = 8 * 1024 * 1024;
    /// Maximum number of retained segmentation analyses for backspace reuse.
    pub(crate) const MAX_ANALYSIS_SNAPSHOTS: usize = 16;
}
