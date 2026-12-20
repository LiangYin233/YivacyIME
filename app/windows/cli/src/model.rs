use clap::Subcommand;
use std::path::PathBuf;
use yivacy_host::DataRoot;
use yivacy_lm::validate_octagram_bytes;
use yivacy_types::ErrorCode;

/// Octagram model commands.
#[derive(Subcommand)]
pub(super) enum ModelCommand {
    /// Validate and replace the installed `.gram` model in the data directory.
    Import {
        source: PathBuf,
        #[arg(long)]
        data_dir: PathBuf,
    },
}

pub(super) fn run_model(command: ModelCommand) -> i32 {
    let ModelCommand::Import { source, data_dir } = command;
    let source = source.as_path();
    let Ok(root) = DataRoot::from_path(&data_dir) else {
        eprintln!("model import requires an absolute data directory");
        return 2;
    };
    let name = source
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.trim().is_empty() && name.chars().count() <= 256)
        .unwrap_or_else(|| "Octagram model".to_owned());
    let metadata = yivacy_host::OctagramMetadata { name };
    let staged = match std::fs::File::open(source)
        .and_then(|file| root.stage_octagram_model(file, &metadata))
    {
        Ok(staged) => staged,
        Err(_) => {
            eprintln!("Octagram model could not be staged in the data directory");
            return 4;
        }
    };
    let validate_result = std::fs::read(staged.payload_path())
        .map_err(|_| yivacy_types::YivacyError::new(ErrorCode::Io))
        .and_then(|bytes| validate_octagram_bytes(&bytes));
    if let Err(error) = validate_result {
        eprintln!(
            "Octagram model validation failed for {} ({})",
            source.display(),
            error.code().as_u32()
        );
        return if error.code() == ErrorCode::Io { 4 } else { 3 };
    }
    let mut transaction = root.transaction();
    if transaction.replace_octagram_model(staged).is_err() {
        eprintln!("Octagram model could not be published");
        return 4;
    }
    println!("imported Octagram model {:?} and enabled it", metadata.name);
    0
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(model);
}
