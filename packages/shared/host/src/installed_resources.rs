//! Bundled defaults shared by installation and settings recovery.

use crate::package::{
    DEFAULT_DICTIONARY_METADATA_PATH, DEFAULT_DICTIONARY_PACK_PATH, DEFAULT_EMOJI_PATH,
};
use crate::{files, DataRoot, DataTransaction, PRESET_DICTIONARY_ID};
use std::{io, path::Path};

pub struct InstalledResources {
    dictionary: Vec<u8>,
    metadata: Vec<u8>,
    emoji: Vec<u8>,
}

impl InstalledResources {
    /// Reads every required resource before a caller clears any user data.
    pub fn prepare(program: &Path) -> io::Result<Self> {
        Ok(Self {
            dictionary: std::fs::read(program.join(DEFAULT_DICTIONARY_PACK_PATH))?,
            metadata: std::fs::read(program.join(DEFAULT_DICTIONARY_METADATA_PATH))?,
            emoji: std::fs::read(program.join(DEFAULT_EMOJI_PATH))?,
        })
    }

    pub fn dictionary_bytes(&self) -> &[u8] {
        &self.dictionary
    }

    pub fn install(&self, root: &mut DataTransaction<'_>) -> io::Result<()> {
        self.install_resources(root)?;
        if !root.desired_config_path().exists() {
            root.reset_installed_runtime_config()
                .map_err(io::Error::other)?;
        }
        Ok(())
    }

    pub fn restore(&self, root: &mut DataTransaction<'_>) -> io::Result<()> {
        self.install_resources(root)?;
        root.reset_installed_runtime_config()
            .map_err(io::Error::other)?;
        Ok(())
    }

    fn install_resources(&self, root: &mut DataTransaction<'_>) -> io::Result<()> {
        root.ensure_layout()
            .map_err(|_| io::Error::other("could not create data layout"))?;
        let dictionary = root
            .dictionary_pack(PRESET_DICTIONARY_ID)
            .map_err(|_| io::Error::other("invalid preset path"))?;
        files::write_atomic(&dictionary, &self.dictionary)?;
        files::atomic_copy_bytes_if_absent(
            &dictionary.with_file_name(DataRoot::RESOURCE_METADATA),
            &self.metadata,
        )?;
        files::atomic_copy_bytes_if_absent(&root.emoji_overrides_path(), &self.emoji)?;
        Ok(())
    }
}
