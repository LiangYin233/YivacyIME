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
    /// Register the profile, using `YIVACY_TSF_DLL` or the sibling DLL when no path is given.
    Register {
        dll: Option<PathBuf>,
    },
    Unregister,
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

pub(super) fn tsf_activate() -> i32 {
    #[cfg(windows)]
    {
        match yivacy_host::tsf_registration::activate_current_user() {
            Ok(()) => {
                println!("TSF profile activation succeeded");
                0
            }
            Err(error) => {
                eprintln!(
                    "TSF profile activation failed (HRESULT 0x{:08x}): {error}",
                    error.code().0 as u32
                );
                4
            }
        }
    }
    #[cfg(not(windows))]
    {
        eprintln!("TSF profile activation requires a Windows host");
        2
    }
}

#[cfg(any(windows, test))]
fn resolve_tsf_dll_path(
    explicit_path: Option<&Path>,
    env_path: Option<std::ffi::OsString>,
    current_exe: Option<&Path>,
) -> Result<std::path::PathBuf, String> {
    let candidate = if let Some(path) = explicit_path {
        path.to_path_buf()
    } else if let Some(path) = env_path.filter(|value| !value.is_empty()) {
        std::path::PathBuf::from(path)
    } else {
        let exe = current_exe
            .ok_or_else(|| "could not resolve executable path for yivacy_tsf.dll".to_owned())?;
        exe.with_file_name("yivacy_tsf.dll")
    };
    if !candidate.is_file() {
        return Err(format!(
            "TSF DLL not found: {} (pass [dll] or set YIVACY_TSF_DLL)",
            candidate.display()
        ));
    }
    Ok(candidate)
}

pub(super) fn tsf_registration(register: bool, dll_path: Option<&Path>) -> i32 {
    #[cfg(windows)]
    {
        let result = if register {
            let resolved = match resolve_tsf_dll_path(
                dll_path,
                std::env::var_os("YIVACY_TSF_DLL"),
                std::env::current_exe().ok().as_deref(),
            ) {
                Ok(path) => path,
                Err(message) => {
                    eprintln!("TSF profile registration failed: {message}");
                    return 4;
                }
            };
            yivacy_host::tsf_registration::register_privileged(&resolved)
        } else {
            yivacy_host::tsf_registration::unregister_current_user()
        };
        match result {
            Ok(()) => {
                println!(
                    "TSF profile {} succeeded",
                    if register {
                        "registration"
                    } else {
                        "unregistration"
                    }
                );
                0
            }
            Err(error) => {
                eprintln!(
                    "TSF profile {} failed (HRESULT 0x{:08x})",
                    if register {
                        "registration"
                    } else {
                        "unregistration"
                    },
                    error.code().0 as u32
                );
                4
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = register;
        let _ = dll_path;
        eprintln!("TSF profile registration requires a Windows host");
        2
    }
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(host);
}
