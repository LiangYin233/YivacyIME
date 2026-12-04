//! Read-only language models for the portable engine: the Octagram collocation
//! grammar and the neural sentence reranker.
//!
//! Both models are trained elsewhere and only ever read here. The crate owns
//! loading, validation, caching and scoring, and knows nothing about the
//! decoder's own candidate and path types.

mod octagram;
mod reranker;

pub use octagram::{
    encode_unicode, validate_octagram_file, OctagramContextCache, OctagramModel,
    OctagramScoringContextKey, PreparedOctagramContext, PreparedOctagramWord,
    OCTAGRAM_CONTEXT_CHARS,
};
pub use reranker::{
    NeuralReranker, NeuralRerankerPaths, RERANKER_CONTEXT_CHARS, RERANKER_ONNX_FILE,
    RERANKER_TOKENIZER_FILE, RERANKER_WEIGHTS_FILE,
};
