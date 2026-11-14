use std::io;
use std::path::{Path, PathBuf};

#[cfg(windows)]
mod windows_platform {
    use super::*;
    use crate::paths::same_path;
    use serde::{Deserialize, Serialize};
    use std::ffi::{OsStr, OsString};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::os::windows::process::CommandExt;
    use std::process::Command;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
    use windows::core::{Interface, BSTR, PCWSTR, PWSTR};
    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, IDispatch, IServiceProvider, CLSCTX_LOCAL_SERVER,
    };
    use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
    use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
    use windows::Win32::System::Threading::{
        CreateProcessW, GetCurrentProcess, GetCurrentProcessId, GetProcessId, OpenProcess,
        TerminateProcess, WaitForSingleObject, CREATE_NEW_CONSOLE, CREATE_NO_WINDOW,
        PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
        PROCESS_TERMINATE, STARTUPINFOW,
    };
    use windows::Win32::System::Variant::{
        VariantClear, VARIANT, VARIANT_0, VARIANT_0_0_0, VT_BSTR, VT_I4,
    };
    use windows::Win32::UI::Shell::{
        IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellWindows, SID_STopLevelBrowser,
        ShellExecuteExW, ShellWindows, SHELLEXECUTEINFOW, SVGIO_BACKGROUND, SWC_DESKTOP,
        SWFO_NEEDDISPATCH,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};
    use yivacy_ipc::engine::{EngineRequest, EngineResponse, ENGINE_PIPE_NAME};
    use yivacy_ipc::{encode_ui_message, UiMessage, UI_PIPE_NAME};
    use yivacy_winpipe::{
        engine as engine_transport, read_frame_after_idle, read_frame_timeout, write_frame_timeout,
        PipeStream,
    };

    const WORKER_TIMEOUT: Duration = Duration::from_secs(90);
    const IPC_TIMEOUT: Duration = Duration::from_secs(2);
    const VERIFY_TIMEOUT: Duration = Duration::from_secs(20);
    const CTFMON_EXE: &str = "ctfmon.exe";
    const SERVER_EXE: &str = "yivacy-server.exe";
    const UI_EXE: &str = "yivacy-ui.exe";
    const TSF_DLL: &str = "yivacy_tsf.dll";
    static PIPE_COUNTER: AtomicU64 = AtomicU64::new(0);

    #[derive(Serialize, Deserialize)]
    #[serde(tag = "type", content = "payload", rename_all = "snake_case")]
    enum WorkerPacket {
        Deploy {
            source_dir: PathBuf,
            destination: PathBuf,
        },
        Register {
            dll_path: PathBuf,
        },
        Unregister,
        Finish,
        Success,
        Failure {
            message: String,
        },
    }

    pub struct PlatformSession {
        pipe: Option<PipeStream>,
        worker_process: OwnedHandle,
    }

    pub fn registered_runtime_dir() -> io::Result<Option<PathBuf>> {
        yivacy_tsf::registered_dll()
            .map_err(|error| tsf_error("read machine TSF DLL registration", error))
            .map(|path| path.and_then(|dll| dll.parent().map(Path::to_path_buf)))
    }

    /// Grants inheritable Read & Execute access to AppContainer packages so
    /// sandboxed Windows components (Settings, Taskbar Search, UWP) can load
    /// `yivacy_tsf.dll` and its icons even when the install directory omits
    /// LPAC or AppContainer inheritance.
    pub fn grant_app_container_read_access(path: &Path) -> io::Result<()> {
        use windows::Win32::Foundation::{LocalFree, ERROR_SUCCESS, HLOCAL, WIN32_ERROR};
        use windows::Win32::Security::Authorization::{
            ConvertStringSidToSidW, GetNamedSecurityInfoW, SetEntriesInAclW, SetNamedSecurityInfoW,
            EXPLICIT_ACCESS_W, GRANT_ACCESS, NO_MULTIPLE_TRUSTEE, SE_FILE_OBJECT, TRUSTEE_IS_SID,
            TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
        };
        use windows::Win32::Security::{
            ACL, DACL_SECURITY_INFORMATION, PSECURITY_DESCRIPTOR, PSID,
            SUB_CONTAINERS_AND_OBJECTS_INHERIT,
        };
        use windows::Win32::Storage::FileSystem::{FILE_GENERIC_EXECUTE, FILE_GENERIC_READ};

        struct LocalAllocGuard(HLOCAL);
        impl Drop for LocalAllocGuard {
            fn drop(&mut self) {
                if !self.0 .0.is_null() {
                    // SAFETY: pointer was returned by a LocalAlloc-backed Win32 security API.
                    unsafe { LocalFree(Some(self.0)) };
                }
            }
        }

        fn check_win32(status: WIN32_ERROR) -> io::Result<()> {
            if status == ERROR_SUCCESS {
                Ok(())
            } else {
                Err(io::Error::from_raw_os_error(status.0 as i32))
            }
        }

        fn string_sid(text: &str) -> io::Result<(PSID, LocalAllocGuard)> {
            let wide_sid = wide(text);
            let mut sid = PSID::default();
            // SAFETY: `wide_sid` is NUL-terminated and `sid` receives a LocalAlloc SID.
            unsafe { ConvertStringSidToSidW(PCWSTR(wide_sid.as_ptr()), &mut sid) }
                .map_err(win_error)?;
            Ok((sid, LocalAllocGuard(HLOCAL(sid.0))))
        }

        let (app_packages, _app_packages_guard) = string_sid("S-1-15-2-1")?;
        let (restricted_packages, _restricted_packages_guard) = string_sid("S-1-15-2-2")?;
        let mut wide_path = wide_os(path.as_os_str());
        let mut existing_dacl: *mut ACL = std::ptr::null_mut();
        let mut descriptor = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `wide_path` is NUL-terminated; `existing_dacl` borrows into `descriptor`.
        check_win32(unsafe {
            GetNamedSecurityInfoW(
                PCWSTR(wide_path.as_ptr()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(&mut existing_dacl),
                None,
                &mut descriptor,
            )
        })?;
        let _descriptor_guard = LocalAllocGuard(HLOCAL(descriptor.0));

        let permissions = (FILE_GENERIC_READ | FILE_GENERIC_EXECUTE).0;
        let explicit_access = |sid: PSID| EXPLICIT_ACCESS_W {
            grfAccessPermissions: permissions,
            grfAccessMode: GRANT_ACCESS,
            grfInheritance: SUB_CONTAINERS_AND_OBJECTS_INHERIT,
            Trustee: TRUSTEE_W {
                pMultipleTrustee: std::ptr::null_mut(),
                MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                TrusteeForm: TRUSTEE_IS_SID,
                TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
                ptstrName: PWSTR(sid.0.cast()),
            },
        };
        let entries = [
            explicit_access(app_packages),
            explicit_access(restricted_packages),
        ];
        let mut new_dacl: *mut ACL = std::ptr::null_mut();
        // SAFETY: `entries` and `existing_dacl` stay valid for this call, and `new_dacl` is freed below.
        check_win32(unsafe {
            SetEntriesInAclW(Some(&entries), Some(existing_dacl), &mut new_dacl)
        })?;
        let _new_dacl_guard = LocalAllocGuard(HLOCAL(new_dacl.cast()));

        // SAFETY: `wide_path` and `new_dacl` remain valid throughout the Win32 call.
        check_win32(unsafe {
            SetNamedSecurityInfoW(
                PWSTR(wide_path.as_mut_ptr()),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(new_dacl),
                None,
            )
        })?;
        Ok(())
    }

    /// Relaunches an elevated installer through the interactive user's Explorer
    /// instance. Returns `true` when the elevated instance should exit.
    pub fn ensure_normal_launch(args: &[OsString]) -> io::Result<bool> {
        if !is_elevated()? {
            return Ok(false);
        }
        let mut shell_pid = 0;
        unsafe { GetWindowThreadProcessId(GetShellWindow(), Some(&mut shell_pid)) };
        let shell = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, shell_pid) }
            .map_err(win_error)?;
        // SAFETY: OpenProcess returned an owned process handle.
        let shell = unsafe { OwnedHandle::from_raw_handle(shell.0) };
        if process_is_elevated(raw_handle(&shell))? {
            return Err(io::Error::new(io::ErrorKind::PermissionDenied,
                "当前桌面进程具有管理员权限，无法启动普通权限安装器。请在启用 UAC 的普通用户桌面运行安装器。"));
        }
        launch_from_explorer(&std::env::current_exe()?, args)?;
        Ok(true)
    }

    pub fn launch_move_completion(context_json: &str, target_exe: &Path) -> io::Result<()> {
        let file = wide_os(target_exe.as_os_str());
        let mut arguments = wide_os(&quote_arguments(&[
            target_exe.as_os_str().to_owned(),
            OsString::from("--finish-move"),
            OsString::from(context_json),
        ]));
        let directory = wide_os(
            target_exe
                .parent()
                .ok_or_else(|| io::Error::other("目标安装器没有程序目录"))?
                .as_os_str(),
        );
        // Windows initializes the child's standard handles for its new console.
        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut process = PROCESS_INFORMATION::default();
        unsafe {
            CreateProcessW(
                PCWSTR(file.as_ptr()),
                Some(PWSTR(arguments.as_mut_ptr())),
                None,
                None,
                false,
                CREATE_NEW_CONSOLE,
                None,
                PCWSTR(directory.as_ptr()),
                &startup,
                &mut process,
            )
        }
        .map_err(win_error)?;
        // SAFETY: successful CreateProcessW returns two owned handles.
        let _process = unsafe { OwnedHandle::from_raw_handle(process.hProcess.0) };
        let _thread = unsafe { OwnedHandle::from_raw_handle(process.hThread.0) };
        Ok(())
    }

    pub fn wait_for_parent_exit(pid: u32) -> io::Result<()> {
        use windows::Win32::System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE};

        let process = match unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) } {
            Ok(process) => process,
            Err(error) if error.code().0 as u32 & 0xffff == 87 => return Ok(()),
            Err(error) => return Err(win_error(error)),
        };
        // SAFETY: OpenProcess returned a new owned process handle.
        let process = unsafe { OwnedHandle::from_raw_handle(process.0) };
        let wait = unsafe { WaitForSingleObject(raw_handle(&process), 30_000) };
        if wait == WAIT_OBJECT_0 {
            Ok(())
        } else if wait == WAIT_TIMEOUT {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "waiting for the source installer process timed out",
            ))
        } else {
            Err(io::Error::last_os_error())
        }
    }

    /// Formats a restarted-blocked application as `name (PID n)`.
    fn describe_app(app: &windows::Win32::System::RestartManager::RM_PROCESS_INFO) -> String {
        let end = app
            .strAppName
            .iter()
            .position(|unit| *unit == 0)
            .unwrap_or(app.strAppName.len());
        let name = String::from_utf16_lossy(&app.strAppName[..end]);
        format!("{name} (PID {})", app.Process.dwProcessId)
    }

    fn check_resources(files: &[PathBuf], roots: &[PathBuf]) -> io::Result<()> {
        use windows::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS};
        use windows::Win32::System::RestartManager::*;
        let mut handle = 0;
        let mut key = [0u16; 33];
        let result = unsafe { RmStartSession(&mut handle, None, PWSTR(key.as_mut_ptr())) };
        if result != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(result.0 as i32));
        }
        struct Session(u32);
        impl Drop for Session {
            fn drop(&mut self) {
                unsafe {
                    let _ = RmEndSession(self.0);
                }
            }
        }
        let _session = Session(handle);
        let names = files
            .iter()
            .filter(|file| file.is_file())
            .map(|file| wide_os(file.as_os_str()))
            .collect::<Vec<_>>();
        if names.is_empty() {
            return Ok(());
        }
        let pointers = names
            .iter()
            .map(|name| PCWSTR(name.as_ptr()))
            .collect::<Vec<_>>();
        let result = unsafe { RmRegisterResources(handle, Some(&pointers), None, None) };
        if result != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(result.0 as i32));
        }
        let mut apps = Vec::<RM_PROCESS_INFO>::new();
        let mut needed = 0;
        let mut count = 0;
        let mut reboot = 0;
        loop {
            let result = unsafe {
                RmGetList(
                    handle,
                    &mut needed,
                    &mut count,
                    (!apps.is_empty()).then_some(apps.as_mut_ptr()),
                    &mut reboot,
                )
            };
            if result == ERROR_MORE_DATA {
                apps.resize(needed as usize, RM_PROCESS_INFO::default());
                count = needed;
                continue;
            }
            if result != ERROR_SUCCESS {
                return Err(io::Error::from_raw_os_error(result.0 as i32));
            }
            apps.truncate(count as usize);
            break;
        }
        let current_session = process_session_id(unsafe { GetCurrentProcessId() })?;
        let managed = matching_processes(current_session, &[SERVER_EXE, UI_EXE], |path| {
            roots
                .iter()
                .any(|root| same_path(path.parent().unwrap_or(path), root))
        })?;
        let managed_pids: Vec<u32> = managed
            .iter()
            .map(|process| unsafe { GetProcessId(raw_handle(&process.handle)) })
            .collect();
        let blocked = apps
            .iter()
            .filter(|app| {
                app.Process.dwProcessId != std::process::id()
                    && !managed_pids.contains(&app.Process.dwProcessId)
            })
            .map(describe_app)
            .collect::<Vec<_>>();
        if !blocked.is_empty() || reboot != 0 {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!(
                    "请保存工作并关闭占用程序后重新检查，或取消本次升级：{}。系统组件无法释放时，请注销或重启后运行安装器。",
                    blocked.join("、")
                ),
            ));
        }
        Ok(())
    }

    impl PlatformSession {
        pub fn check_resources(&mut self, files: &[PathBuf], roots: &[PathBuf]) -> io::Result<()> {
            check_resources(files, roots)
        }

        /// Requests UAC once and keeps the privileged worker alive until finish.
        pub fn authorize() -> io::Result<Self> {
            if is_elevated()? {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "the interactive installer must run unelevated before authorizing its worker",
                ));
            }

            let parent_pid = unsafe { GetCurrentProcessId() };
            let session_id = process_session_id(parent_pid)?;
            let pipe_name = unique_worker_pipe_name(parent_pid);
            let executable = std::env::current_exe()?;
            let parameters = quote_arguments(&[
                OsString::from("--worker"),
                OsString::from(&pipe_name),
                OsString::from(parent_pid.to_string()),
            ]);
            let worker_process = launch_shell_process(&executable, &parameters, "runas")?;
            let worker_pid = unsafe { GetProcessId(raw_handle(&worker_process)) };
            if worker_pid == 0 {
                return Err(io::Error::last_os_error());
            }

            let mut pipe = PipeStream::server_for_admin_worker(&pipe_name, true, WORKER_TIMEOUT)
                .map_err(pipe_error)?;
            if pipe.client_process_id()? != worker_pid
                || process_session_id(worker_pid)? != session_id
            {
                pipe.shutdown();
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "the named pipe peer is not the elevated worker launched for this session",
                ));
            }

            if !matches!(read_packet(&mut pipe)?, WorkerPacket::Success) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the worker did not accept its installer parent",
                ));
            }

            Ok(Self {
                pipe: Some(pipe),
                worker_process,
            })
        }

        /// Stops only this session's Yivacy runtime processes inside `roots`.
        pub fn stop_runtime(&mut self, roots: &[PathBuf]) -> io::Result<()> {
            let roots = canonical_roots(roots)?;
            let processes = runtime_processes(&roots)?;

            if processes
                .iter()
                .any(|process| file_name_eq(&process.image, SERVER_EXE))
            {
                request_engine_shutdown(&processes);
            }

            for process in &processes {
                let graceful_wait = if file_name_eq(&process.image, SERVER_EXE) {
                    Duration::from_secs(4)
                } else {
                    Duration::from_millis(0)
                };
                stop_process(process, graceful_wait)?;
            }
            Ok(())
        }

        pub fn unregister(&mut self) -> io::Result<()> {
            yivacy_tsf::disable_current_user()
                .map_err(|error| tsf_error("disable current-user TSF profile", error))?;
            self.request(WorkerPacket::Unregister)
        }

        pub fn deploy_program_files(
            &mut self,
            source: &Path,
            destination: &Path,
        ) -> io::Result<()> {
            validate_worker_deploy(source, destination)?;
            self.request(WorkerPacket::Deploy {
                source_dir: source.to_path_buf(),
                destination: destination.to_path_buf(),
            })
        }

        pub fn register(&mut self, dll: &Path) -> io::Result<()> {
            if !is_valid_tsf_dll(dll) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("invalid Yivacy TSF DLL path: {}", dll.display()),
                ));
            }
            self.request(WorkerPacket::Register {
                dll_path: dll.to_path_buf(),
            })
        }

        pub fn enable(&mut self) -> io::Result<()> {
            yivacy_tsf::enable_current_user()
                .map_err(|error| tsf_error("enable current-user TSF profile", error))?;
            self.refresh()
        }

        /// Restarts ctfmon.exe from this interactive session so TSF reloads.
        pub fn refresh(&mut self) -> io::Result<()> {
            let current_session = process_session_id(unsafe { GetCurrentProcessId() })?;
            let system_ctfmon = system_ctfmon_path()?;
            let processes = matching_processes(current_session, &[CTFMON_EXE], |path| {
                same_path(path, &system_ctfmon)
            })?;
            for process in &processes {
                stop_process(process, Duration::from_millis(0))?;
            }
            // ctfmon requests UIAccess. Let the shell obtain its token instead
            // of inheriting the installer's ordinary token via CreateProcess.
            launch_shell_process(&system_ctfmon, OsStr::new(""), "open").map(|_| ())
        }

        pub fn verify(&mut self, dll: &Path) -> io::Result<()> {
            let registered = yivacy_tsf::registered_dll()
                .map_err(|error| tsf_error("verify TSF DLL registration", error))?
                .ok_or_else(|| io::Error::other("the TSF DLL registration is missing"))?;
            if !same_path(&registered, dll) {
                return Err(io::Error::other(format!(
                    "the TSF DLL registration points to {}, expected {}",
                    registered.display(),
                    dll.display()
                )));
            }

            let directory = dll
                .parent()
                .ok_or_else(|| io::Error::other("TSF DLL has no program directory"))?;
            start_runtime(directory)?;
            let deadline = Instant::now() + VERIFY_TIMEOUT;
            wait_for_ipc_ready(&deadline, directory)?;
            Ok(())
        }

        /// Finishes the worker and waits until it releases the installer image.
        pub fn finish(&mut self) -> io::Result<()> {
            if self.pipe.is_none() {
                return Ok(());
            }
            let request_result = self.request(WorkerPacket::Finish);
            let pipe = self.pipe.take().expect("the session still owns its pipe");
            pipe.shutdown();
            drop(pipe);
            let wait_result = wait_process_exit(&self.worker_process);
            request_result.and(wait_result)
        }

        fn request(&mut self, packet: WorkerPacket) -> io::Result<()> {
            let pipe = self
                .pipe
                .as_mut()
                .expect("requests require an open session");
            write_packet(pipe, &packet)?;
            match read_packet(pipe)? {
                WorkerPacket::Success => Ok(()),
                WorkerPacket::Failure { message } => Err(io::Error::other(message)),
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the elevated worker returned an invalid response",
                )),
            }
        }
    }

    impl Drop for PlatformSession {
        fn drop(&mut self) {
            let _ = self.finish();
        }
    }

    pub fn worker_main(pipe_name: &str, parent_pid: u32) -> io::Result<()> {
        if !is_elevated()? {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the installer worker did not receive an elevated token",
            ));
        }

        let worker_pid = unsafe { GetCurrentProcessId() };
        let current_session = process_session_id(worker_pid)?;
        if parent_pid == 0 || process_session_id(parent_pid)? != current_session {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the installer parent is not in the worker's interactive session",
            ));
        }

        let mut pipe = PipeStream::connect(pipe_name, WORKER_TIMEOUT).map_err(pipe_error)?;
        if pipe.server_process_id()? != parent_pid {
            pipe.shutdown();
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the worker pipe server does not match its installer parent PID",
            ));
        }
        write_packet(&mut pipe, &WorkerPacket::Success)?;
        while let Some(payload) =
            read_frame_after_idle(&mut pipe, IPC_TIMEOUT).map_err(pipe_error)?
        {
            let packet = decode_packet(&payload)?;
            let result = match packet {
                WorkerPacket::Deploy {
                    source_dir,
                    destination,
                } => validate_worker_deploy(&source_dir, &destination).and_then(|()| {
                    crate::payload::Package::open(&source_dir)?.deploy_to(&destination)
                }),
                WorkerPacket::Register { dll_path } => {
                    validate_worker_dll(&dll_path).and_then(|()| {
                        yivacy_tsf::register_privileged(&dll_path)
                            .map_err(|error| tsf_error("register privileged TSF service", error))
                    })
                }
                WorkerPacket::Unregister => yivacy_tsf::unregister_privileged()
                    .map_err(|error| tsf_error("unregister privileged TSF service", error)),
                WorkerPacket::Finish => {
                    write_packet(&mut pipe, &WorkerPacket::Success)?;
                    break;
                }
                _ => Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "the installer parent sent an unsupported worker command",
                )),
            };

            match result {
                Ok(()) => write_packet(&mut pipe, &WorkerPacket::Success)?,
                Err(error) => write_packet(
                    &mut pipe,
                    &WorkerPacket::Failure {
                        message: error.to_string(),
                    },
                )?,
            }
        }

        pipe.shutdown();
        Ok(())
    }

    fn launch_from_explorer(executable: &Path, args: &[OsString]) -> io::Result<()> {
        let parameters = quote_arguments(args);
        let initialized = unsafe { OleInitialize(None) };
        initialized.map_err(win_error)?;
        let result = (|| {
            let shell_windows: IShellWindows = unsafe {
                CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER).map_err(win_error)?
            };
            let empty = VARIANT::default();
            let mut desktop_window = 0;
            let dispatch = unsafe {
                shell_windows.FindWindowSW(
                    &empty,
                    &empty,
                    SWC_DESKTOP,
                    &mut desktop_window,
                    SWFO_NEEDDISPATCH,
                )
            }
            .map_err(win_error)?;
            let provider: IServiceProvider = dispatch.cast().map_err(win_error)?;
            let browser: IShellBrowser =
                unsafe { provider.QueryService(&SID_STopLevelBrowser) }.map_err(win_error)?;
            let view = unsafe { browser.QueryActiveShellView() }.map_err(win_error)?;
            let background: IDispatch =
                unsafe { view.GetItemObject(SVGIO_BACKGROUND) }.map_err(win_error)?;
            let folder: IShellFolderViewDual = background.cast().map_err(win_error)?;
            let application = unsafe { folder.Application() }.map_err(win_error)?;
            let shell: IShellDispatch2 = application.cast().map_err(win_error)?;

            let file = BSTR::from(executable.to_string_lossy().as_ref());
            let mut arguments = bstr_variant(BSTR::from(parameters.to_string_lossy().as_ref()));
            let show = integer_variant(1);
            let launch_result =
                unsafe { shell.ShellExecute(&file, &arguments, &empty, &empty, &show) }
                    .map_err(win_error);
            let clear_result = unsafe { VariantClear(&mut arguments) }.map_err(win_error);
            launch_result?;
            clear_result
        })();
        unsafe { OleUninitialize() };
        result
    }

    fn launch_shell_process(
        executable: &Path,
        parameters: &OsStr,
        verb: &str,
    ) -> io::Result<OwnedHandle> {
        use windows::Win32::UI::Shell::{SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS};

        let verb = wide(verb);
        let file = wide_os(executable.as_os_str());
        let params = wide_os(parameters);
        let directory = wide_os(
            executable
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .as_os_str(),
        );
        let mut info = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC,
            lpVerb: PCWSTR(verb.as_ptr()),
            lpFile: PCWSTR(file.as_ptr()),
            lpParameters: PCWSTR(params.as_ptr()),
            lpDirectory: PCWSTR(directory.as_ptr()),
            nShow: 0,
            ..Default::default()
        };
        unsafe { OleInitialize(None) }.map_err(win_error)?;
        let launch_result = unsafe { ShellExecuteExW(&mut info) };
        unsafe { OleUninitialize() };
        launch_result.map_err(|error| {
            io::Error::other(format!(
                "ShellExecuteExW could not start {}: {error}",
                executable.display()
            ))
        })?;
        if info.hProcess.is_invalid() {
            return Err(io::Error::other(
                "ShellExecuteExW did not return a process handle",
            ));
        }
        // SAFETY: ShellExecuteExW returned an owned process handle.
        Ok(unsafe { OwnedHandle::from_raw_handle(info.hProcess.0) })
    }

    fn is_elevated() -> io::Result<bool> {
        process_is_elevated(unsafe { GetCurrentProcess() })
    }

    fn process_is_elevated(process: HANDLE) -> io::Result<bool> {
        use windows::Win32::System::Threading::OpenProcessToken;

        let mut token = HANDLE::default();
        unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) }.map_err(win_error)?;
        // SAFETY: OpenProcessToken returned a new owned token handle.
        let token = unsafe { OwnedHandle::from_raw_handle(token.0) };
        let mut elevation = TOKEN_ELEVATION::default();
        let mut bytes = 0;
        unsafe {
            GetTokenInformation(
                raw_handle(&token),
                TokenElevation,
                Some((&mut elevation as *mut TOKEN_ELEVATION).cast()),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut bytes,
            )
        }
        .map_err(win_error)?;
        Ok(elevation.TokenIsElevated != 0)
    }

    fn unique_worker_pipe_name(parent_pid: u32) -> String {
        let ticks = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let sequence = PIPE_COUNTER.fetch_add(1, Ordering::Relaxed);
        format!(r"\\.\pipe\YivacyIME.Installer.{parent_pid}.{ticks:032x}.{sequence:x}")
    }

    fn process_session_id(pid: u32) -> io::Result<u32> {
        let mut session_id = 0;
        unsafe { ProcessIdToSessionId(pid, &mut session_id) }.map_err(win_error)?;
        Ok(session_id)
    }

    /// Reports whether `path` is an absolute, existing `yivacy_tsf.dll`.
    fn is_valid_tsf_dll(path: &Path) -> bool {
        path.is_absolute() && file_name_eq(path, TSF_DLL) && path.is_file()
    }

    fn validate_worker_deploy(source: &Path, destination: &Path) -> io::Result<()> {
        if source.is_absolute() && destination.is_absolute() {
            return Ok(());
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the worker accepts only absolute deployment paths",
        ))
    }

    fn validate_worker_dll(path: &Path) -> io::Result<()> {
        if is_valid_tsf_dll(path) {
            return Ok(());
        }
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the worker accepts only an existing yivacy_tsf.dll file",
        ))
    }

    fn write_packet(pipe: &mut PipeStream, packet: &WorkerPacket) -> io::Result<()> {
        let payload = serde_json::to_vec(packet).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("worker message encode failed: {error}"),
            )
        })?;
        write_frame_timeout(pipe, &payload, IPC_TIMEOUT).map_err(pipe_error)
    }

    fn read_packet(pipe: &mut PipeStream) -> io::Result<WorkerPacket> {
        let payload = read_frame_timeout(pipe, WORKER_TIMEOUT)
            .map_err(pipe_error)?
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "the elevated worker disconnected",
                )
            })?;
        decode_packet(&payload)
    }

    fn decode_packet(payload: &[u8]) -> io::Result<WorkerPacket> {
        serde_json::from_slice(payload)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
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
            let mut command = Command::new(&executable);
            command
                .current_dir(directory)
                .stdin(std::process::Stdio::null())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .creation_flags(CREATE_NO_WINDOW.0);
            if name == SERVER_EXE {
                let data = yivacy_host::DataRoot::from_path(yivacy_host::default_data_dir())
                    .map_err(|error| {
                        io::Error::other(format!("invalid runtime data directory: {error:?}"))
                    })?;
                command
                    .arg("--data-dir")
                    .arg(data.path())
                    .arg("--log")
                    .arg(data.logs_dir().join("server.log"));
            }
            command.spawn().map_err(|error| {
                io::Error::new(
                    error.kind(),
                    format!("无法启动 {}：{error}", executable.display()),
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
            if !engine_ready {
                match engine_handshake(directory) {
                    Ok(()) => engine_ready = true,
                    Err(error) => last_error = Some(error),
                }
            }
            if engine_ready && !ui_ready {
                match ui_handshake(directory) {
                    Ok(()) => ui_ready = true,
                    Err(error) => last_error = Some(error),
                }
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

    fn engine_handshake(directory: &Path) -> io::Result<()> {
        let mut pipe = PipeStream::connect(ENGINE_PIPE_NAME, IPC_TIMEOUT).map_err(pipe_error)?;
        verify_pipe_image(&pipe, &directory.join(SERVER_EXE))?;
        engine_transport::handshake(&mut pipe, "installer-verify", Instant::now() + IPC_TIMEOUT)
            .map_err(io::Error::from)?;
        match engine_exchange(&mut pipe, &EngineRequest::Status)? {
            EngineResponse::Status(_) => Ok(()),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the engine did not return its status after the hello handshake",
            )),
        }
    }

    fn engine_exchange(
        pipe: &mut PipeStream,
        request: &EngineRequest,
    ) -> io::Result<EngineResponse> {
        engine_transport::exchange(pipe, request, Instant::now() + IPC_TIMEOUT)
            .map_err(io::Error::from)
    }

    fn ui_handshake(directory: &Path) -> io::Result<()> {
        let mut pipe = PipeStream::connect(UI_PIPE_NAME, IPC_TIMEOUT).map_err(pipe_error)?;
        verify_pipe_image(&pipe, &directory.join(UI_EXE))?;
        let hello = UiMessage::Hello {
            client_id: "installer-verify".to_owned(),
        };
        let payload = encode_ui_message(&hello).map_err(|error| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                format!("invalid UI hello: {error:?}"),
            )
        })?;
        write_frame_timeout(&mut pipe, &payload, IPC_TIMEOUT).map_err(pipe_error)?;
        Ok(())
    }

    fn verify_pipe_image(pipe: &PipeStream, expected: &Path) -> io::Result<()> {
        let pid = pipe.server_process_id()?;
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
            .map_err(win_error)?;
        // SAFETY: OpenProcess returned an owned handle.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle.0) };
        let image = query_process_image(&handle)?;
        if !same_path(&image, expected) {
            return Err(io::Error::other(format!(
                "管道连接到 {}，预期为 {}",
                image.display(),
                expected.display()
            )));
        }
        Ok(())
    }

    struct ProcessEntry {
        handle: OwnedHandle,
        image: PathBuf,
    }

    fn runtime_processes(roots: &[PathBuf]) -> io::Result<Vec<ProcessEntry>> {
        let session = process_session_id(unsafe { GetCurrentProcessId() })?;
        matching_processes(session, &[SERVER_EXE, UI_EXE], |path| {
            runtime_image_in_roots(path, roots)
        })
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
                        format!("无法读取 {}：{error}", root.display()),
                    ))
                }
            }
        }
        Ok(canonical)
    }

    fn matching_processes(
        current_session: u32,
        allowed_names: &[&str],
        matches: impl Fn(&Path) -> bool,
    ) -> io::Result<Vec<ProcessEntry>> {
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        let snapshot =
            unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }.map_err(win_error)?;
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
                Err(error) => return Err(win_error(error)),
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
                if let Some(process) = open_process_for_runtime(pid).map_err(|error| {
                    io::Error::new(
                        error.kind(),
                        format!("无法检查 {} (PID {pid})：{error}", name.to_string_lossy()),
                    )
                })? {
                    if allowed(&process.image) && matches(&process.image) {
                        processes.push(process);
                    }
                }
            }
            next = unsafe { Process32NextW(raw_handle(&snapshot), &mut entry) };
        }
        Ok(processes)
    }

    fn open_process_for_runtime(pid: u32) -> io::Result<Option<ProcessEntry>> {
        let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
        let process = match unsafe { OpenProcess(access, false, pid) } {
            Ok(process) => process,
            Err(error) if error.code().0 as u32 & 0xffff == 87 => return Ok(None),
            Err(error) => return Err(win_error(error)),
        };
        // SAFETY: OpenProcess returned a new owned process handle.
        let handle = unsafe { OwnedHandle::from_raw_handle(process.0) };
        let image = query_process_image(&handle)?;
        Ok(Some(ProcessEntry { handle, image }))
    }

    fn query_process_image(handle: &OwnedHandle) -> io::Result<PathBuf> {
        use windows::Win32::System::Threading::{QueryFullProcessImageNameW, PROCESS_NAME_FORMAT};

        let mut path = vec![0u16; 32768];
        let mut length = path.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                raw_handle(handle),
                PROCESS_NAME_FORMAT(0),
                windows::core::PWSTR(path.as_mut_ptr()),
                &mut length,
            )
        }
        .map_err(win_error)?;
        Ok(PathBuf::from(OsString::from_wide(&path[..length as usize])))
    }

    fn runtime_image_in_roots(path: &Path, roots: &[PathBuf]) -> bool {
        path.parent()
            .is_some_and(|parent| roots.iter().any(|root| same_path(parent, root)))
    }

    fn file_name_eq(path: &Path, expected: &str) -> bool {
        path.file_name()
            .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case(expected))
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
        let pid = unsafe { GetProcessId(raw_handle(&process.handle)) };
        let terminate = unsafe { OpenProcess(PROCESS_TERMINATE, false, pid) }.map_err(|error| {
            io::Error::other(format!(
                "无法停止 {} (PID {pid})：{error}",
                process.image.display()
            ))
        })?;
        // SAFETY: OpenProcess returned an owned handle with termination rights.
        let terminate = unsafe { OwnedHandle::from_raw_handle(terminate.0) };
        unsafe { TerminateProcess(raw_handle(&terminate), 1) }.map_err(win_error)?;
        wait_process_exit(&process.handle)
    }

    fn wait_process_exit(process: &OwnedHandle) -> io::Result<()> {
        let wait = unsafe { WaitForSingleObject(raw_handle(process), u32::MAX) };
        if wait == WAIT_OBJECT_0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }

    fn request_engine_shutdown(processes: &[ProcessEntry]) {
        let Ok(mut pipe) = PipeStream::connect(ENGINE_PIPE_NAME, IPC_TIMEOUT) else {
            return;
        };
        let Ok(peer) = pipe.server_process_id() else {
            return;
        };
        if !processes.iter().any(|process| {
            file_name_eq(&process.image, SERVER_EXE)
                && unsafe { GetProcessId(raw_handle(&process.handle)) } == peer
        }) {
            return;
        }
        if engine_transport::handshake(
            &mut pipe,
            "installer-stop-runtime",
            Instant::now() + IPC_TIMEOUT,
        )
        .is_err()
        {
            return;
        }
        let _ = engine_exchange(&mut pipe, &EngineRequest::Shutdown);
    }

    fn system_ctfmon_path() -> io::Result<PathBuf> {
        let windows_directory = std::env::var_os("WINDIR").ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "the Windows directory is unavailable",
            )
        })?;
        // ShellExecuteExW takes a DOS path; canonicalize adds a verbatim prefix.
        Ok(PathBuf::from(windows_directory)
            .join("System32")
            .join(CTFMON_EXE))
    }

    fn quote_arguments(args: &[OsString]) -> OsString {
        let mut output = Vec::new();
        for (index, argument) in args.iter().enumerate() {
            if index != 0 {
                output.push(b' ' as u16);
            }
            output.push(b'"' as u16);
            let input: Vec<u16> = argument.encode_wide().collect();
            let mut backslashes = 0usize;
            for unit in input {
                if unit == b'\\' as u16 {
                    backslashes += 1;
                } else if unit == b'"' as u16 {
                    output.extend(std::iter::repeat_n(b'\\' as u16, backslashes * 2 + 1));
                    output.push(unit);
                    backslashes = 0;
                } else {
                    output.extend(std::iter::repeat_n(b'\\' as u16, backslashes));
                    output.push(unit);
                    backslashes = 0;
                }
            }
            output.extend(std::iter::repeat_n(b'\\' as u16, backslashes * 2));
            output.push(b'"' as u16);
        }
        OsString::from_wide(&output)
    }

    fn wide(value: &str) -> Vec<u16> {
        value.encode_utf16().chain(Some(0)).collect()
    }

    fn wide_os(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(Some(0)).collect()
    }

    fn bstr_variant(value: BSTR) -> VARIANT {
        VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(
                    windows::Win32::System::Variant::VARIANT_0_0 {
                        vt: VT_BSTR,
                        wReserved1: 0,
                        wReserved2: 0,
                        wReserved3: 0,
                        Anonymous: VARIANT_0_0_0 {
                            bstrVal: std::mem::ManuallyDrop::new(value),
                        },
                    },
                ),
            },
        }
    }

    fn integer_variant(value: i32) -> VARIANT {
        VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(
                    windows::Win32::System::Variant::VARIANT_0_0 {
                        vt: VT_I4,
                        wReserved1: 0,
                        wReserved2: 0,
                        wReserved3: 0,
                        Anonymous: VARIANT_0_0_0 { lVal: value },
                    },
                ),
            },
        }
    }

    fn raw_handle(handle: &OwnedHandle) -> HANDLE {
        HANDLE(handle.as_raw_handle())
    }

    fn pipe_error(error: yivacy_winpipe::PipeError) -> io::Error {
        io::Error::other(error)
    }

    fn win_error(error: windows::core::Error) -> io::Error {
        io::Error::other(error)
    }

    fn tsf_error(context: &str, error: windows::core::Error) -> io::Error {
        io::Error::other(format!(
            "{context} failed (HRESULT 0x{:08x}): {error}",
            error.code().0 as u32
        ))
    }

    #[cfg(test)]
    mod tests {
        include!("tests.rs");
        tests!(platform);
    }
}

