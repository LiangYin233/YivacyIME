//! Verified package payload handling and installer-owned resource operations.

use std::ffi::OsString;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
pub(crate) use yivacy_host::package::REQUIRED_FILES;
use yivacy_host::package::{PackageFile, PackageManifest, MANIFEST_FILE, PRODUCT_NAME};
use yivacy_host::{files as host_files, DataRoot, DataTransaction};

const PENDING_DELETE_DIR: &str = ".yivacy-pending-delete";
const LOCK_RETRY_ATTEMPTS: usize = 15;
const LOCK_RETRY_DELAY: Duration = Duration::from_millis(50);
static PENDING_SEQUENCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct DeploySummary {
    pub deferred_cleanup: usize,
}

#[derive(Debug)]
pub struct DeployFailure {
    pub locked_path: Option<PathBuf>,
    pub error: io::Error,
}

impl From<io::Error> for DeployFailure {
    fn from(error: io::Error) -> Self {
        Self {
            locked_path: None,
            error,
        }
    }
}

impl From<DeployFailure> for io::Error {
    fn from(failure: DeployFailure) -> Self {
        failure.error
    }
}

#[derive(Clone, Debug)]
pub struct Package {
    root: PathBuf,
    manifest_bytes: Vec<u8>,
    files: Vec<PackageFile>,
}

impl Package {
    /// Opens and verifies every file named by a staged runtime manifest.
    pub fn open(root: &Path) -> io::Result<Self> {
        let root =
            std::fs::canonicalize(root).map_err(|error| path_error(root, "open package", error))?;
        let manifest_path = root.join(MANIFEST_FILE);
        let manifest_real = canonical_file_within(&root, &manifest_path)?;
        let manifest_bytes = std::fs::read(&manifest_real)
            .map_err(|error| path_error(&manifest_real, "read manifest", error))?;
        let manifest: PackageManifest = serde_json::from_slice(&manifest_bytes)
            .map_err(|error| path_error(&manifest_path, "parse manifest", error))?;
        if manifest.product != PRODUCT_NAME {
            return Err(invalid_path(&manifest_path, "unexpected product name"));
        }
        if manifest.files.len() != REQUIRED_FILES.len() {
            return Err(invalid_path(
                &manifest_path,
                &format!(
                    "manifest must contain exactly the {} shipped payload files",
                    REQUIRED_FILES.len()
                ),
            ));
        }

        // The count and membership checks establish a unique, fixed inventory.
        for required in REQUIRED_FILES {
            if !manifest.files.iter().any(|entry| entry.path == required) {
                return Err(invalid_path(
                    &manifest_path,
                    &format!("manifest path is missing: {required}"),
                ));
            }
        }

        let package = Self {
            root,
            manifest_bytes,
            files: manifest.files,
        };
        package.verify_files()?;
        Ok(package)
    }

