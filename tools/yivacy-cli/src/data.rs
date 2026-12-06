use clap::Subcommand;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;
use yivacy_host::{DataRoot, DataTransaction, InstalledResources};
use yivacy_rime_import::{build_sources, BuildOptions};

const LOCK_RETRY_ATTEMPTS: usize = 15;
const LOCK_RETRY_DELAY: Duration = Duration::from_millis(50);

/// Product data initialization and cleanup commands.
#[derive(Subcommand)]
pub(super) enum DataCommand {
    /// Install bundled defaults into the data directory and build the dictionary image.
    Init {
        /// Program directory containing bundled `assets/` and `config.default.json` (defaults to executable directory).
        #[arg(long)]
        program_dir: Option<PathBuf>,
        /// Override data directory (defaults to `YIVACY_DATA_DIR` or `%LOCALAPPDATA%\YivacyIME`).
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// Clear existing data directory contents before installing defaults.
        #[arg(long)]
        clear: bool,
    },
    /// Safely clear contents of the data directory without removing protected roots.
    Clear {
        /// Override data directory (defaults to `YIVACY_DATA_DIR` or `%LOCALAPPDATA%\YivacyIME`).
        #[arg(long)]
        data_dir: Option<PathBuf>,
        /// Additional directories that must never lie inside the cleared data directory.
        #[arg(long = "protect")]
        protect: Vec<PathBuf>,
    },
}

pub(super) fn run_data(command: DataCommand) -> i32 {
    let result = match command {
        DataCommand::Init {
            program_dir,
            data_dir,
            clear,
        } => init_data(program_dir.as_deref(), data_dir.as_deref(), clear),
        DataCommand::Clear { data_dir, protect } => clear_command(data_dir.as_deref(), &protect),
    };
    match result {
        Ok(()) => 0,
        Err((code, message)) => {
            eprintln!("{message}");
            code
        }
    }
}

fn default_program_dir() -> Result<PathBuf, (i32, String)> {
    let exe = std::env::current_exe()
        .map_err(|error| (4, format!("could not resolve executable path: {error}")))?;
    let parent = exe
        .parent()
        .ok_or_else(|| (4, "executable has no parent directory".to_owned()))?;
    Ok(parent.to_path_buf())
}

fn open_data_root(data_dir: Option<&Path>) -> Result<DataRoot, (i32, String)> {
    let path = match data_dir {
        Some(path) => path.to_path_buf(),
        None => yivacy_host::default_data_dir(),
    };
    DataRoot::from_path(&path).map_err(|error| {
        (
            2,
            format!("invalid data directory {}: {error:?}", path.display()),
        )
    })
}

fn init_data(
    program_dir: Option<&Path>,
    data_dir: Option<&Path>,
    clear: bool,
) -> Result<(), (i32, String)> {
    let program_dir = match program_dir {
        Some(path) => path.to_path_buf(),
        None => default_program_dir()?,
    };
    let resources = InstalledResources::load_from_package(&program_dir).map_err(|error| {
        (
            4,
            format!(
                "could not load bundled resources from {}: {error}",
                program_dir.display()
            ),
        )
    })?;
    let data = open_data_root(data_dir)?;
    let mut transaction = data.transaction();
    if clear {
        clear_data_step(&mut transaction, &[program_dir])?;
    }
    resources
        .install(&mut transaction)
        .map_err(|error| (4, format!("could not install default resources: {error}")))?;

    let dictionary_dir = data.dictionary_dir();
    let loaded_sources =
        yivacy_host::files::read_dictionary_sources(&dictionary_dir).map_err(|error| {
            (
                4,
                format!(
                    "failed to read dictionary sources under {}: {error}",
                    dictionary_dir.display()
                ),
            )
        })?;
    let inputs = yivacy_host::files::dictionary_source_inputs(&loaded_sources);
    let report = build_sources(inputs, BuildOptions::default()).map_err(|error| {
        (
            3,
            format!(
                "dictionary build failed for {} (error {})",
                dictionary_dir.display(),
                error.code().as_u32()
            ),
        )
    })?;
    if report.error_count != 0 {
        return Err((3, "bundled dictionary contains invalid entries".to_owned()));
    }
    let manifest = serde_json::to_vec_pretty(&report.manifest).map_err(|error| {
        (
            3,
            format!("could not serialize dictionary manifest: {error}"),
        )
    })?;
    transaction
        .write_dictionary_build(report.dictionary.to_image_bytes(), &manifest)
        .map_err(|error| (4, format!("could not write dictionary build: {error:?}")))?;
    println!(
        "initialized data directory {} ({} dictionary rows)",
        data.path().display(),
        report.manifest.total_rows
    );
    Ok(())
}

fn clear_command(data_dir: Option<&Path>, protect: &[PathBuf]) -> Result<(), (i32, String)> {
    let data = open_data_root(data_dir)?;
    let mut protected = protect.to_vec();
    if let Ok(program_dir) = default_program_dir() {
        protected.push(program_dir);
    }
    let mut transaction = data.transaction();
    clear_data_step(&mut transaction, &protected)?;
    println!("cleared data directory {}", data.path().display());
    Ok(())
}

fn clear_data_step(
    transaction: &mut DataTransaction<'_>,
    protected_roots: &[PathBuf],
) -> Result<(), (i32, String)> {
    clear_data_contents(transaction, protected_roots).map_err(|error| {
        let code = if error.kind() == io::ErrorKind::InvalidData {
            2
        } else {
            4
        };
        (code, format!("could not clear data directory: {error}"))
    })
}

