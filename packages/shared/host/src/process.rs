//! Background process commands with hidden consoles and shared server launch arguments.

use crate::DataRoot;
use std::ffi::OsString;
use std::io;
use std::path::Path;
use std::process::{Command, Stdio};

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Creates a `Command` configured to suppress console windows on Windows.
pub fn hidden_command(executable: &Path) -> Command {
    let mut command = Command::new(executable);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = &mut command;
    command
}

/// Creates a detached hidden-console command with null stdio handles.
pub fn hidden_null_command(executable: &Path, directory: &Path) -> Command {
    let mut command = hidden_command(executable);
    command
        .current_dir(directory)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

fn engine_server_args(root: &DataRoot) -> [OsString; 4] {
    [
        OsString::from("--log"),
        root.logs_dir().join("server.log").into_os_string(),
        OsString::from("--data-dir"),
        root.path().as_os_str().to_os_string(),
    ]
}

/// Creates a hidden-console command appending stdout and stderr to `log_path`.
pub fn logged_command(executable: &Path, directory: &Path, log_path: &Path) -> io::Result<Command> {
    let stdout = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log_path)?;
    let stderr = stdout.try_clone()?;
    let mut command = hidden_null_command(executable, directory);
    command
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    Ok(command)
}

/// Creates a detached hidden-console command to launch `yivacy-server` for `root`.
pub fn hidden_engine_server_command(
    server_path: &Path,
    directory: &Path,
    root: &DataRoot,
) -> Command {
    let mut command = hidden_null_command(server_path, directory);
    command.args(engine_server_args(root));
    command
}

/// Creates a logged hidden-console command to launch `yivacy-server` for `root`.
pub fn logged_engine_server_command(
    server_path: &Path,
    directory: &Path,
    root: &DataRoot,
) -> io::Result<Command> {
    let log_path = root.logs_dir().join("server.log");
    let mut command = logged_command(server_path, directory, &log_path)?;
    command.args(engine_server_args(root));
    Ok(command)
}
