//! Stable inventory and manifest fields shared by runtime producers and consumers.

use serde::{Deserialize, Serialize};

pub const PRODUCT_NAME: &str = "Yivacy IME";
pub const MANIFEST_FILE: &str = "manifest.json";
pub const DEFAULT_RUNTIME_CONFIG_NAME: &str = "config.default.json";
pub const DEFAULT_EMOJI_PATH: &str = "assets/extensions/emoji.json";
pub const DEFAULT_SYMBOL_PATH: &str = "assets/extensions/symbol.json";
pub const ONNXRUNTIME_DLL_NAME: &str = "onnxruntime.dll";
pub const DEFAULT_RERANKER_DIR: &str = "assets/reranker";
pub const DEFAULT_RERANKER_ONNX_PATH: &str = "assets/reranker/yivacyime_lm_v2.int8.onnx";
pub const DEFAULT_RERANKER_TOKENIZER_PATH: &str = "assets/reranker/tokenizer.json";
pub const DEFAULT_RERANKER_WEIGHTS_PATH: &str = "assets/reranker/reranker.json";
pub const DEFAULT_RERANKER_LICENSES_PATH: &str = "assets/reranker/LICENSES";

pub const REQUIRED_FILES: [&str; 17] = [
    "yivacy-server.exe",
    "yivacy_tsf.dll",
    "yivacy_tsf_x86.dll",
    "yivacy-ui.exe",
    "yivacy.exe",
    ONNXRUNTIME_DLL_NAME,
    DEFAULT_RUNTIME_CONFIG_NAME,
    "assets/logo.ico",
    "assets/yivacy-zh.ico",
    "assets/yivacy-en.ico",
    DEFAULT_EMOJI_PATH,
    DEFAULT_SYMBOL_PATH,
    "assets/extensions/LICENSES",
    DEFAULT_RERANKER_ONNX_PATH,
    DEFAULT_RERANKER_TOKENIZER_PATH,
    DEFAULT_RERANKER_WEIGHTS_PATH,
    DEFAULT_RERANKER_LICENSES_PATH,
];

/// One manifest row for a staged runtime file.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PackageFile {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}
