use std::io;
use std::path::{Path, PathBuf};

/// Product paths discovered for the current installer process and user.
#[derive(Clone, Debug, Eq, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct InstallerPaths {
    pub package_dir: PathBuf,
    pub user_program_dir: PathBuf,
    pub data_dir: PathBuf,
    pub registered_program_dir: Option<PathBuf>,
}

pub(crate) fn same_path(left: &Path, right: &Path) -> bool {
    let left = std::fs::canonicalize(left).unwrap_or_else(|_| left.to_path_buf());
    let right = std::fs::canonicalize(right).unwrap_or_else(|_| right.to_path_buf());
    #[cfg(windows)]
    {
        let normalize = |path: &Path| {
            path.to_string_lossy()
                .replace('/', "\\")
                .trim_end_matches('\\')
                .to_lowercase()
        };
        normalize(&left) == normalize(&right)
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

impl InstallerPaths {
    pub fn refresh_registration(&mut self) -> io::Result<()> {
        self.registered_program_dir = crate::platform::registered_runtime_dir()?;
        Ok(())
    }

    /// Finds the package, per-user installation, and data directories.
    pub fn discover() -> io::Result<Self> {
        #[cfg(windows)]
        {
            let executable = std::env::current_exe()?;
            let package_dir = executable
                .parent()
                .ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "the installer executable has no parent directory",
                    )
                })?
                .to_path_buf();
            let user_program_dir = known_user_programs_directory()?.join("YivacyIME");

            Ok(Self {
                package_dir,
                user_program_dir,
                data_dir: yivacy_host::default_data_dir(),
                registered_program_dir: crate::platform::registered_runtime_dir()?,
            })
        }

        #[cfg(not(windows))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Yivacy IME installation requires Windows",
            ))
        }
    }
}

#[cfg(windows)]
fn known_user_programs_directory() -> io::Result<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{
        FOLDERID_UserProgramFiles, SHGetKnownFolderPath, KF_FLAG_DONT_VERIFY,
    };

    let path =
        unsafe { SHGetKnownFolderPath(&FOLDERID_UserProgramFiles, KF_FLAG_DONT_VERIFY, None) }
            .map_err(io::Error::other)?;
    let directory = unsafe { path.to_string() };
    unsafe { CoTaskMemFree(Some(path.0.cast())) };

    directory
        .map(PathBuf::from)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    tests!(paths);
}
