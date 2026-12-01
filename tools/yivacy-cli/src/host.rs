use clap::Subcommand;
use std::path::{Path, PathBuf};

/// Engine control commands.
#[derive(Clone, Copy, Subcommand)]
pub(super) enum EngineCommand {
    /// Print the engine status as JSON.
    Status,
    /// Ask the engine to shut down.
    Stop,
}

/// TSF profile commands.
#[derive(Subcommand)]
pub(super) enum TsfCommand {
    /// Register the profile, using `YIVACY_TSF_DLL` / `YIVACY_TSF_DLL_X86` or sibling DLLs when no paths are given.
    Register {
        dll: Option<PathBuf>,
        #[arg(long)]
        dll_x86: Option<PathBuf>,
    },
    /// Unregister the TSF profile (`--machine` skips per-user profile disabling).
    Unregister {
        #[arg(long)]
        machine: bool,
    },
    /// Enable the registered profile for the current user.
    Enable,
    /// Disable the registered profile for the current user.
    Disable,
    Activate,
}

/// Reports or stops the algorithm backend process over the engine channel.
pub(super) fn engine_command(command: EngineCommand) -> i32 {
    #[cfg(windows)]
    {
        use std::time::Duration;
        use yivacy_ipc::engine::{EngineRequest, EngineResponse};
        use yivacy_winpipe::engine::{exchange_once, ExchangeError};

        let (name, request) = match command {
            EngineCommand::Status => ("status", EngineRequest::Status),
            EngineCommand::Stop => ("stop", EngineRequest::Shutdown { include_ui: false }),
        };
        match exchange_once(
            "yivacy-cli",
            &request,
            Duration::from_millis(500),
            Duration::from_secs(5),
        ) {
            Ok(EngineResponse::Status(status)) => match serde_json::to_string_pretty(&status) {
                Ok(json) => {
                    println!("{json}");
                    0
                }
                Err(_) => 2,
            },
            Ok(EngineResponse::Shutdown) => {
                println!("engine shutdown requested on the Named Pipe");
                0
            }
            Ok(other) => {
                eprintln!("unexpected engine response: {other:?}");
                5
            }
            Err(ExchangeError::Connect(_)) => {
                eprintln!("no engine is listening on the Named Pipe");
                5
            }
            Err(error) => {
                eprintln!("engine {name} failed: {error}");
                5
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = command;
        eprintln!("engine commands require a Windows host");
        2
    }
}

pub(super) fn run_tsf(command: TsfCommand) -> i32 {
    #[cfg(windows)]
    {
        use yivacy_host::tsf_registration;

        let (action, result) = match command {
            TsfCommand::Register { dll, dll_x86 } => {
                let resolved_x64 = match resolve_tsf_dll_path(
                    dll.as_deref(),
                    std::env::var_os("YIVACY_TSF_DLL"),
                    std::env::current_exe().ok().as_deref(),
                ) {
                    Ok(path) => path,
                    Err(message) => {
                        eprintln!("TSF profile registration failed: {message}");
                        return 4;
                    }
                };
                let resolved_x86 = match resolve_tsf_dll_x86_path(
                    dll_x86.as_deref(),
                    std::env::var_os("YIVACY_TSF_DLL_X86"),
                    &resolved_x64,
                ) {
                    Ok(path) => path,
                    Err(message) => {
                        eprintln!("TSF profile registration failed: {message}");
                        return 4;
                    }
                };
                (
                    "registration",
                    tsf_registration::register_privileged(&resolved_x64, &resolved_x86),
                )
            }
            TsfCommand::Unregister { machine } => (
                "unregistration",
                if machine {
                    tsf_registration::unregister_privileged()
                } else {
                    tsf_registration::unregister_current_user()
                },
            ),
            TsfCommand::Enable => (
                "current-user profile enabling",
                tsf_registration::enable_current_user(),
            ),
            TsfCommand::Disable => (
                "current-user profile disabling",
                tsf_registration::disable_current_user(),
            ),
            TsfCommand::Activate => ("activation", tsf_registration::activate_current_user()),
        };
        match result {
            Ok(()) => {
                println!("TSF profile {action} succeeded");
                0
            }
            Err(error) => {
                eprintln!(
                    "TSF profile {action} failed (HRESULT 0x{:08x}): {error}",
                    error.code().0 as u32
                );
                4
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = command;
        eprintln!("TSF commands require a Windows host");
        2
    }
}

#[cfg(any(windows, test))]
fn resolve_dll_candidate(
    explicit_path: Option<&Path>,
    env_path: Option<std::ffi::OsString>,
    fallback: impl FnOnce() -> Result<std::path::PathBuf, String>,
    label: &str,
    hint: &str,
) -> Result<std::path::PathBuf, String> {
    let candidate = if let Some(path) = explicit_path {
        path.to_path_buf()
    } else if let Some(path) = env_path.filter(|value| !value.is_empty()) {
        std::path::PathBuf::from(path)
    } else {
        fallback()?
    };
    if !candidate.is_file() {
        return Err(format!(
            "{label} not found: {} ({hint})",
            candidate.display()
        ));
    }
    Ok(candidate)
}

#[cfg(any(windows, test))]
fn resolve_tsf_dll_path(
    explicit_path: Option<&Path>,
    env_path: Option<std::ffi::OsString>,
    current_exe: Option<&Path>,
) -> Result<std::path::PathBuf, String> {
    resolve_dll_candidate(
        explicit_path,
        env_path,
        || {
            current_exe
                .map(|exe| exe.with_file_name("yivacy_tsf.dll"))
                .ok_or_else(|| "could not resolve executable path for yivacy_tsf.dll".to_owned())
        },
        "TSF DLL",
        "pass [dll] or set YIVACY_TSF_DLL",
    )
}

#[cfg(any(windows, test))]
fn resolve_tsf_dll_x86_path(
    explicit_path: Option<&Path>,
    env_path: Option<std::ffi::OsString>,
    dll_x64: &Path,
) -> Result<std::path::PathBuf, String> {
    resolve_dll_candidate(
        explicit_path,
        env_path,
        || Ok(dll_x64.with_file_name("yivacy_tsf_x86.dll")),
        "32-bit TSF DLL",
        "pass --dll-x86 or set YIVACY_TSF_DLL_X86",
    )
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(host);
}
