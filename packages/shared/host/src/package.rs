//! Stable inventory and manifest fields shared by runtime producers and consumers.

use serde::{Deserialize, Serialize};

pub const PRODUCT_NAME: &str = "Yivacy IME";
pub const MANIFEST_FILE: &str = "manifest.json";
pub const DEFAULT_RUNTIME_CONFIG_NAME: &str = "config.default.json";
pub const DEFAULT_EMOJI_PATH: &str = "assets/extensions/emoji.json";
pub const DEFAULT_SYMBOL_PATH: &str = "assets/extensions/symbol.json";

pub const REQUIRED_FILES: [&str; 12] = [
    "yivacy-server.exe",
    "yivacy_tsf.dll",
    "yivacy_tsf_x86.dll",
    "yivacy-ui.exe",
    "yivacy.exe",
    DEFAULT_RUNTIME_CONFIG_NAME,
    "assets/logo.ico",
    "assets/yivacy-zh.ico",
    "assets/yivacy-en.ico",
    DEFAULT_EMOJI_PATH,
    DEFAULT_SYMBOL_PATH,
    "assets/extensions/LICENSES",
];

/// One manifest row for a staged runtime file.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PackageFile {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}
