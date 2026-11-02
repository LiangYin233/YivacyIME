//! Stable inventory and manifest fields shared by runtime producers and consumers.

use serde::{Deserialize, Serialize};

pub const PRODUCT_NAME: &str = "Yivacy IME";
pub const MANIFEST_FILE: &str = "manifest.json";
pub const DEFAULT_RUNTIME_CONFIG_NAME: &str = "config.default.json";
pub const DEFAULT_DICTIONARY_PACK_PATH: &str = "assets/dictionaries/import-yivacyime/yivacyime.yvp";
pub const DEFAULT_DICTIONARY_LICENSES_PATH: &str = "assets/dictionaries/import-yivacyime/LICENSES";
pub const DEFAULT_DICTIONARY_METADATA_PATH: &str =
    "assets/dictionaries/import-yivacyime/metadata.json";
pub const DEFAULT_EMOJI_PATH: &str = "assets/extensions/emoji.json";

pub const REQUIRED_FILES: [&str; 14] = [
    "installer.exe",
    "yivacy-server.exe",
    DEFAULT_DICTIONARY_PACK_PATH,
    DEFAULT_DICTIONARY_LICENSES_PATH,
    DEFAULT_DICTIONARY_METADATA_PATH,
    "yivacy_tsf.dll",
    "yivacy-ui.exe",
    "yivacy.exe",
    DEFAULT_RUNTIME_CONFIG_NAME,
    "assets/logo.ico",
    "assets/yivacy-zh.ico",
    "assets/yivacy-en.ico",
    DEFAULT_EMOJI_PATH,
    "assets/extensions/LICENSES",
];

/// Runtime consumers read the inventory; build provenance stays in the outer manifest.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PackageManifest {
    pub product: String,
    pub files: Vec<PackageFile>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct PackageFile {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}
