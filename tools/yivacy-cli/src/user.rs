use std::path::Path;
use yivacy_types::ErrorCode;
use yivacy_user::LearningStore;

pub(super) fn export_user_data(database: &Path, output: &Path) -> i32 {
    let _owner = match yivacy_host::DatabaseOwner::acquire(database) {
        Ok(Some(owner)) => owner,
        _ => {
            eprintln!("the database is owned by a running engine or cannot be locked; use settings to export while the engine is running");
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
    let _owner = match yivacy_host::DatabaseOwner::acquire(database) {
        Ok(Some(owner)) => owner,
        Ok(None) => return merge_online(database, input),
        Err(_) => {
            eprintln!("the database ownership lock could not be acquired");
            return 4;
        }
    };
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

fn merge_online(database: &Path, input: &Path) -> i32 {
    use yivacy_ipc::engine::{
        decode_engine_response, encode_engine_request, EngineRequest, EngineResponse, HelloRequest,
        UserDataMergeRequest, ENGINE_PIPE_NAME,
    };
    use yivacy_winpipe::{
        read_frame_after_idle, read_frame_timeout, write_frame_timeout, PipeStream,
    };
    let timeout = std::time::Duration::from_secs(5);
    let result = (|| -> Result<EngineResponse, String> {
        let mut pipe = PipeStream::connect(ENGINE_PIPE_NAME, timeout)
            .map_err(|_| "database is owned but its engine is unreachable".to_owned())?;
        let hello = encode_engine_request(&EngineRequest::Hello(HelloRequest {
            client_id: format!("cli-merge-{}", std::process::id()),
        }))
        .map_err(|_| "invalid greeting")?;
        write_frame_timeout(&mut pipe, &hello, timeout).map_err(|_| "engine greeting failed")?;
        let hello = read_frame_timeout(&mut pipe, timeout)
            .map_err(|_| "engine greeting failed")?
            .ok_or("engine disconnected")?;
        if !matches!(decode_engine_response(&hello), Ok(EngineResponse::Hello(_))) {
            return Err("engine greeting rejected".into());
        }
        let request = EngineRequest::UserDataMerge(UserDataMergeRequest {
            database_path: yivacy_host::database_identity(database)
                .map_err(|_| "invalid database path")?
                .to_string_lossy()
                .into_owned(),
            input_path: input
                .canonicalize()
                .map_err(|_| "import file could not be resolved")?
                .to_string_lossy()
                .into_owned(),
        });
        let bytes = encode_engine_request(&request).map_err(|_| "invalid import paths")?;
        write_frame_timeout(&mut pipe, &bytes, timeout)
            .map_err(|_| "merge request delivery is unconfirmed")?;
        let response = read_frame_after_idle(&mut pipe, timeout)
            .map_err(|_| "merge result is unconfirmed; reconnect and export or repeat the import")?
            .ok_or("merge result is unconfirmed; engine disconnected")?;
        decode_engine_response(&response).map_err(|_| "invalid merge response".into())
    })();
    match result {
        Ok(EngineResponse::UserDataMerged(report)) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&report).expect("merge report serialization")
            );
            0
        }
        Ok(EngineResponse::Error(error)) => {
            eprintln!("online merge failed ({})", error.code);
            if error.code == ErrorCode::Parse.as_u32() {
                3
            } else {
                4
            }
        }
        Ok(_) => {
            eprintln!("unexpected merge response");
            4
        }
        Err(error) => {
            eprintln!("{error}");
            4
        }
    }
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
