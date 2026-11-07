use std::path::Path;
use yivacy_types::ErrorCode;
use yivacy_user::LearningStore;

pub(super) fn export_user_data(database: &Path, output: &Path) -> i32 {
    if engine_running() {
        eprintln!("an engine is running; use the settings window to export user data");
        return 4;
    }
    let store = match open_offline_store(database) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("user data open failed ({})", error.code().as_u32());
            return 4;
        }
    };
    let bytes = match store.export_json() {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("user data export failed ({})", error.code().as_u32());
            return 4;
        }
    };
    if crate::host_file::write_atomic(output, &bytes).is_err() {
        eprintln!("user data export could not be written");
        return 4;
    }
    println!("exported user data to {}", output.display());
    0
}

pub(super) fn import_user_data(database: &Path, input: &Path) -> i32 {
    if engine_running() {
        eprintln!("an engine is running; stop it before importing user data");
        return 4;
    }
    let bytes = match std::fs::read(input) {
        Ok(bytes) => bytes,
        Err(_) => {
            eprintln!("user data import could not be read");
            return 4;
        }
    };
    let store = match open_offline_store(database) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("user data open failed ({})", error.code().as_u32());
            return 4;
        }
    };
    let report = match store.merge_json(&bytes) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("user data import failed ({})", error.code().as_u32());
            return if matches!(error.code(), ErrorCode::Parse | ErrorCode::UnsupportedPack) {
                3
            } else {
                4
            };
        }
    };
    println!(
        "{}",
        serde_json::to_string_pretty(&report).expect("merge report serialization")
    );
    0
}

#[cfg(windows)]
fn engine_running() -> bool {
    use std::time::Duration;
    yivacy_tsf::engine_client::EngineClient::start("yivacy-cli")
        .map(|client| client.wait_connected(Duration::from_millis(500)))
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn engine_running() -> bool {
    false
}

fn open_offline_store(database: &Path) -> Result<LearningStore, yivacy_types::YivacyError> {
    use yivacy_types::YivacyError;
    let identity =
        yivacy_host::database_identity(database).map_err(|_| YivacyError::new(ErrorCode::Io))?;
    let root = yivacy_host::DataRoot::from_path(
        identity
            .parent()
            .ok_or_else(|| YivacyError::new(ErrorCode::InvalidInput))?,
    )
    .map_err(|_| YivacyError::new(ErrorCode::InvalidInput))?;
    let parameters = root
        .read_engine_parameters()
        .map_err(|_| YivacyError::new(ErrorCode::Parse))?
        .unwrap_or_default();
    LearningStore::open_with_parameters(database, parameters.learning)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    tests!(user);
}
