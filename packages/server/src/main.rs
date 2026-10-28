//! `yivacy-server`: the Windows process that serves the engine channel.
//!
//! Usage:
//!
//! ```text
//! yivacy-server [--pipe <name>] [--pack <path.yvp>] [--data-dir <path>] [--dictionary-id <id>]... [--config-generation <n>] [--log <path>]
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
    config_generation: u64,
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
                    "usage: yivacy-server [--pipe <name>] [--pack <path.yvp>] [--data-dir <path>] [--dictionary-id <id>]... [--config-generation <n>] [--log <path>]"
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
        parameters: yivacy_host::EngineParameters::default().server,
    };
    let data_dir = options
        .data_dir
        .unwrap_or_else(yivacy_host::default_data_dir);
    let executable = match std::env::current_exe() {
        Ok(executable) => executable,
        Err(error) => return runtime_settings_error(error),
    };
    let runtime_dir = executable
        .parent()
        .expect("the current executable path has a runtime directory");
    let root = match DataRoot::from_path(&data_dir) {
        Ok(root) => root,
        Err(error) => return runtime_settings_error(error),
    };
    let mut backend_options = BackendOptions {
        pack: options.pack,
        default_pack: packaged_default_dictionary_path(runtime_dir),
        dictionary_ids: options.dictionary_ids,
        config_generation: options.config_generation,
        ..BackendOptions::new(data_dir.clone())
    };
    // The server owns persisted runtime settings; launchers only name the data root.
    if backend_options.pack.is_none()
        && backend_options.dictionary_ids.is_empty()
        && backend_options.config_generation == 0
    {
        match root.read_or_create_runtime_config() {
            Ok(config) => {
                server_options.log_level = config.log_level.clone();
                backend_options.dictionary_ids = config.dictionary_ids;
                backend_options.default_dictionary_enabled = config.default_dictionary_enabled;
                backend_options.octagram_model_id = config.octagram_model_id;
                backend_options.config_generation = config.generation;
                backend_options.key_mappings = config.key_mappings;
                backend_options.extensions = config.extensions;
            }
            Err(error) => return runtime_settings_error(error),
        }
    }
    if let Err(error) = root.ensure_layout() {
        return runtime_settings_error(error);
    }
    let builtin_emoji_path = runtime_dir.join(BUILTIN_EMOJI_RESOURCE);
    backend_options.extension_resources =
        match load_extension_resources(&builtin_emoji_path, &root.emoji_overrides_path()) {
            Ok(resources) => resources,
            Err(error) => return runtime_settings_error(error),
        };
    let parameters = match root.read_or_create_engine_parameters() {
        Ok(parameters) => parameters,
        Err(error) => return runtime_settings_error(error),
    };
    server_options.parameters = parameters.server.clone();
    backend_options.parameters = parameters.into();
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
            "yivacy-server version {} commit {} generation {} dictionary {} pack {} learning_available {} pending {}",
            status.engine_version,
            status.engine_commit,
            backend.config_generation(),
            status.dictionary_size,
            status.pack_id.as_deref().unwrap_or("builtin"),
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

const DEFAULT_DICTIONARY_PACK: &str = "yivacyime.yvp";
const BUILTIN_EMOJI_RESOURCE: &str = "assets/extensions/emoji.json";

fn load_extension_resources(
    builtin_path: &Path,
    user_path: &Path,
) -> Result<Arc<yivacy_engine::ExtensionResources>, String> {
    let builtin_json = std::fs::read_to_string(builtin_path)
        .map_err(|error| format!("{}: {error}", builtin_path.display()))?;
    let user_json = match std::fs::read_to_string(user_path) {
        Ok(contents) => Some(contents),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(format!("{}: {error}", user_path.display())),
    };
    let table = yivacy_engine::EmojiTable::from_json(&builtin_json, user_json.as_deref()).map_err(
        |error| {
            format!(
                "{} / {}: {}",
                builtin_path.display(),
                user_path.display(),
                error.code().as_u32()
            )
        },
    )?;
    Ok(Arc::new(yivacy_engine::ExtensionResources::new(
        table,
        yivacy_engine::ModeRegistry::default(),
    )))
}

fn packaged_default_dictionary_path(runtime_dir: &Path) -> Option<PathBuf> {
    let path = runtime_dir.join(DEFAULT_DICTIONARY_PACK);
    path.is_file().then_some(path)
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
