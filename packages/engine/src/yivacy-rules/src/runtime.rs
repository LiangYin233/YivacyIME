//! Runtime ranking and presentation rules for the composed engine.

#[derive(Clone, Copy)]
pub struct RuntimeRules {
    pub correction_annotation: &'static str,
    pub multi_syllable_length_discount_q16: i32,
    pub incomplete_code_penalty_q16: i32,
    pub beam_width: usize,
}

pub const RUNTIME_RULES: RuntimeRules = RuntimeRules {
    correction_annotation: "纠错",
    multi_syllable_length_discount_q16: 4_096,
    incomplete_code_penalty_q16: 131_072,
    beam_width: 48,
};
