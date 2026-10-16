//! Tuneable bounds and weights for the deterministic decoder.

#[derive(Clone, Copy)]
pub struct DecoderRules {
    pub max_segment_edges: usize,
    pub max_edge_entries: usize,
    pub max_prefix_entries: usize,
    pub max_prefix_codes: usize,
    pub max_candidates: usize,
    pub max_sentence_candidates: usize,
    pub max_word_candidates: usize,
    pub max_correction_candidates: usize,
    pub correction_edit_penalty_q16: i32,
    pub max_abbreviation_codes: usize,
    pub max_spelling_states: usize,
    pub spelling_abbreviation_penalty_q16: i32,
    pub spelling_omission_penalty_q16: i32,
    pub partial_prefix_penalty_q16: i32,
    pub prefix_completion_penalty_per_letter_q16: i32,
    pub complete_code_extension_penalty_q16: i32,
    pub default_segment_boundary_penalty_units: u8,
    pub max_segment_boundary_penalty_units: u8,
    pub max_pinyin_graph_states_per_start: usize,
    pub max_pinyin_code_matches: usize,
    pub max_context_entries: usize,
    pub max_learned_words_per_search: usize,
    pub max_paths_per_context: usize,
    pub octagram_q16_per_score_point: f64,
    pub segment_boundary_q16_per_unit: i32,
    pub default_length_bonus_per_character_q16: i32,
    pub normalized_dictionary_weight_max: i32,
    pub dictionary_weight_q16_at_max: i32,
    pub default_user_context_weight_percent: u8,
    pub max_user_context_weight_percent: u8,
    pub q16_score_unit: i32,
    pub octagram_annotation: &'static str,
    pub unknown_context_penalty_q16: i32,
}

pub const DECODER_RULES: DecoderRules = DecoderRules {
    max_segment_edges: 256,
    max_edge_entries: 32,
    max_prefix_entries: 16,
    max_prefix_codes: 64,
    max_candidates: 64,
    max_sentence_candidates: 3,
    max_word_candidates: 32,
    max_correction_candidates: 8,
    correction_edit_penalty_q16: 32_768,
    max_abbreviation_codes: 64,
    max_spelling_states: 4_096,
    spelling_abbreviation_penalty_q16: 1 << 12,
    spelling_omission_penalty_q16: 1 << 12,
    partial_prefix_penalty_q16: 1 << 12,
    prefix_completion_penalty_per_letter_q16: 1 << 8,
    complete_code_extension_penalty_q16: 1 << 16,
    default_segment_boundary_penalty_units: 32,
    max_segment_boundary_penalty_units: 64,
    max_pinyin_graph_states_per_start: 4_096,
    max_pinyin_code_matches: 4_096,
    max_context_entries: 65_536,
    max_learned_words_per_search: 256,
    max_paths_per_context: 4,
    octagram_q16_per_score_point: 1_024.0,
    segment_boundary_q16_per_unit: 1_024,
    default_length_bonus_per_character_q16: 2_048,
    normalized_dictionary_weight_max: 10_000,
    dictionary_weight_q16_at_max: 65_536,
    default_user_context_weight_percent: 20,
    max_user_context_weight_percent: 50,
    q16_score_unit: 4_096,
    octagram_annotation: "gram",
    unknown_context_penalty_q16: -196_608,
};

/// Hard limit for the segmentation DAG emitted for one input.
pub const MAX_SEGMENT_EDGES: usize = DECODER_RULES.max_segment_edges;
/// Hard limit for exact entries expanded from one dictionary edge.
pub const MAX_EDGE_ENTRIES: usize = DECODER_RULES.max_edge_entries;
/// Hard limit for exact prefix recall on a partial final syllable.
pub const MAX_PREFIX_ENTRIES: usize = DECODER_RULES.max_prefix_entries;
/// Hard limit for dictionary code keys retained by one weighted prefix query.
pub const MAX_PREFIX_CODES: usize = DECODER_RULES.max_prefix_codes;
/// Hard limit for one visible candidate snapshot.
pub const MAX_CANDIDATES: usize = DECODER_RULES.max_candidates;
/// Maximum number of full-input candidates retained in the sentence group.
pub const MAX_SENTENCE_CANDIDATES: usize = DECODER_RULES.max_sentence_candidates;
/// Maximum number of leading word choices retained in a candidate snapshot.
pub const MAX_WORD_CANDIDATES: usize = DECODER_RULES.max_word_candidates;
/// Maximum number of leading single-character choices retained in a snapshot.
pub const MAX_CHARACTER_CANDIDATES: usize =
    MAX_CANDIDATES - MAX_SENTENCE_CANDIDATES - MAX_WORD_CANDIDATES;
