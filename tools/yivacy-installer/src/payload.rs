//! Verified package payload handling and installer-owned resource operations.

use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::ffi::OsString;
use std::fs::File;
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};
use yivacy_host::{files as host_files, DataRoot, PRESET_DICTIONARY_ID};

const MANIFEST_FILE: &str = "manifest.json";
pub(crate) const REQUIRED_FILES: [&str; 13] = [
    "installer.exe",
    "yivacy-server.exe",
    "yivacyime.yvp",
    "LICENSES",
    "yivacy_tsf.dll",
    "yivacy-ui.exe",
    "yivacy.exe",
    "config.default.json",
    "assets/logo.ico",
    "assets/yivacy-zh.ico",
    "assets/yivacy-en.ico",
    "assets/extensions/emoji.json",
    "assets/extensions/LICENSES",
];

#[derive(Clone, Debug)]
pub struct Package {
    root: PathBuf,
    manifest_bytes: Vec<u8>,
    files: Vec<PackageFile>,
}

#[derive(Clone, Debug, Deserialize)]
struct PackageFile {
    path: String,
    bytes: u64,
    sha256: String,
}

#[derive(Debug, Deserialize)]
struct PackageManifest {
    product: String,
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
        if manifest.product != "Yivacy IME" {
            return Err(invalid_path(&manifest_path, "unexpected product name"));
        }
        if manifest.files.len() != REQUIRED_FILES.len() {
            return Err(invalid_path(
                &manifest_path,
                "manifest must contain exactly the 13 shipped payload files",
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

        for entry in &self.files {
            let target = destination.join(&entry.path);
            ensure_target_within(&destination, &target)?;
        }
        ensure_target_within(&destination, &destination.join(MANIFEST_FILE))?;
        Ok(destination)
    }

    /// Copies only manifested runtime files and the manifest into `destination`.
    pub fn deploy_to(&self, destination: &Path) -> io::Result<Self> {
        self.verify_manifest()?;
        let destination = self.validate_destination(destination)?;
        if destination == self.root {
            self.verify_files()?;
            remove_legacy_scripts(&destination)?;
            return Ok(self.clone());
        }

        std::fs::create_dir_all(&destination)
            .map_err(|error| path_error(&destination, "create deployment directory", error))?;
        let destination = std::fs::canonicalize(&destination)
            .map_err(|error| path_error(&destination, "resolve deployment directory", error))?;

        for entry in &self.files {
            let relative = Path::new(&entry.path);
            let source = self.root.join(relative);
            let source_real = canonical_file_within(&self.root, &source)?;
            let bytes = std::fs::read(&source_real)
                .map_err(|error| path_error(&source_real, "read payload file", error))?;
            verify_bytes(&source_real, &bytes, entry)?;

            let target = destination.join(relative);
            ensure_target_within(&destination, &target)?;
            host_files::write_atomic(&target, &bytes)
                .map_err(|error| path_error(&target, "write deployed payload file", error))?;
        }

        let target_manifest = destination.join(MANIFEST_FILE);
        ensure_target_within(&destination, &target_manifest)?;
        host_files::write_atomic(&target_manifest, &self.manifest_bytes)
            .map_err(|error| path_error(&target_manifest, "write deployed manifest", error))?;

        let installed = Self::open(&destination)?;
        remove_legacy_scripts(&destination)?;
        Ok(installed)
    }

    /// Installs the preset pack and seeds missing configuration and emoji files.
    pub fn install_default_resources(&self, root: &DataRoot) -> io::Result<()> {
        let dictionary_source = self.payload_path("yivacyime.yvp")?;
        let dictionary_bytes = std::fs::read(&dictionary_source)
            .map_err(|error| path_error(&dictionary_source, "read preset dictionary", error))?;
        let dictionary_entry = self.entry("yivacyime.yvp")?;
        verify_bytes(&dictionary_source, &dictionary_bytes, dictionary_entry)?;
        let dictionary_destination =
            root.dictionary_pack(PRESET_DICTIONARY_ID)
                .map_err(|error| {
                    path_error(
                        root.path(),
                        "resolve preset dictionary path",
                        format!("{error:?}"),
                    )
                })?;
        host_files::write_atomic(&dictionary_destination, &dictionary_bytes).map_err(|error| {
            path_error(&dictionary_destination, "install preset dictionary", error)
        })?;

        let metadata_path = dictionary_destination.with_file_name("metadata.json");
        match std::fs::symlink_metadata(&metadata_path) {
            Ok(metadata) if metadata.file_type().is_file() || metadata.file_type().is_symlink() => {
            }
            Ok(_) => {
                return Err(invalid_path(
                    &metadata_path,
                    "preset dictionary metadata path is not a file",
                ));
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                let metadata = serde_json::json!({
                    "name": "Yivacy 默认词典",
                    "source": "随应用安装",
                });
                yivacy_host::atomic_write_json(&metadata_path, &metadata).map_err(|error| {
                    path_error(
                        &metadata_path,
                        "write preset metadata",
                        format!("{error:?}"),
                    )
                })?;
            }
            Err(error) => return Err(path_error(&metadata_path, "inspect preset metadata", error)),
        }

        let config_destination = root.desired_config_path();
        self.copy_if_absent("config.default.json", &config_destination)?;
        let emoji_destination = root.emoji_overrides_path();
        self.copy_if_absent("assets/extensions/emoji.json", &emoji_destination)?;
        Ok(())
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
                    let real = canonical_file_within(&source, &path)?;
                    let metadata = std::fs::metadata(&real)
                        .map_err(|error| path_error(&real, "inspect source payload file", error))?;
                    if !metadata.is_file() || metadata.len() != entry.bytes {
                        return Err(invalid_path(
                            &path,
                            "source payload size or file type changed",
                        ));
                    }
                    let digest = sha256_file(&real)?;
                    if !digest.eq_ignore_ascii_case(&entry.sha256) {
                        return Err(invalid_path(&path, "source payload hash changed"));
                    }
                    present.push(path);
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(path_error(&path, "inspect source payload file", error)),
            }
        }

        remove_legacy_scripts(&source)?;
        for path in present {
            let real = canonical_file_within(&source, &path)?;
            std::fs::remove_file(&path)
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
        std::fs::remove_file(&manifest_path)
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
            let path = self.root.join(&entry.path);
            let real = canonical_file_within(&self.root, &path)?;
            let metadata = std::fs::metadata(&real)
                .map_err(|error| path_error(&real, "inspect payload file", error))?;
            if !metadata.is_file() || metadata.len() != entry.bytes {
                return Err(invalid_path(
                    &path,
                    "payload size or file type does not match manifest",
                ));
            }
            let digest = sha256_file(&real)?;
            if !digest.eq_ignore_ascii_case(&entry.sha256) {
                return Err(invalid_path(
                    &path,
                    "payload SHA-256 does not match manifest",
                ));
            }
        }
        Ok(())
    }

