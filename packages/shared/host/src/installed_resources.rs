//! Bundled defaults shared by installation and settings recovery.

use crate::{files, DataTransaction};
use std::io;

/// A dictionary source prepared by the caller, which owns the parser.
///
/// `yivacy-host` is linked into the TSF host, so it never depends on the Rime
/// importer or image crates. The source is written here; the cache is compiled
/// from the installed directory afterwards.
pub struct DictionaryBundle {
    pub source_name: String,
    pub source: Vec<u8>,
}

pub struct InstalledResources {
    dictionary: DictionaryBundle,
    emoji: Vec<u8>,
}

impl InstalledResources {
    pub fn new(dictionary: DictionaryBundle, emoji: Vec<u8>) -> Self {
        Self { dictionary, emoji }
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
        root.write_dictionary_source(&self.dictionary.source_name, &self.dictionary.source)
            .map_err(io::Error::other)?;
        files::atomic_copy_bytes_if_absent(&root.emoji_overrides_path(), &self.emoji)?;
        Ok(())
    }
}
