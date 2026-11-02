//! Verified bundled defaults shared by installation and settings recovery.

use crate::{files, installed_runtime_config, DataRoot, PRESET_DICTIONARY_ID};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{io, path::Path};

const PACK: &str = "assets/dictionaries/import-yivacyime/yivacyime.yvp";
const METADATA: &str = "assets/dictionaries/import-yivacyime/metadata.json";
const EMOJI: &str = "assets/extensions/emoji.json";

pub struct InstalledResources {
    dictionary: Vec<u8>,
    metadata: Vec<u8>,
    emoji: Vec<u8>,
}

impl InstalledResources {
    /// Reads every required resource before a caller clears any user data.
    pub fn prepare(program: &Path) -> io::Result<Self> {
        #[derive(Deserialize)]
        struct Manifest {
            product: String,
            files: Vec<Entry>,
        }
        #[derive(Deserialize)]
        struct Entry {
            path: String,
            bytes: u64,
            sha256: String,
        }
        let program = program.canonicalize()?;
        let manifest: Manifest =
            serde_json::from_slice(&std::fs::read(program.join("manifest.json"))?)?;
        if manifest.product != "Yivacy IME" {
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
            let hash = Sha256::digest(&bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>();
            if bytes.len() as u64 != entry.bytes || hash != entry.sha256 {
                return Err(io::Error::other(format!(
                    "bundled resource verification failed: {name}"
                )));
            }
            Ok(bytes)
        };
        Ok(Self {
            dictionary: read(PACK)?,
            metadata: read(METADATA)?,
            emoji: read(EMOJI)?,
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
