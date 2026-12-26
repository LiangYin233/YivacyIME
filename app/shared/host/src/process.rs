//! Background process commands with hidden consoles and shared server launch arguments.

use crate::DataRoot;
use std::ffi::OsString;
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

/// The child owns its log. Startup never depends on opening the log file.
pub fn engine_server_command(server_path: &Path, directory: &Path, root: &DataRoot) -> Command {
    let mut command = hidden_null_command(server_path, directory);
    command.args(engine_server_args(root));
    command
}
