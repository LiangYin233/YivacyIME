//! Discovery and validation of installed dictionaries and Octagram models.

use crate::error::UiError;
#[cfg(not(test))]
use crate::settings::lifecycle::engine_server_path;
use crate::settings::{DictionaryItem, DictionaryMetadata, OctagramMetadata, OctagramModelItem};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;
use yivacy_host::DataRoot;

pub(crate) fn discover_imported_dictionaries(
    root: &DataRoot,
    enabled_ids: &[String],
) -> Vec<DictionaryItem> {
    let Ok(entries) = std::fs::read_dir(root.dictionaries_dir()) else {
        return Vec::new();
    };
    let mut dictionaries = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let Some(id) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !id.starts_with("import-") {
            continue;
        }
        let pack = path.join("pack.yvp");
        let Ok(contents) = std::fs::read(&pack) else {
            continue;
        };
        let Ok(entries) = yivacy_dict::pack::decode(&contents) else {
            continue;
        };
        let hash = Sha256::digest(&contents)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        let mut item = DictionaryItem {
            id: id.to_owned(),
            name: id.trim_start_matches("import-").to_owned(),
            entries: u64::try_from(entries.candidate_count()).unwrap_or(u64::MAX),
            hash: format!("sha256: {}…", &hash[..12]),
            license: "待确认".to_owned(),
            enabled: enabled_ids.iter().any(|enabled_id| enabled_id == id),
            source: "本地导入".to_owned(),
        };
        if let Some(metadata) = std::fs::read(path.join("metadata.json"))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<DictionaryMetadata>(&bytes).ok())
        {
            item.name = metadata.name;
            item.source = metadata.source;
        }
        dictionaries.push(item);
    }
    dictionaries.sort_by(|left, right| left.id.cmp(&right.id));
    dictionaries
}

pub(crate) fn discover_octagram_models(
    root: &DataRoot,
    active_id: Option<&str>,
) -> Vec<OctagramModelItem> {
    let Ok(entries) = std::fs::read_dir(root.octagram_models_dir()) else {
        return Vec::new();
    };
    let mut models = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        let Some(id) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if !id.starts_with("import-") {
            continue;
        }
        let Ok(model_path) = root.octagram_model(id) else {
            continue;
        };
        if validate_octagram_file(&model_path).is_err() {
            continue;
        }
        let Ok(metadata) = std::fs::metadata(&model_path) else {
            continue;
        };
        let name = root
            .octagram_model_metadata(id)
            .ok()
            .and_then(|metadata_path| std::fs::read(metadata_path).ok())
            .and_then(|bytes| serde_json::from_slice::<OctagramMetadata>(&bytes).ok())
            .map(|metadata| metadata.name)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| id.trim_start_matches("import-").to_owned());
        let Ok(sha256) = sha256_file_hex(&model_path) else {
            continue;
        };
        models.push(OctagramModelItem {
            id: id.to_owned(),
            name,
            bytes: metadata.len(),
            sha256,
            enabled: active_id == Some(id),
        });
    }
    models.sort_by(|left, right| left.id.cmp(&right.id));
    models
}

pub(crate) fn sha256_file_hex(path: &Path) -> Result<String, std::io::Error> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = file.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        hasher.update(&buffer[..count]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

#[cfg(not(test))]
pub(crate) fn validate_octagram_file(path: &Path) -> Result<(), UiError> {
    let server_path = engine_server_path()?;
    let mut command = std::process::Command::new(server_path);
    command.arg("--validate-octagram").arg(path);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let output = command
        .output()
        .map_err(|_| UiError::new("octagram_validator_unavailable"))?;
    if output.status.success() {
        Ok(())
    } else {
        Err(UiError::new("invalid_octagram_model"))
    }
}

#[cfg(test)]
pub(crate) fn validate_octagram_file(path: &Path) -> Result<(), UiError> {
    // Settings tests use a small fixture check so the candidate-window test
    // binary does not link the engine. Production validation runs in
    // yivacy-server through the engine facade.
    let bytes = std::fs::read(path).map_err(|_| UiError::new("invalid_octagram_model"))?;
    const FORMAT: &[u8] = b"Rime::Grammar/1.0";
    if bytes.len() == 52
        && bytes.get(..FORMAT.len()) == Some(FORMAT)
        && bytes.get(36..40) == Some(&2u32.to_le_bytes())
        && bytes.get(40..44) == Some(&4i32.to_le_bytes())
        && bytes.get(44..48) == Some(&0u32.to_le_bytes())
        && bytes.get(48..52) == Some(&1u32.to_le_bytes())
    {
        Ok(())
    } else {
        Err(UiError::new("invalid_octagram_model"))
    }
}
