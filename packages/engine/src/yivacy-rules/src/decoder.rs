//! Tuneable bounds and weights for the deterministic decoder.

#[derive(Clone, Copy)]
pub struct DecoderRules {
    pub max_segment_edges: usize,
    pub max_edge_entries: usize,
    pub max_prefix_entries: usize,
    pub max_prefix_codes: usize,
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
    pub max_learned_words_per_search: usize,
    pub default_paths_per_context: usize,
    pub max_paths_per_context: usize,
    pub octagram_q16_per_score_point: f64,
    pub segment_boundary_q16_per_unit: i32,
    pub default_length_bonus_per_character_q16: i32,
    pub default_user_context_weight_percent: u8,
    pub max_user_context_weight_percent: u8,
    pub q16_score_unit: i32,
    pub octagram_annotation: &'static str,
    pub unknown_context_penalty_q16: i32,
}

pub const DECODER_RULES: DecoderRules = DecoderRules {
    max_segment_edges: 256,
    max_edge_entries: 16,
    max_prefix_entries: 16,
    max_prefix_codes: 64,
    max_word_candidates: 32,
    max_correction_candidates: 8,
    correction_edit_penalty_q16: 34_087,
    max_abbreviation_codes: 64,
    max_spelling_states: 4_096,
    spelling_abbreviation_penalty_q16: 2_048,
    spelling_omission_penalty_q16: 1 << 12,
    partial_prefix_penalty_q16: 1 << 12,
    prefix_completion_penalty_per_letter_q16: 1 << 8,
    complete_code_extension_penalty_q16: 1 << 16,
    default_segment_boundary_penalty_units: 32,
    max_segment_boundary_penalty_units: 64,
    max_pinyin_graph_states_per_start: 4_096,
    max_pinyin_code_matches: 4_096,
    max_learned_words_per_search: 256,
    default_paths_per_context: 2,
    max_paths_per_context: 2,
    octagram_q16_per_score_point: 2_048.0,
    segment_boundary_q16_per_unit: 1_024,
    default_length_bonus_per_character_q16: 2_048,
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
/// Maximum word and phrase candidates in one visible snapshot; single characters are extra.
pub const MAX_WORD_CANDIDATES: usize = DECODER_RULES.max_word_candidates;
/// Fixed ranking penalty per corrected syllable.
pub const CORRECTION_EDIT_PENALTY_Q16: i32 = DECODER_RULES.correction_edit_penalty_q16;
/// Fixed ranking penalty for each syllable matched through a legal abbreviation.
pub const SPELLING_ABBREVIATION_PENALTY_Q16: i32 = DECODER_RULES.spelling_abbreviation_penalty_q16;
/// Ranking penalty for each missing letter in a strict terminal syllable prefix.
pub const SPELLING_OMISSION_PENALTY_Q16: i32 = DECODER_RULES.spelling_omission_penalty_q16;
/// Ranking penalty for a candidate recalled through an unfinished code prefix.
pub const PARTIAL_PREFIX_PENALTY_Q16: i32 = DECODER_RULES.partial_prefix_penalty_q16;
pub const DEFAULT_SEGMENT_BOUNDARY_PENALTY_UNITS: u8 =
    DECODER_RULES.default_segment_boundary_penalty_units;
pub const MAX_PINYIN_GRAPH_STATES_PER_START: usize =
    DECODER_RULES.max_pinyin_graph_states_per_start;

/// Maximum learned phrase rows matched against the spelling graph per refresh.
pub const MAX_LEARNED_WORDS_PER_SEARCH: usize = DECODER_RULES.max_learned_words_per_search;
/// Fixed conversion from one Octagram score point into the engine's Q16 rank units.
pub const OCTAGRAM_Q16_PER_SCORE_POINT: f64 = DECODER_RULES.octagram_q16_per_score_point;
pub const DEFAULT_LENGTH_BONUS_PER_CHARACTER_Q16: i32 =
    DECODER_RULES.default_length_bonus_per_character_q16;
/// Default contribution from user-history context, in percent.
pub const DEFAULT_USER_CONTEXT_WEIGHT_PERCENT: u8 =
    DECODER_RULES.default_user_context_weight_percent;
pub const Q16_SCORE_UNIT: i32 = DECODER_RULES.q16_score_unit;
/// Candidate label for paths that received a net positive Octagram contribution.
pub const OCTAGRAM_ANNOTATION: &str = DECODER_RULES.octagram_annotation;
