use std::io;
use std::path::{Path, PathBuf};
use yivacy_host::files::DictionaryBuildError;
use yivacy_host::{DataRoot, DataTransaction, InstalledResources};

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

pub(super) fn init_data(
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
    let report = yivacy_host::files::build_dictionary_directory(&dictionary_dir).map_err(
        |error| match error {
            DictionaryBuildError::Read(error) => (
                4,
                format!(
                    "failed to read dictionary sources under {}: {error}",
                    dictionary_dir.display()
                ),
            ),
            DictionaryBuildError::Build(code) => (
                3,
                format!(
                    "dictionary build failed for {} (error {code})",
                    dictionary_dir.display()
                ),
            ),
        },
    )?;
    if report.error_count != 0 {
        return Err((3, "dictionary sources contain invalid entries".to_owned()));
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

pub(super) fn clear_data(
    data_dir: Option<&Path>,
    protect: &[PathBuf],
) -> Result<(), (i32, String)> {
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
    let Some(data_path) = validate_data_clear_path(root, protected_roots)? else {
        return Ok(());
    };
    let entries = std::fs::read_dir(&data_path)
        .map_err(|error| path_error(&data_path, "read data directory", error))?;
    for entry in entries {
        let entry =
            entry.map_err(|error| path_error(&data_path, "read data directory entry", error))?;
        let entry_path = entry.path();
        let file_type = entry
            .file_type()
            .map_err(|error| path_error(&entry_path, "inspect data entry", error))?;
        if file_type.is_symlink() {
            if let Err(file_error) = std::fs::remove_file(&entry_path) {
                std::fs::remove_dir(&entry_path).map_err(|directory_error| {
                    path_error(
                        &entry_path,
                        "remove data link",
                        format!("{file_error}; {directory_error}"),
                    )
                })?;
            }
        } else if file_type.is_dir() {
            std::fs::remove_dir_all(&entry_path)
                .map_err(|error| path_error(&entry_path, "remove data directory", error))?;
        } else {
            std::fs::remove_file(&entry_path)
                .map_err(|error| path_error(&entry_path, "remove data file", error))?;
        }
    }
    Ok(())
}

fn normalize_path(path: &Path) -> io::Result<PathBuf> {
    match std::fs::canonicalize(path) {
        Ok(canonical) => Ok(canonical),
        Err(error) if error.kind() == io::ErrorKind::NotFound => std::path::absolute(path)
            .map_err(|abs_error| path_error(path, "resolve absolute path", abs_error)),
        Err(error) => Err(path_error(path, "resolve path component", error)),
    }
}

fn validate_data_clear_path(
    root: &DataRoot,
    protected_roots: &[PathBuf],
) -> io::Result<Option<PathBuf>> {
    let data_path = normalize_path(root.path())?;
    let mut protected = protected_roots
        .iter()
        .map(|path| normalize_path(path))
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
            let protected_env = normalize_path(Path::new(&path))?;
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
    crate::maintenance::tests::yivacy_tests!(data);
}
