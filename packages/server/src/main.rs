//! `yivacy-server`: the Windows process that serves the engine channel.
//!
//! Usage:
//!
//! ```text
//! yivacy-server [--dictionary <path.bin>] [--data-dir <path>] [--log <path>]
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
#[cfg(windows)]
use yivacy_winpipe::ProcessMutex;

/// Usage or unsupported platform.
const EXIT_USAGE: u8 = 2;
/// The dictionary image could not be loaded.
const EXIT_DICTIONARY: u8 = 4;
/// The listener failed after startup.
const EXIT_SERVER: u8 = 5;
/// An Octagram grammar could not be validated.
const EXIT_OCTAGRAM: u8 = 6;
/// Stable per-user process mutex: all launch paths share one engine server.
const SERVER_MUTEX_NAME: &str = "Local\\YivacyIME-EngineServer";

struct Options {
    dictionary: Option<PathBuf>,
    log: Option<PathBuf>,
    data_dir: Option<PathBuf>,
}

/// Writes one timestamped diagnostic line to stderr.
fn report(message: impl std::fmt::Display) {
    eprintln!("{}", log_timestamp::timestamped(&message.to_string()));
}

fn runtime_settings_error(error: impl std::fmt::Debug) -> ExitCode {
    report(format!(
        "yivacy-server: runtime settings are not usable ({error:?})"
    ));
    ExitCode::from(EXIT_USAGE)
}

fn main() -> ExitCode {
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    match arguments.first().map(String::as_str) {
        Some("--validate-engine-config") => {
            return validate_engine_config_arguments(&arguments[1..]);
        }
        Some("--print-default-engine-config") => {
            println!(
                "{}",
                serde_json::to_string_pretty(&yivacy_host::EngineConfig::default())
                    .expect("default parameters serialize")
            );
            return ExitCode::SUCCESS;
        }
        Some("--validate-octagram") => return validate_octagram_arguments(&arguments[1..]),
        _ => {}
    }
    let options = match parse(arguments) {
        Ok(options) => options,
        Err(message) => {
            report(message);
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
        .and_then(|bytes| yivacy_host::EngineConfig::from_json(&bytes));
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
        report("--validate-octagram needs at least one .gram path");
        return ExitCode::from(EXIT_USAGE);
    }
    for path in paths {
        if let Err(error) = yivacy_engine::validate_octagram_file(path) {
            report(format!(
                "Octagram model validation failed for {path} ({})",
                error.code().as_u32()
            ));
            return ExitCode::from(EXIT_OCTAGRAM);
        }
    }
    ExitCode::SUCCESS
}

fn parse(args: Vec<String>) -> Result<Options, String> {
    let mut options = Options {
        dictionary: None,
        log: None,
        data_dir: None,
    };
    let mut index = 0;
    while index < args.len() {
        let value = |index: usize| {
            args.get(index + 1)
                .cloned()
                .ok_or_else(|| format!("{} needs a value", args[index]))
        };
        match args[index].as_str() {
            "--dictionary" => {
                options.dictionary = Some(PathBuf::from(value(index)?));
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
            "--help" | "-h" => {
                return Err(
                    "usage: yivacy-server [--dictionary <path.bin>] [--data-dir <path>] [--log <path>]"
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
            report("yivacy-server: another server instance is already running");
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            report(format!(
                "yivacy-server: could not acquire process mutex ({error})"
            ));
            return ExitCode::from(EXIT_SERVER);
        }
    };
    use server::{EngineHost, HostOptions};

    let mut server_options = server::ServerOptions {
        log_path: options.log,
        log_level: "warn".to_owned(),
        parameters: yivacy_host::ServerParameters::DEFAULT,
    };
    let data_dir = options
        .data_dir
        .unwrap_or_else(yivacy_host::default_data_dir);
    let root = match DataRoot::from_path(&data_dir) {
        Ok(root) => root,
        Err(error) => return runtime_settings_error(error),
    };
    let mut transaction = root.transaction();
    if let Err(error) = transaction.ensure_layout() {
        return runtime_settings_error(error);
    }
    let mut host_options = HostOptions {
        dictionary: options.dictionary,
        ..HostOptions::default()
    };
    // The server owns persisted runtime settings; launchers only name the data
    // root and, for tests, one explicit dictionary image.
    match transaction.read_or_create_runtime_config() {
        Ok(config) => {
            server_options.log_level = config.log_level.clone();
            host_options.octagram_model_id = config.octagram_model_id;
            host_options.key_mappings = config.key_mappings;
            host_options.extensions = config.extensions;
        }
        Err(error) => return runtime_settings_error(error),
    }
    host_options.extension_resources =
        match load_extension_resources(BUILTIN_EMOJI_JSON, &root.emoji_overrides_path()) {
            Ok(resources) => resources,
            Err(error) => return runtime_settings_error(error),
        };
    let (engine_parameters, server_parameters) =
        match transaction.read_or_create_engine_parameters() {
            Ok(config) => config.into_parts(),
            Err(error) => return runtime_settings_error(error),
        };
    server_options.parameters = server_parameters;
    host_options.parameters = Arc::new(engine_parameters);
    let host = match EngineHost::open_with_transaction(host_options, &transaction) {
        Ok(host) => host,
        Err(failure) => {
            report(format!("yivacy-server: {failure}"));
            return ExitCode::from(EXIT_DICTIONARY);
        }
    };
    drop(transaction);
    let status = host.status();
    println!(
        "{}",
        log_timestamp::timestamped(&format!(
            "yivacy-server version {} commit {} dictionary {} image {} learning_available {} pending {}",
            status.engine_version,
            status.engine_commit,
            status.dictionary_size,
            status.pack_id.as_deref().unwrap_or("none"),
            status.learning_available,
            status.learning_pending
        ))
    );
    match server::serve(host, server_options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            report(format!("yivacy-server: listener stopped ({error})"));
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
    let mut modes = yivacy_engine::ModeRegistry::new();
    modes
        .register(
            "time",
            Arc::new(yivacy_engine::TimeModeProvider::new(|| {
                let now = log_timestamp::local_date_time();
                yivacy_engine::LocalDateTime {
                    year: now.year,
                    month: now.month,
                    day: now.day,
                    weekday: now.weekday,
                    hour: now.hour,
                    minute: now.minute,
                    second: now.second,
                    utc_offset_minutes: now.utc_offset_minutes,
                    unix_seconds: now.unix_seconds,
                }
            })),
        )
        .map_err(|error| format!("time mode registration failed: {}", error.code().as_u32()))?;
    modes
        .register("num", Arc::new(yivacy_engine::NumModeProvider))
        .map_err(|error| format!("num mode registration failed: {}", error.code().as_u32()))?;
    Ok(Arc::new(yivacy_engine::ExtensionResources::new(
        table, modes,
    )))
}

#[cfg(not(windows))]
fn run(_options: Options) -> ExitCode {
    report("yivacy-server: the engine listener requires a Windows host");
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