/// Maximum number of corrected candidates retained for one input snapshot.
pub const MAX_CORRECTION_CANDIDATES: usize = DECODER_RULES.max_correction_candidates;
/// Fixed ranking penalty for one adjacent-key substitution.
pub const CORRECTION_EDIT_PENALTY_Q16: i32 = DECODER_RULES.correction_edit_penalty_q16;
/// Hard limit for abbreviation code keys retained by one weighted lookup.
pub const MAX_ABBREVIATION_CODES: usize = DECODER_RULES.max_abbreviation_codes;
/// Hard limit for spelling-trie states visited by one abbreviation query.
pub const MAX_SPELLING_STATES: usize = DECODER_RULES.max_spelling_states;
/// Fixed ranking penalty for each syllable matched through a legal abbreviation.
pub const SPELLING_ABBREVIATION_PENALTY_Q16: i32 = DECODER_RULES.spelling_abbreviation_penalty_q16;
/// Ranking penalty for each missing letter in a strict terminal syllable prefix.
pub const SPELLING_OMISSION_PENALTY_Q16: i32 = DECODER_RULES.spelling_omission_penalty_q16;
/// Ranking penalty for a candidate recalled through an unfinished code prefix.
pub const PARTIAL_PREFIX_PENALTY_Q16: i32 = DECODER_RULES.partial_prefix_penalty_q16;
/// Additional penalty for each untyped letter in a literal code completion.
pub const PREFIX_COMPLETION_PENALTY_PER_LETTER_Q16: i32 =
    DECODER_RULES.prefix_completion_penalty_per_letter_q16;
/// Additional penalty when an unfinished code continues past an exact dictionary code.
pub const COMPLETE_CODE_EXTENSION_PENALTY_Q16: i32 =
    DECODER_RULES.complete_code_extension_penalty_q16;
pub const DEFAULT_SEGMENT_BOUNDARY_PENALTY_UNITS: u8 =
    DECODER_RULES.default_segment_boundary_penalty_units;
pub const SEGMENT_BOUNDARY_PENALTY_Q16: i32 =
    DEFAULT_SEGMENT_BOUNDARY_PENALTY_UNITS as i32 * DECODER_RULES.segment_boundary_q16_per_unit;
pub const MAX_PINYIN_GRAPH_STATES_PER_START: usize =
    DECODER_RULES.max_pinyin_graph_states_per_start;
pub const MAX_PINYIN_CODE_MATCHES: usize = DECODER_RULES.max_pinyin_code_matches;

/// Maximum number of context entries retained by one immutable model snapshot.
pub const MAX_CONTEXT_ENTRIES: usize = DECODER_RULES.max_context_entries;
/// Maximum learned phrase rows matched against the spelling graph per refresh.
pub const MAX_LEARNED_WORDS_PER_SEARCH: usize = DECODER_RULES.max_learned_words_per_search;
/// Maximum beam paths retained for any two-word history.
pub const MAX_PATHS_PER_CONTEXT: usize = DECODER_RULES.max_paths_per_context;
/// Fixed conversion from one Octagram score point into the engine's Q16 rank units.
pub const OCTAGRAM_Q16_PER_SCORE_POINT: f64 = DECODER_RULES.octagram_q16_per_score_point;
/// Q16 penalty per configured word-boundary unit.
pub const SEGMENT_BOUNDARY_Q16_PER_UNIT: i32 = DECODER_RULES.segment_boundary_q16_per_unit;
pub const DEFAULT_LENGTH_BONUS_PER_CHARACTER_Q16: i32 =
    DECODER_RULES.default_length_bonus_per_character_q16;
/// Highest built-in source-independent dictionary rank before logarithmic tail handling.
pub const NORMALIZED_DICTIONARY_WEIGHT_MAX: i32 = DECODER_RULES.normalized_dictionary_weight_max;
/// Q16 rank assigned to [`NORMALIZED_DICTIONARY_WEIGHT_MAX`].
pub const DICTIONARY_WEIGHT_Q16_AT_MAX: i32 = DECODER_RULES.dictionary_weight_q16_at_max;
/// Default contribution from user-history context, in percent.
pub const DEFAULT_USER_CONTEXT_WEIGHT_PERCENT: u8 =
    DECODER_RULES.default_user_context_weight_percent;
pub const Q16_SCORE_UNIT: i32 = DECODER_RULES.q16_score_unit;
/// Candidate label for paths that received a net positive Octagram contribution.
pub const OCTAGRAM_ANNOTATION: &str = DECODER_RULES.octagram_annotation;
/// Missing-context penalty used after unigram fallback.
pub const UNKNOWN_CONTEXT_PENALTY_Q16: i32 = DECODER_RULES.unknown_context_penalty_q16;
