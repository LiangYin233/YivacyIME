use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const RUNTIME_CONFIG_VERSION: u16 = 1;

pub fn root() -> PathBuf {
    std::env::var_os("YIVACY_DATA_DIR")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("LOCALAPPDATA").map(|root| PathBuf::from(root).join("YivacyIME"))
        })
        .unwrap_or_else(|| std::env::temp_dir().join("YivacyIME"))
}

pub fn ensure_layout(root: &Path) -> std::io::Result<()> {
    for name in [
        "config",
        "runtime",
        "profiles",
        "dictionaries",
        "logs",
        "tmp",
    ] {
        std::fs::create_dir_all(root.join(name))?;
    }
    Ok(())
}

pub fn logs_dir(root: &Path) -> PathBuf {
    root.join("logs")
}

#[derive(Clone, Debug, Deserialize)]
pub struct LoadedRuntimeConfig {
    pub generation: u64,
    pub dictionary_ids: Vec<String>,
}

pub fn read_runtime_config(root: &Path) -> std::io::Result<Option<LoadedRuntimeConfig>> {
    let path = root.join("runtime").join("desired.json");
    if !path.is_file() {
        return Ok(None);
    }
    let bytes = std::fs::read(path)?;
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(std::io::Error::other)
}
#[derive(Serialize)]
pub struct RuntimeConfig<'a> {
    pub protocol_version: u16,
    pub generation: u64,
    pub profile_id: &'a str,
    pub dictionary_ids: &'a [String],
    pub learning_enabled: bool,
    pub log_level: &'a str,
}

pub fn write_runtime_config(root: &Path, config: &RuntimeConfig<'_>) -> std::io::Result<()> {
    let path = root.join("runtime").join("desired.json");
    let temp = root
        .join("tmp")
        .join(format!("desired-{}.tmp", std::process::id()));
    std::fs::write(
        &temp,
        serde_json::to_vec_pretty(config).map_err(std::io::Error::other)?,
    )?;
    std::fs::rename(temp, path)
}
