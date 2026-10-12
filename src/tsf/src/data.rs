use std::path::{Path, PathBuf};

pub fn root() -> PathBuf {
    crate::host_data::default_data_dir()
}

pub fn ensure_layout(root: &Path) -> std::io::Result<()> {
    for name in ["profiles", "dictionaries", "logs", "tmp"] {
        std::fs::create_dir_all(root.join(name))?;
    }
    Ok(())
}

pub fn logs_dir(root: &Path) -> PathBuf {
    root.join("logs")
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(data);
}
