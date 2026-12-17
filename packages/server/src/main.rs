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
mod host;
#[cfg(windows)]
mod server;

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

#[cfg(windows)]
use yivacy_host::DataRoot;
#[cfg(windows)]
use yivacy_winpipe::{ProcessMutex, ENGINE_SERVER_MUTEX_NAME, UI_MUTEX_NAME};

/// Usage or unsupported platform.
const EXIT_USAGE: u8 = 2;
/// The dictionary image could not be loaded.
const EXIT_DICTIONARY: u8 = 4;
/// The listener failed after startup.
const EXIT_SERVER: u8 = 5;
/// An Octagram grammar could not be validated.
const EXIT_OCTAGRAM: u8 = 6;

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

#[cfg(windows)]
pub(crate) fn sibling_ui_executable() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let directory = exe.parent()?;
    Some(directory.join("yivacy-ui.exe"))
}

#[cfg(windows)]
pub(crate) fn spawn_ui_process(logs_dir: Option<&Path>, open_target: Option<host::UiOpenTarget>) {
    let Some(ui_path) = sibling_ui_executable() else {
        return;
    };
    if !ui_path.is_file() || (open_target.is_none() && ProcessMutex::exists(UI_MUTEX_NAME)) {
        return;
    }
    let Some(directory) = ui_path.parent() else {
        return;
    };
    let mut command = if let Some(logs_dir) = logs_dir {
        let _ = std::fs::create_dir_all(logs_dir);
        let log_path = logs_dir.join("ui.log");
        match yivacy_host::process::logged_command(&ui_path, directory, &log_path) {
            Ok(command) => command,
            Err(_) => yivacy_host::process::hidden_null_command(&ui_path, directory),
        }
    } else {
        yivacy_host::process::hidden_null_command(&ui_path, directory)
    };
    if let Some(target) = open_target {
        command.arg(match target {
            host::UiOpenTarget::Settings => "--settings",
            host::UiOpenTarget::Guide => "--guide",
        });
    }
    if let Err(error) = command.spawn() {
        report(format!(
            "yivacy-server: failed to spawn UI process ({error})"
        ));
    }
}

fn main() -> ExitCode {
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    if arguments.first().map(String::as_str) == Some("--validate-octagram") {
        return validate_octagram_arguments(&arguments[1..]);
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

fn validate_octagram_arguments(paths: &[String]) -> ExitCode {
    if paths.is_empty() {
        report("--validate-octagram needs at least one .gram path");
        return ExitCode::from(EXIT_USAGE);
    }
    for path in paths {
        let result = std::fs::read(path)
            .map_err(|_| yivacy_engine::YivacyError::new(yivacy_engine::ErrorCode::Io))
            .and_then(|bytes| yivacy_engine::validate_octagram_bytes(&bytes));
        if let Err(error) = result {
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
    let _server_mutex = match ProcessMutex::acquire(ENGINE_SERVER_MUTEX_NAME) {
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
    use host::{EngineHost, HostOptions};

    let data_dir = options
        .data_dir
        .unwrap_or_else(yivacy_host::default_data_dir);
    let root = match DataRoot::from_path(&data_dir) {
        Ok(root) => root,
        Err(error) => return runtime_settings_error(error),
    };
    let logs_dir = root.logs_dir().to_path_buf();
    let mut server_options = server::ServerOptions {
        log_path: options.log,
        logs_dir: Some(logs_dir.clone()),
        log_level: "warn".to_owned(),
        parameters: yivacy_host::ServerParameters::DEFAULT,
    };
    let mut transaction = root.transaction();
    if let Err(error) = transaction.ensure_layout() {
        return runtime_settings_error(error);
    }
    let test_dictionary = options.dictionary.is_some();
    let mut host_options = HostOptions {
        dictionary: options.dictionary,
        ..HostOptions::default()
    };
    match transaction.read_or_create_runtime_config() {
        Ok(config) => {
            server_options.log_level = config.log_level.clone();
            host_options.debug_logging = yivacy_host::is_debug_log_level(&config.log_level);
            host_options.octagram_model_id = config.active_octagram_model_id().map(str::to_owned);
            host_options.key_mappings = yivacy_host::key_mappings::build_key_mappings(
                &config.toggle_input_shortcuts,
                &config.paging_shortcuts,
            );
            host_options.extensions = config.extensions;
        }
        Err(error) => return runtime_settings_error(error),
    }
    host_options.extension_resources = Some(
        match load_extension_resources(&root.emoji_overrides_path(), &root.symbol_overrides_path())
        {
            Ok(resources) => resources,
            Err(error) => return runtime_settings_error(error),
        },
    );
    let (engine_parameters, server_parameters) =
        match transaction.read_or_create_engine_parameters() {
            Ok(config) => config.into_parts(),
            Err(error) => return runtime_settings_error(error),
        };
    if engine_parameters.reranker.enabled {
        host_options.reranker_paths = resolve_bundled_reranker_paths();
    }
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
            host.pack_id().unwrap_or("none"),
            status.learning_available,
            status.learning_pending
        ))
    );
    if !test_dictionary && !ProcessMutex::exists(UI_MUTEX_NAME) {
        spawn_ui_process(Some(&logs_dir), None);
    }
    match server::serve(host, server_options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            report(format!("yivacy-server: listener stopped ({error})"));
            ExitCode::from(EXIT_SERVER)
        }
    }
}

#[cfg(windows)]
fn resolve_bundled_reranker_paths() -> Option<yivacy_host::files::RerankerFilePaths> {
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;
    let reranker_dir = exe_dir.join(yivacy_host::package::DEFAULT_RERANKER_DIR);
    let paths =
        yivacy_host::files::RerankerFilePaths::from_dir(&reranker_dir, resolve_ort_dylib(exe_dir));
    paths.onnx_path.is_file().then_some(paths)
}

#[cfg(windows)]
fn resolve_ort_dylib(exe_dir: &Path) -> Option<PathBuf> {
    let sibling = exe_dir.join(yivacy_host::package::ONNXRUNTIME_DLL_NAME);
    if sibling.is_file() {
        return Some(sibling);
    }
    std::env::var_os("ORT_DYLIB_PATH")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
}

fn load_extension_resources(
    emoji_path: &Path,
    symbol_path: &Path,
) -> Result<Arc<yivacy_engine::ExtensionResources>, String> {
    let emoji_json = yivacy_host::files::read_optional_utf8(emoji_path).map_err(|_| {
        format!(
            "{}: {}",
            emoji_path.display(),
            yivacy_engine::ErrorCode::Io.as_u32()
        )
    })?;
    let symbol_json = yivacy_host::files::read_optional_utf8(symbol_path).map_err(|_| {
        format!(
            "{}: {}",
            symbol_path.display(),
            yivacy_engine::ErrorCode::Io.as_u32()
        )
    })?;
    yivacy_engine::ExtensionResources::from_overrides_with_clock(
        emoji_json.as_deref(),
        symbol_json.as_deref(),
        log_timestamp::local_date_time,
    )
    .map(Arc::new)
    .map_err(|error| {
        format!(
            "{}, {}: {}",
            emoji_path.display(),
            symbol_path.display(),
            error.code().as_u32()
        )
    })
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
    yivacy_tests!(main);
}