    fn payload_path(&self, relative: &str) -> io::Result<PathBuf> {
        let entry = self.entry(relative)?;
        let path = self.root.join(&entry.path);
        canonical_file_within(&self.root, &path)
    }

    fn entry(&self, relative: &str) -> io::Result<&PackageFile> {
        self.files
            .iter()
            .find(|entry| entry.path == relative)
            .ok_or_else(|| {
                invalid_path(
                    &self.root.join(MANIFEST_FILE),
                    "required resource is absent",
                )
            })
    }

    fn copy_if_absent(&self, relative: &str, destination: &Path) -> io::Result<()> {
        let source = self.payload_path(relative)?;
        let entry = self.entry(relative)?;
        let bytes = std::fs::read(&source)
            .map_err(|error| path_error(&source, "read default resource", error))?;
        verify_bytes(&source, &bytes, entry)?;
        if destination.is_file() {
            return Ok(());
        }
        if destination.exists() {
            return Err(invalid_path(
                destination,
                "resource destination is not a file",
            ));
        }
        host_files::atomic_copy_if_absent(&source, destination).map_err(|error| {
            io::Error::other(format!(
                "copy default resource {} to {} failed: {error:?}",
                source.display(),
                destination.display()
            ))
        })?;
        Ok(())
    }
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
pub fn clear_data(root: &DataRoot, protected_roots: &[PathBuf]) -> io::Result<()> {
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
            std::fs::remove_dir(&entry_path)
                .map_err(|error| path_error(&entry_path, "remove data directory", error))?;
        } else {
            std::fs::remove_file(&entry_path)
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
    let mut file =
        File::open(path).map_err(|error| path_error(path, "open file for hashing", error))?;
    let mut hash = Sha256::new();
    let mut buffer = [0_u8; 64 * 1024];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| path_error(path, "hash file", error))?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn verify_bytes(path: &Path, bytes: &[u8], expected: &PackageFile) -> io::Result<()> {
    if bytes.len() as u64 != expected.bytes {
        return Err(invalid_path(
            path,
            "file size changed after package validation",
        ));
    }
    let digest = format!("{:x}", Sha256::digest(bytes));
    if !digest.eq_ignore_ascii_case(&expected.sha256) {
        return Err(invalid_path(
            path,
            "SHA-256 changed after package validation",
        ));
    }
    Ok(())
}

fn remove_legacy_scripts(root: &Path) -> io::Result<()> {
    for name in ["install.ps1", "uninstall.ps1"] {
        let path = root.join(name);
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_dir() => {
                return Err(invalid_path(&path, "legacy script path is a directory"));
            }
            Ok(_) => std::fs::remove_file(&path)
                .map_err(|error| path_error(&path, "remove legacy installer script", error))?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(path_error(&path, "inspect legacy installer script", error)),
        }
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

#[cfg(test)]
mod tests {
    include!("tests.rs");
    tests!(payload);
}
