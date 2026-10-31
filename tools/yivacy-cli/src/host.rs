use std::path::Path;

/// Reports or stops the algorithm backend process over the engine channel.
pub(super) fn engine_command(command: &str) -> i32 {
    #[cfg(windows)]
    {
        use std::time::Duration;
        use yivacy_ipc::engine::{EngineRequest, EngineResponse};
        use yivacy_tsf::engine_client::EngineClient;

        let client = match EngineClient::start("yivacy-cli") {
            Ok(client) => client,
            Err(error) => {
                eprintln!("engine client startup failed ({error})");
                return 2;
            }
        };
        if !client.wait_connected(Duration::from_millis(500)) {
            eprintln!("no engine is listening on the Named Pipe");
            return 5;
        }
        let request = match command {
            "status" => EngineRequest::Status,
            "stop" => EngineRequest::Shutdown,
            other => {
                eprintln!("unsupported engine command: {other} (expected status or stop)");
                return 2;
            }
        };
        match client.request(&request) {
            Ok(EngineResponse::Status(status)) => {
                match serde_json::to_string_pretty(&status.status) {
                    Ok(json) => {
                        println!("{json}");
                        0
                    }
                    Err(_) => 2,
                }
            }
            Ok(EngineResponse::Shutdown) => {
                println!("engine shutdown requested on the Named Pipe");
                0
            }
            Ok(other) => {
                eprintln!("unexpected engine response: {other:?}");
                5
            }
            Err(error) => {
                eprintln!("engine {command} failed: {error}");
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
        match yivacy_tsf::activate_current_user() {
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

pub(super) fn tsf_registration(register: bool, dll_path: Option<&Path>) -> i32 {
    #[cfg(windows)]
    {
        let result = if register {
            dll_path.map_or_else(
                yivacy_tsf::register_current_user,
                yivacy_tsf::register_current_user_at,
            )
        } else {
            yivacy_tsf::unregister_current_user()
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