#[cfg(windows)]
pub use windows_platform::{
    ensure_normal_launch, grant_app_container_read_access, launch_move_completion,
    registered_runtime_dir, wait_for_parent_exit, worker_main, PlatformSession,
};

#[cfg(not(windows))]
pub struct PlatformSession;

#[cfg(not(windows))]
impl PlatformSession {
    pub fn authorize() -> io::Result<Self> {
        unsupported()
    }

    pub fn check_resources(&mut self, _files: &[PathBuf], _roots: &[PathBuf]) -> io::Result<()> {
        unsupported()
    }
    pub fn stop_runtime(&mut self, _roots: &[PathBuf]) -> io::Result<()> {
        unsupported()
    }

    pub fn unregister(&mut self) -> io::Result<()> {
        unsupported()
    }

    pub fn deploy_program_files(&mut self, _source: &Path, _destination: &Path) -> io::Result<()> {
        unsupported()
    }

    pub fn register(&mut self, _dll: &Path) -> io::Result<()> {
        unsupported()
    }

    pub fn enable(&mut self) -> io::Result<()> {
        unsupported()
    }

    pub fn refresh(&mut self) -> io::Result<()> {
        unsupported()
    }

    pub fn verify(&mut self, _dll: &Path) -> io::Result<()> {
        unsupported()
    }

    pub fn finish(&mut self) -> io::Result<()> {
        unsupported()
    }
}

#[cfg(not(windows))]
pub fn registered_runtime_dir() -> io::Result<Option<PathBuf>> {
    unsupported()
}

#[cfg(not(windows))]
pub fn grant_app_container_read_access(_path: &Path) -> io::Result<()> {
    unsupported()
}

#[cfg(not(windows))]
pub fn ensure_normal_launch(_args: &[std::ffi::OsString]) -> io::Result<bool> {
    unsupported()
}

#[cfg(not(windows))]
pub fn worker_main(_pipe_name: &str, _parent_pid: u32) -> io::Result<()> {
    unsupported()
}

#[cfg(not(windows))]
pub fn launch_move_completion(_context_json: &str, _target_exe: &Path) -> io::Result<()> {
    unsupported()
}

#[cfg(not(windows))]
pub fn wait_for_parent_exit(_pid: u32) -> io::Result<()> {
    unsupported()
}

#[cfg(not(windows))]
fn unsupported<T>() -> io::Result<T> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "installer requires Windows",
    ))
}