/// Clears a validated data root while preserving protected directories and host roots.
fn clear_data_contents(
    root: &mut DataTransaction<'_>,
    protected_roots: &[PathBuf],
) -> io::Result<()> {
    if let Some(data_path) = validate_data_clear_path(root, protected_roots)? {
        clear_directory_contents(&data_path, &data_path)?;
    }
    Ok(())
}

fn validate_data_clear_path(
    root: &DataRoot,
    protected_roots: &[PathBuf],
) -> io::Result<Option<PathBuf>> {
    let data_path = resolve_absolute(root.path())?;
    let mut protected = protected_roots
        .iter()
        .map(|path| resolve_absolute(path))
        .collect::<io::Result<Vec<_>>>()?;
    protected.sort();
    protected.dedup();

    if data_path.parent().is_none() {
        return Err(invalid_path(
            &data_path,
            "refusing to clear a filesystem root",
        ));
    }
    for variable in ["USERPROFILE", "HOME", "LOCALAPPDATA"] {
        if let Some(path) = std::env::var_os(variable) {
            let protected_env = resolve_absolute(Path::new(&path))?;
            if protected_env.starts_with(&data_path) {
                return Err(invalid_path(
                    &data_path,
                    &format!("refusing to clear the {variable} root or its ancestors"),
                ));
            }
        }
    }
    if protected.iter().any(|path| path.starts_with(&data_path)) {
        return Err(invalid_path(
            &data_path,
            "data directory contains a protected program directory",
        ));
    }
    match std::fs::metadata(&data_path) {
        Ok(metadata) if metadata.is_dir() => Ok(Some(data_path)),
        Ok(_) => Err(invalid_path(&data_path, "data root is not a directory")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(path_error(&data_path, "inspect data directory", error)),
    }
}

fn clear_directory_contents(path: &Path, data_root: &Path) -> io::Result<()> {
    let entries =
        std::fs::read_dir(path).map_err(|error| path_error(path, "read data directory", error))?;
    for entry in entries {
        let entry = entry.map_err(|error| path_error(path, "read data directory entry", error))?;
        let entry_path = entry.path();
        let metadata = std::fs::symlink_metadata(&entry_path)
            .map_err(|error| path_error(&entry_path, "inspect data entry", error))?;
        if is_link_or_reparse_point(&metadata) {
            remove_symlink(&entry_path)?;
        } else if metadata.file_type().is_dir() {
            let real = std::fs::canonicalize(&entry_path)
                .map_err(|error| path_error(&entry_path, "resolve data directory entry", error))?;
            if !real.starts_with(data_root) {
                return Err(invalid_path(
                    &entry_path,
                    "data directory entry resolves outside the confirmed data root",
                ));
            }
            clear_directory_contents(&real, data_root)?;
            retry_on_lock(|| std::fs::remove_dir(&entry_path))
                .map_err(|error| path_error(&entry_path, "remove data directory", error))?;
        } else {
            retry_on_lock(|| std::fs::remove_file(&entry_path))
                .map_err(|error| path_error(&entry_path, "remove data file", error))?;
        }
    }
    Ok(())
}

fn is_link_or_reparse_point(metadata: &std::fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        false
    }
}

fn remove_symlink(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(file_error) => std::fs::remove_dir(path).map_err(|directory_error| {
            path_error(
                path,
                "remove data link",
                format!("{file_error}; {directory_error}"),
            )
        }),
    }
}

fn resolve_absolute(path: &Path) -> io::Result<PathBuf> {
    let absolute = std::path::absolute(path)
        .map_err(|error| path_error(path, "resolve absolute path", error))?;
    let mut existing = absolute.as_path();
    let mut missing = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            break;
        };
        let Some(parent) = existing.parent() else {
            break;
        };
        missing.push(name.to_owned());
        existing = parent;
    }
    let mut resolved = match std::fs::canonicalize(existing) {
        Ok(canonical) => canonical,
        Err(error) if error.kind() == io::ErrorKind::NotFound => existing.to_path_buf(),
        Err(error) => return Err(path_error(existing, "resolve path component", error)),
    };
    for component in missing.into_iter().rev() {
        resolved.push(component);
    }
    Ok(resolved)
}

fn is_transient_lock_error(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        const ERROR_ACCESS_DENIED: i32 = 5;
        const ERROR_SHARING_VIOLATION: i32 = 32;
        const ERROR_LOCK_VIOLATION: i32 = 33;
        if matches!(
            error.raw_os_error(),
            Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION)
        ) {
            return true;
        }
    }
    error.kind() == io::ErrorKind::PermissionDenied
}

fn retry_on_lock<T>(mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    let mut attempt = 0usize;
    loop {
        match operation() {
            Ok(value) => return Ok(value),
            Err(error) if attempt < LOCK_RETRY_ATTEMPTS && is_transient_lock_error(&error) => {
                attempt += 1;
                std::thread::sleep(LOCK_RETRY_DELAY);
            }
            Err(error) => return Err(error),
        }
    }
}

fn path_error(path: &Path, action: &str, error: impl std::fmt::Display) -> io::Error {
    io::Error::other(format!("{action} {} failed: {error}", path.display()))
}

fn invalid_path(path: &Path, reason: &str) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{}: {reason}", path.display()),
    )
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(data);
}