    /// Returns the canonical directory containing this verified package.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Validates a program destination and returns its canonical absolute path.
    pub fn validate_destination(&self, destination: &Path) -> io::Result<PathBuf> {
        let destination = resolve_absolute(destination)?;
        if destination != self.root
            && (destination.starts_with(&self.root) || self.root.starts_with(&destination))
        {
            return Err(invalid_path(
                &destination,
                "deployment directory overlaps the source package directory",
            ));
        }

        match std::fs::metadata(&destination) {
            Ok(metadata) if !metadata.is_dir() => {
                return Err(invalid_path(
                    &destination,
                    "deployment target is not a directory",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(path_error(
                    &destination,
                    "inspect deployment directory",
                    error,
                ));
            }
            Ok(_) => {}
        }

        ensure_payload_dirs_within(&destination, &self.files)?;
        ensure_target_within(&destination, &destination.join(MANIFEST_FILE))?;
        Ok(destination)
    }

    /// Copies only manifested runtime files and the manifest into `destination`.
    pub fn deploy_to(&self, destination: &Path) -> Result<DeploySummary, DeployFailure> {
        self.verify_manifest()?;
        let destination = self.validate_destination(destination)?;
        if destination == self.root {
            crate::platform::grant_app_container_read_access(&destination)?;
            return Ok(DeploySummary::default());
        }

        std::fs::create_dir_all(&destination)
            .map_err(|error| path_error(&destination, "create deployment directory", error))?;
        let destination = std::fs::canonicalize(&destination)
            .map_err(|error| path_error(&destination, "resolve deployment directory", error))?;
        sweep_pending_deletes(&destination);

        let mut deferred_cleanup = 0usize;
        for entry in &self.files {
            let relative = Path::new(&entry.path);
            let source = self.root.join(relative);
            let source_real = canonical_file_within(&self.root, &source)?;
            let bytes = std::fs::read(&source_real)
                .map_err(|error| path_error(&source_real, "read payload file", error))?;
            verify_bytes(&source_real, &bytes, entry)?;

            let target = destination.join(relative);
            if deploy_file_with_rename_aside(&destination, &target, &bytes)? {
                deferred_cleanup += 1;
            }
        }

        let target_manifest = destination.join(MANIFEST_FILE);
        ensure_target_within(&destination, &target_manifest)?;
        if deploy_file_with_rename_aside(&destination, &target_manifest, &self.manifest_bytes)? {
            deferred_cleanup += 1;
        }
        let _ = std::fs::remove_dir(destination.join(PENDING_DELETE_DIR));

        self.verify_deployed_metadata(&destination)?;
        crate::platform::grant_app_container_read_access(&destination)?;
        Ok(DeploySummary { deferred_cleanup })
    }

    /// Removes matching files from an old package directory, preserving unrelated content.
    pub fn cleanup_source(&self, source: &Path) -> io::Result<()> {
        let source = resolve_absolute(source)?;
        let source_metadata = std::fs::metadata(&source)
            .map_err(|error| path_error(&source, "inspect source package", error))?;
        if !source_metadata.is_dir() {
            return Err(invalid_path(&source, "source package is not a directory"));
        }
        if source == self.root || source.starts_with(&self.root) || self.root.starts_with(&source) {
            return Err(invalid_path(
                &source,
                "source package overlaps the installed package directory",
            ));
        }

        let manifest_path = source.join(MANIFEST_FILE);
        match std::fs::symlink_metadata(&manifest_path) {
            Ok(_) => {
                let manifest_real = canonical_file_within(&source, &manifest_path)?;
                let source_manifest = std::fs::read(&manifest_real)
                    .map_err(|error| path_error(&manifest_real, "read source manifest", error))?;
                if source_manifest != self.manifest_bytes {
                    return Err(invalid_path(
                        &manifest_path,
                        "source manifest differs from the installed package",
                    ));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                for entry in &self.files {
                    let path = source.join(&entry.path);
                    match std::fs::symlink_metadata(&path) {
                        Ok(_) => {
                            return Err(invalid_path(
                                &manifest_path,
                                "source manifest is missing while payload files remain",
                            ));
                        }
                        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                        Err(error) => {
                            return Err(path_error(&path, "inspect source payload file", error));
                        }
                    }
                }
                return Ok(());
            }
            Err(error) => return Err(path_error(&manifest_path, "inspect source manifest", error)),
        }

        // Verify all remaining payload before deleting any of them. A changed file
        // therefore remains in place and does not cause earlier files to disappear.
        let mut present = Vec::new();
        for entry in &self.files {
            let path = source.join(&entry.path);
            match std::fs::symlink_metadata(&path) {
                Ok(_) => {
                    verify_payload_file(
                        &source,
                        entry,
                        "source payload size or file type changed",
                        "source payload hash changed",
                    )?;
                    present.push(path);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(path_error(&path, "inspect source payload file", error)),
            }
        }

        for path in present {
            let real = canonical_file_within(&source, &path)?;
            retry_on_lock(|| std::fs::remove_file(&path))
                .map_err(|error| path_error(&real, "remove source payload file", error))?;
        }

        let manifest_real = canonical_file_within(&source, &manifest_path)?;
        let manifest_bytes = std::fs::read(&manifest_real)
            .map_err(|error| path_error(&manifest_real, "recheck source manifest", error))?;
        if manifest_bytes != self.manifest_bytes {
            return Err(invalid_path(
                &manifest_path,
                "source manifest changed during cleanup",
            ));
        }
        retry_on_lock(|| std::fs::remove_file(&manifest_path))
            .map_err(|error| path_error(&manifest_real, "remove source manifest", error))
    }

    fn verify_manifest(&self) -> io::Result<()> {
        let manifest_path = self.root.join(MANIFEST_FILE);
        let manifest_real = canonical_file_within(&self.root, &manifest_path)?;
        let bytes = std::fs::read(&manifest_real)
            .map_err(|error| path_error(&manifest_real, "recheck package manifest", error))?;
        if bytes != self.manifest_bytes {
            return Err(invalid_path(
                &manifest_path,
                "package manifest changed after validation",
            ));
        }
        Ok(())
    }

    fn verify_files(&self) -> io::Result<()> {
        for entry in &self.files {
            verify_payload_file(
                &self.root,
                entry,
                "payload size or file type does not match manifest",
                "payload SHA-256 does not match manifest",
            )?;
        }
        Ok(())
    }

    fn verify_deployed_metadata(&self, destination: &Path) -> io::Result<()> {
        let manifest_path = destination.join(MANIFEST_FILE);
        let manifest_real = canonical_file_within(destination, &manifest_path)?;
        let manifest_bytes = std::fs::read(&manifest_real)
            .map_err(|error| path_error(&manifest_real, "verify deployed manifest", error))?;
        if manifest_bytes != self.manifest_bytes {
            return Err(invalid_path(
                &manifest_path,
                "deployed manifest differs from validated package",
            ));
        }
        for entry in &self.files {
            let path = destination.join(&entry.path);
            let real = canonical_file_within(destination, &path)?;
            let metadata = std::fs::metadata(&real)
                .map_err(|error| path_error(&real, "inspect deployed payload file", error))?;
            if !metadata.is_file() || metadata.len() != entry.bytes {
                return Err(invalid_path(
                    &path,
                    "deployed payload size or file type does not match manifest",
                ));
            }
        }
        Ok(())
    }
}

fn verify_payload_file(
    root: &Path,
    entry: &PackageFile,
    size_error: &str,
    hash_error: &str,
) -> io::Result<()> {
    let path = root.join(&entry.path);
    let real = canonical_file_within(root, &path)?;
    let metadata = std::fs::metadata(&real)
        .map_err(|error| path_error(&real, "inspect payload file", error))?;
    if !metadata.is_file() || metadata.len() != entry.bytes {
        return Err(invalid_path(&path, size_error));
    }
    let digest = sha256_file(&real)?;
    if !digest.eq_ignore_ascii_case(&entry.sha256) {
        return Err(invalid_path(&path, hash_error));
    }
    Ok(())
}

fn ensure_payload_dirs_within(root: &Path, files: &[PackageFile]) -> io::Result<()> {
    let mut checked = Vec::<PathBuf>::new();
    for entry in files {
        let relative = Path::new(&entry.path);
        if relative.as_os_str().is_empty()
            || relative
                .components()
                .any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err(invalid_path(
                relative,
                "payload path must be a relative path with normal components",
            ));
        }
        if let Some(parent) = relative
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            if !checked.iter().any(|seen| seen == parent) {
                ensure_target_within(root, &root.join(parent))?;
                checked.push(parent.to_path_buf());
            }
        }
    }
    Ok(())
}

/// Checks a data-clear request without modifying the filesystem.
pub fn validate_data_clear(root: &DataRoot, protected_roots: &[PathBuf]) -> io::Result<()> {
    validate_data_clear_path(root, protected_roots).map(|_| ())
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

    if is_filesystem_root(&data_path) {
        return Err(invalid_path(
            &data_path,
            "refusing to clear a filesystem root",
        ));
    }
    for variable in ["USERPROFILE", "HOME", "LOCALAPPDATA"] {
        if let Some(path) = std::env::var_os(variable) {
            let protected = resolve_absolute(Path::new(&path))?;
            if protected.starts_with(&data_path) {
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
            "data directory contains the source package or target program directory",
        ));
    }
    let exists = match std::fs::metadata(&data_path) {
        Ok(metadata) if !metadata.is_dir() => {
            return Err(invalid_path(&data_path, "data root is not a directory"));
        }
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            return Err(path_error(&data_path, "inspect data directory", error));
        }
        Ok(_) => true,
        Err(_) => false,
    };

    for relative in REQUIRED_FILES {
        for package in &protected {
            let product_file = resolve_absolute(&package.join(relative))?;
            if product_file.starts_with(&data_path) {
                return Err(invalid_path(
                    &data_path,
                    &format!(
                        "data directory contains the package file {}",
                        product_file.display()
                    ),
                ));
            }
        }
    }

    Ok(exists.then_some(data_path))
}

/// Clears a validated data root while preserving program files and package sources.
pub fn clear_data(root: &mut DataTransaction<'_>, protected_roots: &[PathBuf]) -> io::Result<()> {
    if let Some(data_path) = validate_data_clear_path(root, protected_roots)? {
        clear_directory_contents(&data_path, &data_path)?;
    }
    Ok(())
}

fn canonical_file_within(root: &Path, path: &Path) -> io::Result<PathBuf> {
    let real =
        std::fs::canonicalize(path).map_err(|error| path_error(path, "resolve file", error))?;
    if !real.starts_with(root) {
        return Err(invalid_path(
            path,
            "resolved file is outside its package root",
        ));
    }
    let metadata =
        std::fs::metadata(&real).map_err(|error| path_error(&real, "inspect file", error))?;
    if !metadata.is_file() {
        return Err(invalid_path(path, "payload path is not a file"));
    }
    Ok(real)
}

fn ensure_target_within(root: &Path, target: &Path) -> io::Result<()> {
    let resolved = resolve_absolute(target)?;
    if !resolved.starts_with(root) {
        return Err(invalid_path(
            target,
            "deployment target resolves outside its root",
        ));
    }
    Ok(())
}

fn clear_directory_contents(path: &Path, data_root: &Path) -> io::Result<()> {
    let entries =
        std::fs::read_dir(path).map_err(|error| path_error(path, "read data directory", error))?;
    for entry in entries {
        let entry = entry.map_err(|error| path_error(path, "read data directory entry", error))?;
        let entry_path = entry.path();
        let metadata = std::fs::symlink_metadata(&entry_path)
            .map_err(|error| path_error(&entry_path, "inspect data entry", error))?;
        let file_type = metadata.file_type();
        if is_link_or_reparse_point(&metadata) {
            remove_symlink(&entry_path)?;
        } else if file_type.is_dir() {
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
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|error| path_error(path, "resolve relative path", error))?
            .join(path)
    };
    if !absolute.is_absolute() {
        return Err(invalid_path(&absolute, "expected an absolute path"));
    }

    match std::fs::canonicalize(&absolute) {
        Ok(path) => return Ok(path),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(path_error(&absolute, "resolve absolute path", error)),
    }

    let mut resolved = PathBuf::new();
    let mut missing_suffix = Vec::<OsString>::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(prefix) => resolved.push(prefix.as_os_str()),
            Component::RootDir => resolved.push(component.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if missing_suffix.pop().is_none() {
                    if !resolved.is_dir() {
                        return Err(io::Error::new(
                            io::ErrorKind::NotADirectory,
                            format!("{} is not a directory", resolved.display()),
                        ));
                    }
                    if let Some(parent) = resolved.parent() {
                        resolved = parent.to_path_buf();
                    }
                }
            }
            Component::Normal(name) if missing_suffix.is_empty() => {
                let candidate = resolved.join(name);
                match std::fs::symlink_metadata(&candidate) {
                    Ok(_) => {
                        resolved = std::fs::canonicalize(&candidate).map_err(|error| {
                            path_error(&candidate, "resolve path component", error)
                        })?;
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {
                        missing_suffix.push(name.to_os_string());
                    }
                    Err(error) => {
                        return Err(path_error(&candidate, "inspect path component", error));
                    }
                }
            }
            Component::Normal(name) => missing_suffix.push(name.to_os_string()),
        }
    }

