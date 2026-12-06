//! Coordinates dictionary file conversion and the live learning-store transfer.

use crate::{engine_client::exchange_user_dictionary_transfer, error::UiError};
use std::path::{Path, PathBuf};
use yivacy_host::{DataRoot, StagedResource, USER_DICTIONARY_TRANSFER_FILE};
use yivacy_ipc::engine::{EngineRequest, EngineResponse, UserDictionaryImportReport};

pub(super) fn import_dictionary(
    root: &DataRoot,
    source: &Path,
) -> Result<UserDictionaryImportReport, UiError> {
    let (_stage, name, payload) = stage_transfer(root, source)?;
    run_converter("parse-dictionary", source, &payload)?;
    exchange_user_dictionary_transfer(
        &EngineRequest::UserDictionaryImport { stage: name },
        |response| match response {
            EngineResponse::UserDictionaryImported(report) => Some(report),
            _ => None,
        },
    )
}

pub(super) fn export_dictionary(root: &DataRoot, target: &Path) -> Result<u64, UiError> {
    let (_stage, name, payload) = stage_transfer(root, target)?;
    exchange_user_dictionary_transfer(
        &EngineRequest::UserDictionaryExport { stage: name },
        |response| (response == EngineResponse::Ack).then_some(()),
    )?;
    let stdout = run_converter("render-dictionary", &payload, target)?;
    std::str::from_utf8(&stdout)
        .ok()
        .and_then(|text| text.trim().parse().ok())
        .ok_or_else(|| UiError::new("user_dictionary_export_failed"))
}

fn stage_transfer(
    root: &DataRoot,
    path: &Path,
) -> Result<(StagedResource, String, PathBuf), UiError> {
    let valid = path
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.to_ascii_lowercase()
                .ends_with(DataRoot::DICTIONARY_SOURCE_SUFFIX)
        });
    if !valid {
        return Err(UiError::new("user_dictionary_invalid_suffix"));
    }
    let error = || UiError::new("user_dictionary_stage_failed");
    let stage = root.stage_resource().map_err(|_| error())?;
    let name = stage
        .directory()
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .ok_or_else(error)?;
    let payload = stage.directory().join(USER_DICTIONARY_TRANSFER_FILE);
    Ok((stage, name, payload))
}

fn run_converter(command: &str, input: &Path, output: &Path) -> Result<Vec<u8>, UiError> {
    let invalid = "user_dictionary_invalid_source";
    let failure = if command == "parse-dictionary" {
        "user_dictionary_read_failed"
    } else {
        "user_dictionary_export_failed"
    };
    let cli = super::lifecycle::cli_path()?;
    let result = yivacy_host::process::hidden_command(&cli)
        .args(["user", command])
        .arg(input)
        .arg(output)
        .output()
        .map_err(|_| UiError::new(failure))?;
    match result.status.code() {
        Some(0) => Ok(result.stdout),
        Some(3) => Err(UiError::new(invalid)),
        _ => Err(UiError::new(failure)),
    }
}
