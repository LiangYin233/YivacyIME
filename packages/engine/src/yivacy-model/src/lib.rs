//! Candidate refresh for the portable engine: segmentation, recall, decoding,
//! scoring and final ranking behind one entry point.

mod analysis;
mod beam;
mod learned;
mod octagram;
mod ranking;
mod recall;
mod refresh;
mod reranker;
mod scoring;
mod timings;
mod weights;

pub use analysis::SegmentationAnalysis;
pub use beam::{BeamPrefixCache, BeamStageTimings};
pub use octagram::{validate_octagram_file, OctagramModel, OCTAGRAM_CONTEXT_CHARS};
pub use refresh::{
    refresh, CandidateInput, CandidateOutput, CandidateTextProjection, RefreshedCandidate,
};
pub use reranker::{
    NeuralReranker, NeuralRerankerPaths, RERANKER_CONTEXT_CHARS, RERANKER_ONNX_FILE,
    RERANKER_TOKENIZER_FILE, RERANKER_WEIGHTS_FILE,
};
pub use timings::CandidateStageTimings;
