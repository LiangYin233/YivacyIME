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
    encode_unicode, validate_octagram_bytes, CollocationUpperQ16, OctagramContextCache,
    OctagramModel, OctagramScoringContextKey, PreparedOctagramContext, PreparedOctagramWord,
    OCTAGRAM_CONTEXT_CHARS,
};
pub use prediction::{NextPrediction, NextPredictionSources};
pub use reranker::{
    with_cancellation_token, CharLogitsCache, CharPrediction, LinearEosPolicy, NeuralReranker,
    RerankCandidate, TextScoringContext, RERANKER_CONTEXT_CHARS, RERANKER_MAX_SEQUENCE_LENGTH,
};

#[cfg(feature = "evaluation-diagnostics")]
pub mod diagnostics;
