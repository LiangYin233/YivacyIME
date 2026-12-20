//! Bundled defaults and dictionary build manifests shared across host tools and UI.

use crate::{files, package, DataTransaction};
use std::io;
use std::path::Path;

pub struct InstalledResources {
    emoji: Vec<u8>,
    symbol: Vec<u8>,
}

impl InstalledResources {
    /// Loads bundled emoji and symbol defaults from a staged or installed directory.
    pub fn load_from_package(program_dir: &Path) -> io::Result<Self> {
        let read_bundled = |relative: &str, label: &str| {
            std::fs::read(program_dir.join(relative)).map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("could not read {label} {relative}: {error}"),
                )
            })
        };
        let emoji = read_bundled(package::DEFAULT_EMOJI_PATH, "bundled emoji overrides")?;
        let symbol = read_bundled(package::DEFAULT_SYMBOL_PATH, "bundled symbol overrides")?;
        Ok(Self { emoji, symbol })
    }

    /// Writes the bundled sources and keeps a usable user configuration.
    pub fn install(&self, root: &mut DataTransaction<'_>) -> io::Result<()> {
        self.install_resources(root)?;
        if !matches!(root.read_runtime_config(), Ok(Some(_))) {
            root.reset_installed_runtime_config()
                .map_err(io::Error::other)?;
        }
        Ok(())
    }

    /// Recreates every bundled resource and resets the configuration.
    pub fn restore(&self, root: &mut DataTransaction<'_>) -> io::Result<()> {
        self.install_resources(root)?;
        root.reset_installed_runtime_config()
            .map_err(io::Error::other)
    }

    fn install_resources(&self, root: &mut DataTransaction<'_>) -> io::Result<()> {
        root.ensure_layout()
            .map_err(|_| io::Error::other("could not create data layout"))?;
        files::atomic_copy_bytes_if_absent(&root.emoji_overrides_path(), &self.emoji)?;
        files::atomic_copy_bytes_if_absent(&root.symbol_overrides_path(), &self.symbol)?;
        Ok(())
    }
}
