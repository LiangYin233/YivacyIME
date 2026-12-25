//! Read-only language models for the portable engine: the Octagram collocation
//! grammar, the neural sentence reranker, and next-character prediction.
//!
//! Both models are trained elsewhere and only ever read here. The crate owns
//! loading, validation, caching and scoring, and knows nothing about the
//! decoder's own candidate and path types.

mod octagram;
mod prediction;
mod reranker;

pub use octagram::{
    CollocationUpperQ16, OCTAGRAM_CONTEXT_CHARS, OctagramContextCache, OctagramModel,
    OctagramScoringContextKey, PreparedOctagramContext, PreparedOctagramWord, encode_unicode,
    octagram_defaults, validate_octagram_bytes,
};
pub use prediction::{NextPrediction, NextPredictionSources};
pub use reranker::{
    CharLogitsCache, CharPrediction, LinearEosPolicy, NeuralReranker, RERANKER_CONTEXT_CHARS,
    RERANKER_MAX_SEQUENCE_LENGTH, RerankCandidate, TextScoringContext, with_cancellation_token,
};

#[cfg(feature = "evaluation-diagnostics")]
pub mod diagnostics;
