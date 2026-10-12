//! `yivacy-server`: the Windows process that serves the engine channel.
//!
//! Usage:
//!
//! ```text
//! yivacy-server [--pipe <name>] [--pack <path.yvp>] [--profile <id>] [--data-dir <path>] [--dictionary-id <id>]... [--config-generation <n>] [--log <path>]
//! ```
//!
//! This process parses its command line, opens the server-owned engine host
//! through `yivacy-engine`, binds the local Named Pipe, and routes validated
//! frames to that host. The portable algorithm remains in `yivacy-engine`,
//! while pack loading, learning storage, session ownership, and service
//! lifecycle stay in this process.

#[cfg(windows)]
mod server;

use std::path::PathBuf;
use std::process::ExitCode;

use yivacy_ipc::engine::ENGINE_PIPE_NAME;
#[cfg(windows)]
use yivacy_winpipe::ProcessMutex;

/// Usage or unsupported platform.
const EXIT_USAGE: u8 = 2;
/// The requested pack could not be verified or loaded.
const EXIT_PACK: u8 = 4;
/// The listener failed after startup.
const EXIT_SERVER: u8 = 5;
/// Stable per-user process mutex: all launch paths share one engine server.
const SERVER_MUTEX_NAME: &str = "Local\\YivacyIME-EngineServer-v1";

struct Options {
    pipe_name: String,
    pack: Option<PathBuf>,
    profile: String,
    log: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    dictionary_ids: Vec<String>,
    config_generation: u64,
}

fn main() -> ExitCode {
    let options = match parse(std::env::args().skip(1).collect()) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    run(options)
}

fn parse(args: Vec<String>) -> Result<Options, String> {
    let mut options = Options {
        pipe_name: ENGINE_PIPE_NAME.to_owned(),
        pack: None,
        profile: "pinyin".to_owned(),
        log: None,
        data_dir: None,
        dictionary_ids: Vec::new(),
        config_generation: 0,
    };
    let mut index = 0;
    while index < args.len() {
        let value = |index: usize| {
            args.get(index + 1)
                .cloned()
                .ok_or_else(|| format!("{} needs a value", args[index]))
        };
        match args[index].as_str() {
            "--pipe" => {
                options.pipe_name = value(index)?;
                index += 2;
            }
            "--pack" => {
                options.pack = Some(PathBuf::from(value(index)?));
                index += 2;
            }
            "--profile" => {
                options.profile = value(index)?;
                index += 2;
            }
            "--log" => {
                options.log = Some(PathBuf::from(value(index)?));
                index += 2;
            }
            "--data-dir" => {
                options.data_dir = Some(PathBuf::from(value(index)?));
                index += 2;
            }
            "--dictionary-id" => {
                options.dictionary_ids.push(value(index)?);
                index += 2;
            }
            "--config-generation" => {
                options.config_generation = value(index)?
                    .parse()
                    .map_err(|_| "--config-generation must be numeric".to_owned())?;
                index += 2;
            }
            "--help" | "-h" => {
                return Err(
                    "usage: yivacy-server [--pipe <name>] [--pack <path.yvp>] [--profile <id>] [--data-dir <path>] [--dictionary-id <id>]... [--config-generation <n>] [--log <path>]"
                        .to_owned(),
                );
            }
            other => return Err(format!("unsupported argument: {other}")),
        }
    }
    Ok(options)
}

#[cfg(windows)]
fn run(options: Options) -> ExitCode {
    let _server_mutex = match ProcessMutex::acquire(SERVER_MUTEX_NAME) {
        Ok(Some(mutex)) => mutex,
        Ok(None) => {
            eprintln!("yivacy-server: another server instance is already running");
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!("yivacy-server: could not acquire process mutex ({error})");
            return ExitCode::from(EXIT_SERVER);
        }
    };
    use server::{Backend, BackendError, BackendOptions};

    let server_options = server::ServerOptions {
        pipe_name: options.pipe_name,
        log_path: options.log,
    };
    let backend = match Backend::open(BackendOptions {
        profile_id: options.profile,
        pack: options.pack,
        data_dir: options.data_dir,
        dictionary_ids: options.dictionary_ids,
        config_generation: options.config_generation,
        ..BackendOptions::default()
    }) {
        Ok(backend) => backend,
        Err(BackendError::DataRoot) => {
            eprintln!("yivacy-server: the data directory is not usable");
            return ExitCode::from(EXIT_USAGE);
        }
        Err(failure) => {
            eprintln!("yivacy-server: {failure}");
            return ExitCode::from(EXIT_PACK);
        }
    };
    let status = backend.status();
    println!(
        "yivacy-server {} profile {} generation {} dictionary {} pack {}",
        status.engine_build,
        status.profile_id,
        backend.config_generation(),
        status.dictionary_size,
        status.pack_id.as_deref().unwrap_or("builtin")
    );
    match server::serve(backend, server_options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("yivacy-server: listener stopped ({error})");
            ExitCode::from(EXIT_SERVER)
        }
    }
}

#[cfg(not(windows))]
fn run(_options: Options) -> ExitCode {
    eprintln!("yivacy-server: the engine listener requires a Windows host");
    ExitCode::from(EXIT_USAGE)
}
