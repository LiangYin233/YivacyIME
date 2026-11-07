//! `yivacy-server`: the Windows process that serves the engine channel.
//!
//! Usage:
//!
//! ```text
//! yivacy-server [--pipe <name>] [--pack <path.yvp>] [--data-dir <path>] [--dictionary-id <id>]... [--log <path>]
//! yivacy-server --validate-octagram <path.gram> [path.gram...]
//! ```
//!
//! This process parses its command line, opens the engine service through
//! `yivacy-engine`, binds the local Named Pipe, and routes validated frames to
//! that service. The engine facade remains portable; this process owns the
//! Named Pipe listener and process lifecycle.

use yivacy_host::log_timestamp;

#[cfg(windows)]
mod server;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

#[cfg(windows)]
use yivacy_host::DataRoot;
use yivacy_ipc::engine::ENGINE_PIPE_NAME;
#[cfg(windows)]
use yivacy_winpipe::ProcessMutex;

/// Usage or unsupported platform.
const EXIT_USAGE: u8 = 2;
/// The requested pack could not be verified or loaded.
const EXIT_PACK: u8 = 4;
/// The listener failed after startup.
const EXIT_SERVER: u8 = 5;
/// An Octagram grammar could not be validated.
const EXIT_OCTAGRAM: u8 = 6;
/// Stable per-user process mutex: all launch paths share one engine server.
const SERVER_MUTEX_NAME: &str = "Local\\YivacyIME-EngineServer-v4";

struct Options {
    pipe_name: String,
    pack: Option<PathBuf>,
    log: Option<PathBuf>,
    data_dir: Option<PathBuf>,
    dictionary_ids: Vec<String>,
}

fn runtime_settings_error(error: impl std::fmt::Debug) -> ExitCode {
    eprintln!(
        "{}",
        log_timestamp::timestamped(&format!(
            "yivacy-server: runtime settings are not usable ({error:?})"
        ))
    );
    ExitCode::from(EXIT_USAGE)
}

fn main() -> ExitCode {
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    if arguments
        .first()
        .is_some_and(|argument| argument == "--validate-engine-config")
    {
        return validate_engine_config_arguments(&arguments[1..]);
    }
    if arguments
        .first()
        .is_some_and(|argument| argument == "--print-default-engine-config")
    {
        println!(
            "{}",
            serde_json::to_string_pretty(&yivacy_host::EngineParameters::default())
                .expect("default parameters serialize")
        );
        return ExitCode::SUCCESS;
    }
    if arguments
        .first()
        .is_some_and(|argument| argument == "--validate-octagram")
    {
        return validate_octagram_arguments(&arguments[1..]);
    }
    let options = match parse(arguments) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("{}", log_timestamp::timestamped(&message));
            return ExitCode::from(EXIT_USAGE);
        }
    };
    run(options)
}

fn validate_engine_config_arguments(paths: &[String]) -> ExitCode {
    if paths.len() != 1 {
        eprintln!("usage: yivacy-server --validate-engine-config <engine.json>");
        return ExitCode::from(EXIT_USAGE);
    }
    let result = std::fs::read(&paths[0])
        .map_err(|error| error.to_string())
        .and_then(|bytes| yivacy_host::EngineParameters::from_json(&bytes));
    match result {
        Ok(_) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{}: {error}", paths[0]);
            ExitCode::from(EXIT_USAGE)
        }
    }
}

fn validate_octagram_arguments(paths: &[String]) -> ExitCode {
    if paths.is_empty() {
        eprintln!(
            "{}",
            log_timestamp::timestamped("--validate-octagram needs at least one .gram path")
        );
        return ExitCode::from(EXIT_USAGE);
    }
    for path in paths {
        if let Err(error) = yivacy_engine::validate_octagram_file(path) {
            eprintln!(
                "{}",
                log_timestamp::timestamped(&format!(
                    "Octagram model validation failed for {path} ({})",
                    error.code().as_u32()
                ))
            );
            return ExitCode::from(EXIT_OCTAGRAM);
        }
    }
    ExitCode::SUCCESS
}

