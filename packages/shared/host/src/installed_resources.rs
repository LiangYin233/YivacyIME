//! Verified bundled defaults shared by installation and settings recovery.

use crate::package::{
    PackageManifest, DEFAULT_DICTIONARY_METADATA_PATH, DEFAULT_DICTIONARY_PACK_PATH,
    DEFAULT_EMOJI_PATH, MANIFEST_FILE, PRODUCT_NAME,
};
use crate::{files, installed_runtime_config, DataRoot, PRESET_DICTIONARY_ID};
use sha2::{Digest, Sha256};
use std::{io, path::Path};

pub struct InstalledResources {
    dictionary: Vec<u8>,
    metadata: Vec<u8>,
    emoji: Vec<u8>,
}

impl InstalledResources {
    /// Reads every required resource before a caller clears any user data.
    pub fn prepare(program: &Path) -> io::Result<Self> {
        let program = program.canonicalize()?;
        let manifest: PackageManifest =
            serde_json::from_slice(&std::fs::read(program.join(MANIFEST_FILE))?)?;
        if manifest.product != PRODUCT_NAME {
            return Err(io::Error::other("invalid installed resource manifest"));
        }
        let read = |name: &str| -> io::Result<Vec<u8>> {
            let entry = manifest
                .files
                .iter()
                .find(|entry| entry.path == name)
                .ok_or_else(|| io::Error::other(format!("missing bundled resource: {name}")))?;
            let path = program.join(name).canonicalize()?;
            if !path.starts_with(&program) {
                return Err(io::Error::other(
                    "bundled resource escapes program directory",
                ));
            }
            let bytes = std::fs::read(path)?;
            let hash = format!("{:x}", Sha256::digest(&bytes));
            if bytes.len() as u64 != entry.bytes || hash != entry.sha256 {
                return Err(io::Error::other(format!(
                    "bundled resource verification failed: {name}"
                )));
            }
            Ok(bytes)
        };
        Ok(Self {
            dictionary: read(DEFAULT_DICTIONARY_PACK_PATH)?,
            metadata: read(DEFAULT_DICTIONARY_METADATA_PATH)?,
            emoji: read(DEFAULT_EMOJI_PATH)?,
        })
    }

    pub fn dictionary_bytes(&self) -> &[u8] {
        &self.dictionary
    }

    pub fn install(&self, root: &DataRoot) -> io::Result<()> {
        root.ensure_layout()
            .map_err(|_| io::Error::other("could not create data layout"))?;
        let dictionary = root
            .dictionary_pack(PRESET_DICTIONARY_ID)
            .map_err(|_| io::Error::other("invalid preset path"))?;
        files::write_atomic(&dictionary, &self.dictionary)?;
        files::atomic_copy_bytes_if_absent(
            &dictionary.with_file_name("metadata.json"),
            &self.metadata,
        )?;
        files::atomic_copy_bytes_if_absent(&root.emoji_overrides_path(), &self.emoji)?;
        if !root.desired_config_path().exists() {
            root.write_runtime_config(&installed_runtime_config())
                .map_err(|error| io::Error::other(format!("{error:?}")))?;
        }
        Ok(())
    }
}
