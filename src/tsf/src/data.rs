use std::path::{Path, PathBuf};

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
