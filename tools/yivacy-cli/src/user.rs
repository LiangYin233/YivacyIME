use clap::Subcommand;
use std::path::{Path, PathBuf};
use yivacy_types::ErrorCode;
use yivacy_user::LearningStore;

/// Offline user learning data commands.
#[derive(Subcommand)]
pub(super) enum UserCommand {
    /// Write the learning database to a JSON file.
    Export { database: PathBuf, output: PathBuf },
    /// Merge a JSON export into the learning database.
    Import { database: PathBuf, input: PathBuf },
}

pub(super) fn run_user(command: UserCommand) -> i32 {
    match command {
        UserCommand::Export { database, output } => export_user_data(&database, &output),
        UserCommand::Import { database, input } => import_user_data(&database, &input),
    }
}

fn export_user_data(database: &Path, output: &Path) -> i32 {
    if engine_running() {
        eprintln!("an engine is running; use the settings window to export user data");
        return 4;
    }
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
    if crate::host_file::write_atomic(output, &bytes).is_err() {
        eprintln!("user data export could not be written");
        return 4;
    }
    println!("exported user data to {}", output.display());
    0
}

fn import_user_data(database: &Path, input: &Path) -> i32 {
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
    let store = match LearningStore::open(database) {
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
    yivacy_winpipe::engine::probe_ready("yivacy-cli", Duration::from_millis(500))
}

#[cfg(not(windows))]
fn engine_running() -> bool {
    false
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(user);
}
