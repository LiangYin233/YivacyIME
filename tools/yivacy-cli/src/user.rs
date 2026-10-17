use std::path::Path;
use yivacy_types::ErrorCode;
use yivacy_user::LearningStore;

pub(super) fn export_user_data(database: &Path, output: &Path) -> i32 {
    let store = match LearningStore::open(database) {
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
    let temporary = output.with_extension("json.tmp");
    if std::fs::write(&temporary, &bytes).is_err() || std::fs::rename(&temporary, output).is_err() {
        let _ = std::fs::remove_file(&temporary);
        eprintln!("user data export could not be written");
        return 4;
    }
    println!("exported user data to {}", output.display());
    0
}

pub(super) fn import_user_data(database: &Path, input: &Path) -> i32 {
    let bytes = match std::fs::read(input) {
        Ok(bytes) => bytes,
        Err(_) => {
            eprintln!("user data import could not be read");
            return 4;
        }
    };
    let store = match LearningStore::open(database) {
        Ok(store) => store,
        Err(error) => {
            eprintln!("user data open failed ({})", error.code().as_u32());
            return 4;
        }
    };
    if let Err(error) = store.import_json(&bytes) {
        eprintln!("user data import failed ({})", error.code().as_u32());
        return if matches!(error.code(), ErrorCode::Parse | ErrorCode::UnsupportedPack) {
            3
        } else {
            4
        };
    }
    println!("imported user data");
    0
}
