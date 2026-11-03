//! Discovery and validation of installed dictionaries and Octagram models.

use crate::error::UiError;
#[cfg(not(test))]
use crate::settings::lifecycle::engine_server_path;
use crate::settings::{DictionaryItem, DictionaryMetadata, OctagramMetadata, OctagramModelItem};
use std::path::Path;
use yivacy_host::{DataRoot, PRESET_DICTIONARY_ID};

pub(crate) fn import_file_name<'a>(
    path: &'a Path,
    extension: &str,
    error: &str,
) -> Result<&'a str, UiError> {
    path.file_name()
        .and_then(|name| name.to_str())
        .filter(|_| {
            path.extension()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.eq_ignore_ascii_case(extension))
        })
        .ok_or_else(|| UiError::new(error))
}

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
        let Ok(pack) = root.dictionary_pack(id) else {
            continue;
        };
        let (entries, hash) = match yivacy_host::files::sha256_file(&pack) {
            Ok(hash) => match yivacy_dict::pack::load_file(&pack) {
                Ok(dictionary) => (
                    u64::try_from(dictionary.candidate_count()).unwrap_or(u64::MAX),
                    format!("sha256: {}…", &hash[..12]),
                ),
                Err(_) => (0, "无法验证".to_owned()),
            },
            Err(_) => (0, "文件不可用".to_owned()),
        };
        let mut item = DictionaryItem {
            id: id.to_owned(),
            name: id.trim_start_matches("import-").to_owned(),
            entries,
            hash,
            license: if id == PRESET_DICTIONARY_ID {
                "随应用安装".to_owned()
            } else {
                "待确认".to_owned()
            },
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
        let metadata = std::fs::metadata(&model_path).ok();
        let name = root
            .octagram_model_metadata(id)
            .ok()
            .and_then(|metadata_path| std::fs::read(metadata_path).ok())
            .and_then(|bytes| serde_json::from_slice::<OctagramMetadata>(&bytes).ok())
            .map(|metadata| metadata.name)
            .filter(|name| !name.trim().is_empty())
            .unwrap_or_else(|| id.trim_start_matches("import-").to_owned());
        models.push(OctagramModelItem {
            id: id.to_owned(),
            name,
            bytes: metadata.map_or(0, |metadata| metadata.len()),
            enabled: active_id == Some(id),
        });
    }
    models.sort_by(|left, right| left.id.cmp(&right.id));
    models
}

pub(crate) fn imported_dictionary_is_valid(root: &DataRoot, id: &str) -> bool {
    let Ok(pack) = root.dictionary_pack(id) else {
        return false;
    };
    yivacy_dict::pack::load_file(&pack).is_ok()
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