fn parse(args: Vec<String>) -> Result<Options, String> {
    let mut options = Options {
        pipe_name: ENGINE_PIPE_NAME.to_owned(),
        pack: None,
        log: None,
        data_dir: None,
        dictionary_ids: Vec::new(),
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
            "--help" | "-h" => {
                return Err(
                    "usage: yivacy-server [--pipe <name>] [--pack <path.yvp>] [--data-dir <path>] [--dictionary-id <id>]... [--log <path>]"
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
    use server::{Backend, BackendOptions};

    let mut server_options = server::ServerOptions {
        pipe_name: options.pipe_name,
        log_path: options.log,
        log_level: "warn".to_owned(),
        parameters: yivacy_host::EngineParameters::default().server,
    };
    let data_dir = options
        .data_dir
        .unwrap_or_else(yivacy_host::default_data_dir);
    let root = match DataRoot::from_path(&data_dir) {
        Ok(root) => root,
        Err(error) => return runtime_settings_error(error),
    };
    let database_owner = match yivacy_host::DatabaseOwner::acquire(&root.user_db()) {
        Ok(Some(owner)) => owner,
        Ok(None) | Err(_) => {
            eprintln!(
                "{}",
                log_timestamp::timestamped(
                    "yivacy-server: the learning database is already owned or cannot be locked"
                )
            );
            return ExitCode::from(EXIT_PACK);
        }
    };
    let mut transaction = match root.transaction() {
        Ok(transaction) => transaction,
        Err(error) => return runtime_settings_error(error),
    };
    if let Err(error) = transaction.ensure_layout() {
        return runtime_settings_error(error);
    }
    let mut backend_options = BackendOptions {
        pack: options.pack,
        dictionary_ids: options.dictionary_ids,
        #[cfg(test)]
        data_dir,
        ..BackendOptions::default()
    };
    // The server owns persisted runtime settings; launchers only name the data root.
    if backend_options.pack.is_none() && backend_options.dictionary_ids.is_empty() {
        match transaction.read_or_create_runtime_config() {
            Ok(config) => {
                server_options.log_level = config.log_level.clone();
                backend_options.dictionary_ids = config.dictionary_ids;
                backend_options.octagram_model_id = config.octagram_model_id;
                backend_options.key_mappings = config.key_mappings;
                backend_options.extensions = config.extensions;
            }
            Err(error) => return runtime_settings_error(error),
        }
    }
    backend_options.extension_resources =
        match load_extension_resources(BUILTIN_EMOJI_JSON, &root.emoji_overrides_path()) {
            Ok(resources) => resources,
            Err(error) => return runtime_settings_error(error),
        };
    let parameters = match transaction.read_or_create_engine_parameters() {
        Ok(parameters) => parameters,
        Err(error) => return runtime_settings_error(error),
    };
    server_options.parameters = parameters.server.clone();
    backend_options.parameters = parameters.into();
    let backend = match Backend::open_with_lease(backend_options, database_owner, &transaction) {
        Ok(backend) => backend,
        Err(failure) => {
            eprintln!(
                "{}",
                log_timestamp::timestamped(&format!("yivacy-server: {failure}"))
            );
            return ExitCode::from(EXIT_PACK);
        }
    };
    drop(transaction);
    let status = backend.status();
    println!(
        "{}",
        log_timestamp::timestamped(&format!(
            "yivacy-server version {} commit {} dictionary {} pack {} learning_available {} pending {}",
            status.engine_version,
            status.engine_commit,
            status.dictionary_size,
            status.pack_id.as_deref().unwrap_or("none"),
            status.learning_available,
            status.learning_pending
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

const BUILTIN_EMOJI_JSON: &str = include_str!("../../../assets/extensions/emoji.json");

fn load_extension_resources(
    builtin_json: &str,
    user_path: &Path,
) -> Result<Arc<yivacy_engine::ExtensionResources>, String> {
    let user_json = match std::fs::read_to_string(user_path) {
        Ok(contents) => Some(contents),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("{}: {error}", user_path.display())),
    };
    let table = yivacy_engine::EmojiTable::from_json(builtin_json, user_json.as_deref())
        .map_err(|error| format!("{}: {}", user_path.display(), error.code().as_u32()))?;
    Ok(Arc::new(yivacy_engine::ExtensionResources::new(
        table,
        yivacy_engine::ModeRegistry::default(),
    )))
}

#[cfg(not(windows))]
fn run(_options: Options) -> ExitCode {
    eprintln!(
        "{}",
        log_timestamp::timestamped("yivacy-server: the engine listener requires a Windows host")
    );
    ExitCode::from(EXIT_USAGE)
}

#[cfg(test)]
#[path = "../build.rs"]
mod build_metadata;

#[cfg(test)]
mod tests {
    include!("tests.rs");
    tests!(main);
}
