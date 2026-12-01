use clap::Subcommand;
use std::path::{Path, PathBuf};

/// Runtime lifecycle commands for Windows TSF and background components.
#[derive(Subcommand)]
pub(super) enum RuntimeCommand {
    /// Stop running Yivacy server and UI processes in the current session.
    Stop {
        /// Additional program directories to match (always includes the registered DLL directory and current exe directory).
        #[arg(long = "root")]
        roots: Vec<PathBuf>,
    },
    /// Restart current-session ctfmon.exe so Windows TSF reloads registrations.
    Refresh,
    /// Verify TSF registration, start engine and UI, and wait for Named Pipe readiness.
    Verify {
        /// Program directory containing yivacy_tsf.dll, yivacy_tsf_x86.dll, yivacy-server.exe, and yivacy-ui.exe (defaults to executable directory).
        #[arg(long)]
        program_dir: Option<PathBuf>,
    },
}

pub(super) fn run_runtime(command: RuntimeCommand) -> i32 {
    #[cfg(windows)]
    {
        let result = match command {
            RuntimeCommand::Stop { roots } => windows_runtime::stop(&roots),
            RuntimeCommand::Refresh => windows_runtime::refresh(),
            RuntimeCommand::Verify { program_dir } => {
                windows_runtime::verify(program_dir.as_deref())
            }
        };
        match result {
            Ok(()) => 0,
            Err(error) => {
                eprintln!("{error}");
                4
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = command;
        eprintln!("runtime commands require a Windows host");
        2
    }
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

#[cfg(windows)]
mod windows_runtime {
    use super::same_path;
    use std::ffi::{OsStr, OsString};
    use std::io;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::{Path, PathBuf};
    use std::time::{Duration, Instant};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::{
        GetCurrentProcessId, OpenProcess, TerminateProcess, WaitForSingleObject,
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    };
    use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
    use yivacy_ipc::engine::{EngineRequest, EngineResponse, ENGINE_PIPE_NAME};
    use yivacy_winpipe::{engine as engine_transport, process_image_path, PipeStream};

    const IPC_TIMEOUT: Duration = Duration::from_secs(2);
    const VERIFY_TIMEOUT: Duration = Duration::from_secs(20);
    const UI_GRACEFUL_STOP_WAIT: Duration = Duration::from_secs(2);
    const SERVER_GRACEFUL_STOP_WAIT: Duration = Duration::from_secs(4);
    const CTFMON_EXE: &str = "ctfmon.exe";
    const SERVER_EXE: &str = "yivacy-server.exe";
    const UI_EXE: &str = "yivacy-ui.exe";
    const TSF_DLL: &str = "yivacy_tsf.dll";
    const TSF_DLL_X86: &str = "yivacy_tsf_x86.dll";

    struct ProcessEntry {
        pid: u32,
        handle: OwnedHandle,
        image: PathBuf,
    }

    pub(super) fn stop(extra_roots: &[PathBuf]) -> io::Result<()> {
        let mut raw_roots = extra_roots.to_vec();
        if let Ok(exe) = std::env::current_exe() {
            if let Some(parent) = exe.parent() {
                raw_roots.push(parent.to_path_buf());
            }
        }
        if let Ok(Some(dll)) = yivacy_host::tsf_registration::registered_dll() {
            if let Some(parent) = dll.parent() {
                raw_roots.push(parent.to_path_buf());
            }
        }
        if let Ok(Some(dll)) = yivacy_host::tsf_registration::registered_dll_x86() {
            if let Some(parent) = dll.parent() {
                raw_roots.push(parent.to_path_buf());
            }
        }
        let roots = canonical_roots(&raw_roots)?;
        if roots.is_empty() {
            return Ok(());
        }

        let processes = runtime_processes(&roots)?;
        if !processes.is_empty() {
            request_engine_shutdown(&roots, true);
        }

        let server_deadline = Instant::now() + SERVER_GRACEFUL_STOP_WAIT;
        let ui_deadline = Instant::now() + UI_GRACEFUL_STOP_WAIT;
        for process in &processes {
            let deadline = if file_name_eq(&process.image, SERVER_EXE) {
                server_deadline
            } else {
                ui_deadline
            };
            stop_process(process, deadline.saturating_duration_since(Instant::now()))?;
        }
        Ok(())
    }

    pub(super) fn refresh() -> io::Result<()> {
        let system_ctfmon = system_ctfmon_path()?;
        let processes = matching_processes(&[CTFMON_EXE], |path| same_path(path, &system_ctfmon))?;
        for process in &processes {
            let _ = stop_process(process, Duration::from_millis(0));
        }
        // ctfmon requests UIAccess; ShellExecuteExW lets Explorer/shell grant its token.
        launch_shell_open(&system_ctfmon)
    }

    pub(super) fn verify(program_dir: Option<&Path>) -> io::Result<()> {
        let directory = match program_dir {
            Some(path) => path.to_path_buf(),
            None => std::env::current_exe()?
                .parent()
                .ok_or_else(|| io::Error::other("executable has no parent directory"))?
                .to_path_buf(),
        };
        verify_registered_dll(
            &directory.join(TSF_DLL),
            "TSF DLL",
            yivacy_host::tsf_registration::registered_dll,
        )?;
        verify_registered_dll(
            &directory.join(TSF_DLL_X86),
            "32-bit TSF DLL",
            yivacy_host::tsf_registration::registered_dll_x86,
        )?;

        start_runtime(&directory)?;
        let deadline = Instant::now() + VERIFY_TIMEOUT;
        wait_for_ipc_ready(&deadline, &directory)?;
        println!(
            "verified TSF registration and runtime IPC in {}",
            directory.display()
        );
        Ok(())
    }

    fn verify_registered_dll(
        expected: &Path,
        label: &str,
        read_registered: fn() -> windows::core::Result<Option<PathBuf>>,
    ) -> io::Result<()> {
        let registered = read_registered()
            .map_err(|error| {
                io::Error::other(format!(
                    "verify {label} registration failed (HRESULT 0x{:08x}): {error}",
                    error.code().0 as u32
                ))
            })?
            .ok_or_else(|| io::Error::other(format!("the {label} registration is missing")))?;
        if !same_path(&registered, expected) {
            return Err(io::Error::other(format!(
                "the {label} registration points to {}, expected {}",
                registered.display(),
                expected.display()
            )));
        }
        Ok(())
    }

    fn runtime_processes(roots: &[PathBuf]) -> io::Result<Vec<ProcessEntry>> {
        matching_processes(&[SERVER_EXE, UI_EXE], |path| {
            runtime_image_in_roots(path, roots)
        })
    }

    fn start_runtime(directory: &Path) -> io::Result<()> {
        let roots = canonical_roots(&[directory.to_path_buf()])?;
        let existing = runtime_processes(&roots)?;
        for name in [SERVER_EXE, UI_EXE] {
            if existing
                .iter()
                .any(|process| file_name_eq(&process.image, name))
            {
                continue;
            }
            let executable = directory.join(name);
            let mut command = if name == SERVER_EXE {
                let data = yivacy_host::DataRoot::from_path(yivacy_host::default_data_dir())
                    .map_err(|error| {
                        io::Error::other(format!("invalid runtime data directory: {error:?}"))
                    })?;
                yivacy_host::process::hidden_engine_server_command(&executable, directory, &data)
            } else {
                yivacy_host::process::hidden_null_command(&executable, directory)
            };
            command.spawn().map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("could not start {}: {error}", executable.display()),
                )
            })?;
        }
        Ok(())
    }

    fn wait_for_ipc_ready(deadline: &Instant, directory: &Path) -> io::Result<()> {
        let mut engine_ready = false;
        let mut ui_ready = false;
        let mut last_error = None;
        while Instant::now() < *deadline {
            match runtime_ipc_status(directory) {
                Ok((engine, ui)) => {
                    engine_ready = engine;
                    ui_ready = ui;
                }
                Err(error) => last_error = Some(error),
            }
            if engine_ready && ui_ready {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(150));
        }
        let missing = match (engine_ready, ui_ready) {
            (false, false) => "engine and UI",
            (false, true) => "engine",
            (true, false) => "UI",
            (true, true) => unreachable!(),
        };
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            format!(
                "{missing} did not become ready in {}: {}",
                directory.display(),
                last_error
                    .map(|error| error.to_string())
                    .unwrap_or_default(),
            ),
        ))
    }

    fn runtime_ipc_status(directory: &Path) -> io::Result<(bool, bool)> {
        let roots = [directory.to_path_buf()];
        let mut pipe = connect_verified_engine_pipe("yivacy-cli-verify", &roots)?;
        match engine_transport::exchange(
            &mut pipe,
            &EngineRequest::Status,
            Instant::now() + IPC_TIMEOUT,
        )
        .map_err(io::Error::from)?
        {
            EngineResponse::Status(status) => {
                let ui_ready = status.ui_pid.is_some_and(|pid| {
                    process_image_path(pid).is_ok_and(|path| {
                        file_name_eq(&path, UI_EXE) && runtime_image_in_roots(&path, &roots)
                    })
                });
                Ok((true, ui_ready))
            }
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the engine did not return its status after the hello handshake",
            )),
        }
    }

    fn connect_verified_engine_pipe(client_id: &str, roots: &[PathBuf]) -> io::Result<PipeStream> {
        let mut pipe =
            PipeStream::connect(ENGINE_PIPE_NAME, IPC_TIMEOUT).map_err(io::Error::other)?;
        let pid = pipe.server_process_id()?;
        let image = process_image_path(pid)?;
        if !file_name_eq(&image, SERVER_EXE) || !runtime_image_in_roots(&image, roots) {
            return Err(io::Error::other(format!(
                "pipe connected to {}, expected in {:?}",
                image.display(),
                roots
            )));
        }
        let _ = engine_transport::handshake(&mut pipe, client_id, Instant::now() + IPC_TIMEOUT)
            .map_err(io::Error::from)?;
        Ok(pipe)
    }

    fn request_engine_shutdown(roots: &[PathBuf], include_ui: bool) {
        let Ok(mut pipe) = connect_verified_engine_pipe("yivacy-cli-stop", roots) else {
            return;
        };
        let _ = engine_transport::exchange(
            &mut pipe,
            &EngineRequest::Shutdown { include_ui },
            Instant::now() + IPC_TIMEOUT,
        );
    }

    fn launch_shell_open(executable: &Path) -> io::Result<()> {
        let verb = wide("open");
        let file = wide(executable);
        let empty = wide("");
        let directory = wide(executable.parent().unwrap_or_else(|| Path::new(".")));
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(empty.as_ptr()),
            lpDirectory: PCWSTR(directory.as_ptr()),
            nShow: 0,
            ..Default::default()
        };
        unsafe { OleInitialize(None) }.map_err(io::Error::other)?;
        let launch_result = unsafe { ShellExecuteExW(&mut info) };
        unsafe { OleUninitialize() };
        launch_result.map_err(|error| {
            io::Error::other(format!(
                "ShellExecuteExW could not start {}: {error}",
                executable.display()
            ))
        })
    }

    fn system_ctfmon_path() -> io::Result<PathBuf> {
        let windows_directory = std::env::var_os("WINDIR").ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "the Windows directory is unavailable",
            )
        })?;
        Ok(PathBuf::from(windows_directory)
            .join("System32")
            .join(CTFMON_EXE))
    }

    fn matching_processes(
        allowed_names: &[&str],
        matches: impl Fn(&Path) -> bool,
    ) -> io::Result<Vec<ProcessEntry>> {
        let current_session = process_session_id(unsafe { GetCurrentProcessId() })?;
        let snapshot =
            unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.map_err(io::Error::other)?;
        // SAFETY: CreateToolhelp32Snapshot returned an owned handle.
        let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot.0) };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let allowed = |path: &Path| allowed_names.iter().any(|name| file_name_eq(path, name));
        let mut next = unsafe { Process32FirstW(raw_handle(&snapshot), &mut entry) };
        let mut processes = Vec::new();
        loop {
            match next {
                Ok(()) => {}
                Err(error) if error.code().0 as u32 & 0xffff == 18 => break,
                Err(error) => return Err(io::Error::other(error)),
            }
            let name_end = entry
                .szExeFile
                .iter()
                .position(|unit| *unit == 0)
                .unwrap_or(entry.szExeFile.len());
            let name = OsString::from_wide(&entry.szExeFile[..name_end]);
            let pid = entry.th32ProcessID;
            if pid != 0
                && allowed(Path::new(&name))
                && process_session_id(pid).ok() == Some(current_session)
            {
                if let Some(process) = open_process_for_runtime(pid) {
                    if allowed(&process.image) && matches(&process.image) {
                        processes.push(process);
                    }
                }
            }
            next = unsafe { Process32NextW(raw_handle(&snapshot), &mut entry) };
        }
        Ok(processes)
    }

    fn open_process_for_runtime(pid: u32) -> Option<ProcessEntry> {
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }.ok()?;
        // SAFETY: OpenProcess returned a new owned process handle.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle.0) };
        let image = process_image_path(pid).ok()?;
        Some(ProcessEntry { pid, handle, image })
    }

    fn stop_process(process: &ProcessEntry, graceful_wait: Duration) -> io::Result<()> {
        let wait = unsafe {
            WaitForSingleObject(
                raw_handle(&process.handle),
                u32::try_from(graceful_wait.as_millis()).unwrap_or(u32::MAX - 1),
            )
        };
        if wait == WAIT_OBJECT_0 {
            return Ok(());
        }
        if wait != WAIT_TIMEOUT {
            return Err(io::Error::last_os_error());
        }
        let terminate =
            unsafe { OpenProcess(PROCESS_TERMINATE, false, process.pid) }.map_err(|error| {
                io::Error::other(format!(
                    "could not terminate {} (PID {}): {error}",
                    process.image.display(),
                    process.pid
                ))
            })?;
        // SAFETY: OpenProcess returned an owned handle with termination rights.
        let terminate = unsafe { OwnedHandle::from_raw_handle(terminate.0) };
        unsafe { TerminateProcess(raw_handle(&terminate), 1) }.map_err(io::Error::other)?;
        let final_wait = unsafe { WaitForSingleObject(raw_handle(&process.handle), u32::MAX) };
        if final_wait == WAIT_OBJECT_0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn canonical_roots(roots: &[PathBuf]) -> io::Result<Vec<PathBuf>> {
        let mut canonical = Vec::new();
        for root in roots {
            match std::fs::canonicalize(root) {
                Ok(path) => canonical.push(path),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(io::Error::new(
                        error.kind(),
                        format!("could not read {}: {error}", root.display()),
                    ));
                }
            }
        }
        Ok(canonical)
    }

    fn runtime_image_in_roots(path: &Path, roots: &[PathBuf]) -> bool {
        path.parent()
            .is_some_and(|parent| roots.iter().any(|root| same_path(parent, root)))
    }

    fn file_name_eq(path: &Path, expected: &str) -> bool {
        path.file_name()
            .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case(expected))
    }

    fn process_session_id(pid: u32) -> io::Result<u32> {
        let mut session_id = 0;
        unsafe { ProcessIdToSessionId(pid, &mut session_id) }.map_err(io::Error::other)?;
        Ok(session_id)
    }

    fn raw_handle(handle: &OwnedHandle) -> HANDLE {
        HANDLE(handle.as_raw_handle())
    }

    fn wide(value: impl AsRef<OsStr>) -> Vec<u16> {
        value.as_ref().encode_wide().chain(Some(0)).collect()
    }
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(runtime);
}
