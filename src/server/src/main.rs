//! `yivacy-server`: the Windows process that serves the engine channel.
//!
//! Usage:
//!
//! ```text
//! yivacy-server [--pipe <name>] [--pack <path.yvp>] [--profile <id>] [--data-dir <path>] [--dictionary-id <id>]... [--config-generation <n>] [--log <path>]
//! ```
//!
//! This process parses its command line, opens the engine service through
//! `yivacy-engine`, binds the local Named Pipe, and routes validated frames to
//! that service. The engine facade remains portable; this process owns the
//! Named Pipe listener and process lifecycle.

#[cfg(windows)]
#[path = "../../shared/host_data.rs"]
mod host_data;
#[path = "../../shared/log_timestamp.rs"]
mod log_timestamp;
#[cfg(windows)]
mod server;

use std::path::PathBuf;
use std::process::ExitCode;

use yivacy_engine::DataRoot;
use yivacy_ipc::engine::ENGINE_PIPE_NAME;
#[cfg(windows)]
use yivacy_ipc::transport::ProcessMutex;

/// Usage or unsupported platform.
const EXIT_USAGE: u8 = 2;
/// The requested pack could not be verified or loaded.
const EXIT_PACK: u8 = 4;
/// The listener failed after startup.
const EXIT_SERVER: u8 = 5;
/// Stable per-user process mutex: all launch paths share one engine server.
const SERVER_MUTEX_NAME: &str = "Local\\YivacyIME-EngineServer-v4";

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
            eprintln!("{}", log_timestamp::timestamped(&message));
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
    // Custom endpoints used by diagnostics/tests own a separate instance.
    let mutex_name = if options.pipe_name == ENGINE_PIPE_NAME {
        SERVER_MUTEX_NAME.to_owned()
    } else {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        options.pipe_name.hash(&mut hash);
        format!("{SERVER_MUTEX_NAME}-{:016x}", hash.finish())
    };
    let _server_mutex = match ProcessMutex::acquire(&mutex_name) {
        Ok(Some(mutex)) => mutex,
        Ok(None) => {
            eprintln!(
                "{}",
                log_timestamp::timestamped(
                    "yivacy-server: another server instance is already running"
                )
            );
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            eprintln!(
                "{}",
                log_timestamp::timestamped(&format!(
                    "yivacy-server: could not acquire process mutex ({error})"
                ))
            );
            return ExitCode::from(EXIT_SERVER);
        }
    };
    use server::{Backend, BackendError, BackendOptions};

    let mut server_options = server::ServerOptions {
        pipe_name: options.pipe_name,
        log_path: options.log,
        log_level: "warn".to_owned(),
    };
    let data_dir = options.data_dir.unwrap_or_else(host_data::default_data_dir);
    let mut backend_options = BackendOptions {
        profile_id: options.profile,
        pack: options.pack,
        dictionary_ids: options.dictionary_ids,
        config_generation: options.config_generation,
        ..BackendOptions::new(data_dir.clone())
    };
    // The server owns persisted runtime settings; launchers only name the data root.
    if backend_options.pack.is_none()
        && backend_options.dictionary_ids.is_empty()
        && backend_options.config_generation == 0
    {
        let root = match DataRoot::from_path(&data_dir) {
            Ok(root) => root,
            Err(error) => {
                eprintln!(
                    "{}",
                    log_timestamp::timestamped(&format!(
                        "yivacy-server: runtime settings are not usable ({error:?})"
                    ))
                );
                return ExitCode::from(EXIT_USAGE);
            }
        };
        match root.read_runtime_config() {
            Ok(Some(config)) => {
                server_options.log_level = config.log_level.clone();
                backend_options.profile_id = config.profile_id;
                backend_options.dictionary_ids = config.dictionary_ids;
                backend_options.config_generation = config.generation;
                backend_options.learning_enabled = config.learning_enabled;
                backend_options.max_correction_edits = config.max_correction_edits;
            }
            Ok(None) => {}
            Err(error) => {
                eprintln!(
                    "{}",
                    log_timestamp::timestamped(&format!(
                        "yivacy-server: runtime settings are not usable ({error:?})"
                    ))
                );
                return ExitCode::from(EXIT_USAGE);
            }
        }
    }
    let backend = match Backend::open(backend_options) {
        Ok(backend) => backend,
        Err(BackendError::DataRoot) => {
            eprintln!(
                "{}",
                log_timestamp::timestamped("yivacy-server: the data directory is not usable")
            );
            return ExitCode::from(EXIT_USAGE);
        }
        Err(failure) => {
            eprintln!(
                "{}",
                log_timestamp::timestamped(&format!("yivacy-server: {failure}"))
            );
            return ExitCode::from(EXIT_PACK);
        }
    };
    let status = backend.status();
    println!(
        "{}",
        log_timestamp::timestamped(&format!(
            "yivacy-server {} profile {} generation {} dictionary {} pack {}",
            status.engine_build,
            status.profile_id,
            backend.config_generation(),
            status.dictionary_size,
            status.pack_id.as_deref().unwrap_or("builtin")
        ))
    );
    match server::serve(backend, server_options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!(
                "{}",
                log_timestamp::timestamped(&format!("yivacy-server: listener stopped ({error})"))
            );
            ExitCode::from(EXIT_SERVER)
        }
    }
}

#[cfg(not(windows))]
fn run(_options: Options) -> ExitCode {
    eprintln!(
        "{}",
        log_timestamp::timestamped("yivacy-server: the engine listener requires a Windows host")
    );
    ExitCode::from(EXIT_USAGE)
}
