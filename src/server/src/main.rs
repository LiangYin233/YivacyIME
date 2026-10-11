//! `yivacy-server`: the Windows process that serves the engine channel.
//!
//! Usage:
//!
//! ```text
//! yivacy-server [--address <host:port>] [--pack <path.yvp>] [--profile <id>] [--data-dir <path>] [--dictionary-id <id>]... [--config-generation <n>] [--log <path>]
//! ```
//!
//! This process is only a server. It parses its command line, opens the
//! algorithm backend through `yivacy-engine`, binds the local HTTP endpoint of
//! the engine channel, and routes validated frames to that backend. No
//! ranking, dictionary, segmentation, or session logic lives here: the
//! input-method algorithm is the library, so rebuilding and restarting this
//! process is what applies an algorithm change.

#[cfg(windows)]
mod server;

use std::path::PathBuf;
use std::process::ExitCode;

use yivacy_ipc::engine::ENGINE_HTTP_ADDR;

/// Usage or unsupported platform.
const EXIT_USAGE: u8 = 2;
/// The HTTP address is already owned by a running server.
const EXIT_ADDRESS_BUSY: u8 = 3;
/// The requested pack could not be verified or loaded.
const EXIT_PACK: u8 = 4;
/// The listener failed after startup.
const EXIT_SERVER: u8 = 5;

struct Options {
    address: String,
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
        address: ENGINE_HTTP_ADDR.to_owned(),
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
            "--address" => {
                options.address = value(index)?;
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
                    "usage: yivacy-server [--address <host:port>] [--pack <path.yvp>] [--profile <id>] [--data-dir <path>] [--dictionary-id <id>]... [--config-generation <n>] [--log <path>]"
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
    use yivacy_engine::{Backend, BackendError, BackendOptions};

    let server_options = server::ServerOptions {
        address: options.address,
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
        Err(server::ServerError::AddressBusy) => {
            eprintln!("yivacy-server: another server already owns the HTTP address");
            ExitCode::from(EXIT_ADDRESS_BUSY)
        }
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