    resolved.extend(missing_suffix);
    Ok(resolved)
}

fn is_filesystem_root(path: &Path) -> bool {
    path.parent().is_none()
}

fn sha256_file(path: &Path) -> io::Result<String> {
    host_files::sha256_file(path).map_err(|error| path_error(path, "hash file", error))
}

fn verify_bytes(path: &Path, bytes: &[u8], expected: &PackageFile) -> io::Result<()> {
    if bytes.len() as u64 != expected.bytes {
        return Err(invalid_path(
            path,
            "file size changed after package validation",
        ));
    }
    let digest = host_files::sha256_bytes(bytes);
    if !digest.eq_ignore_ascii_case(&expected.sha256) {
        return Err(invalid_path(
            path,
            "SHA-256 changed after package validation",
        ));
    }
    Ok(())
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

pub(crate) fn is_transient_lock_error(error: &io::Error) -> bool {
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

fn retry_on_lock_with<T>(
    attempts: usize,
    delay: Duration,
    mut operation: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let mut attempt = 0usize;
    loop {
        match operation() {
            Ok(value) => return Ok(value),
            Err(error) if attempt < attempts && is_transient_lock_error(&error) => {
                attempt += 1;
                std::thread::sleep(delay);
            }
            Err(error) => return Err(error),
        }
    }
}

pub(crate) fn retry_on_lock<T>(operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    retry_on_lock_with(LOCK_RETRY_ATTEMPTS, LOCK_RETRY_DELAY, operation)
}

fn path_exists(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn sweep_pending_deletes(destination: &Path) {
    let pending_dir = destination.join(PENDING_DELETE_DIR);
    let Ok(entries) = std::fs::read_dir(&pending_dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            let _ = std::fs::remove_dir_all(&path);
        } else {
            let _ = std::fs::remove_file(&path);
        }
    }
    let _ = std::fs::remove_dir(&pending_dir);
}

fn next_backup_path(pending_dir: &Path, target: &Path) -> PathBuf {
    let file_name = target
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".to_owned());
    let seq = PENDING_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    pending_dir.join(format!("{file_name}.{}.{seq}.old", std::process::id()))
}

fn deploy_file_with_rename_aside(
    destination: &Path,
    target: &Path,
    bytes: &[u8],
) -> Result<bool, DeployFailure> {
    let mut staged = Some(
        host_files::stage_temp_file(target, bytes)
            .map_err(|error| path_error(target, "stage deployed payload file", error))?,
    );
    match retry_on_lock(|| host_files::persist_staged(&mut staged, target)) {
        Ok(()) => Ok(false),
        Err(error) if is_transient_lock_error(&error) && path_exists(target) => {
            let pending_dir = destination.join(PENDING_DELETE_DIR);
            std::fs::create_dir_all(&pending_dir).map_err(|dir_error| {
                path_error(&pending_dir, "create pending delete directory", dir_error)
            })?;
            let backup = next_backup_path(&pending_dir, target);
            if let Err(move_error) = retry_on_lock(|| std::fs::rename(target, &backup)) {
                return Err(DeployFailure {
                    locked_path: Some(target.to_path_buf()),
                    error: path_error(target, "move locked payload file aside", move_error),
                });
            }
            if let Err(replace_error) =
                retry_on_lock(|| host_files::persist_staged(&mut staged, target))
            {
                let _ = std::fs::rename(&backup, target);
                return Err(DeployFailure {
                    locked_path: Some(target.to_path_buf()),
                    error: path_error(target, "write deployed payload file", replace_error),
                });
            }
            if retry_on_lock_with(2, Duration::from_millis(20), || {
                std::fs::remove_file(&backup)
            })
            .is_err()
            {
                schedule_delete_on_reboot(&backup);
                return Ok(true);
            }
            Ok(false)
        }
        Err(error) => Err(DeployFailure {
            locked_path: is_transient_lock_error(&error).then(|| target.to_path_buf()),
            error: path_error(target, "write deployed payload file", error),
        }),
    }
}

#[cfg(windows)]
fn schedule_delete_on_reboot(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    // SAFETY: `wide` is NUL-terminated for the duration of this Win32 call.
    let _ = unsafe { MoveFileExW(PCWSTR(wide.as_ptr()), None, MOVEFILE_DELAY_UNTIL_REBOOT) };
}

#[cfg(not(windows))]
fn schedule_delete_on_reboot(_path: &Path) {}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(payload);
}
