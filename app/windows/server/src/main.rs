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

use yivacy_logging::{Component, Logger};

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
use yivacy_winpipe::{ENGINE_SERVER_MUTEX_NAME, ProcessMutex, UI_MUTEX_NAME};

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

fn runtime_settings_error(error: impl std::fmt::Debug) -> ExitCode {
    log::error!("failed to load runtime settings: {error:?}");
    ExitCode::from(EXIT_USAGE)
}

#[cfg(windows)]
pub(crate) fn sibling_ui_executable() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let directory = exe.parent()?;
    Some(directory.join("yivacy-ui.exe"))
}

#[cfg(windows)]
pub(crate) fn spawn_ui_process(open_target: Option<host::UiOpenTarget>) {
    let Some(ui_path) = sibling_ui_executable() else {
        return;
    };
    if !ui_path.is_file() || (open_target.is_none() && ProcessMutex::exists(UI_MUTEX_NAME)) {
        return;
    }
    let Some(directory) = ui_path.parent() else {
        return;
    };
    let mut command = yivacy_host::process::hidden_null_command(&ui_path, directory);
    if let Some(target) = open_target {
        command.arg(match target {
            host::UiOpenTarget::Settings => "--settings",
            host::UiOpenTarget::Guide => "--guide",
        });
    }
    if let Err(error) = command.spawn() {
        log::error!("failed to start UI: {error}");
    }
}

fn main() -> ExitCode {
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    if arguments.first().map(String::as_str) == Some("--validate-octagram") {
        Logger::console(Component::Server).install(log::LevelFilter::Warn);
        return validate_octagram_arguments(&arguments[1..]);
    }
    let mut options = match parse(arguments) {
        Ok(options) => options,
        Err(message) => {
            Logger::console(Component::Server).install(log::LevelFilter::Warn);
            log::error!("{message}");
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let logger = match options.log.take() {
        Some(path) => {
            let data = options
                .data_dir
                .clone()
                .unwrap_or_else(yivacy_host::default_data_dir);
            Logger::new(Component::Server, &data.join("logs"), Some(path))
        }
        None => Logger::console(Component::Server),
    };
    logger.install(log::LevelFilter::Warn);
    run(options)
}

fn validate_octagram_arguments(paths: &[String]) -> ExitCode {
    if paths.is_empty() {
        log::error!("--validate-octagram needs at least one .gram path");
        return ExitCode::from(EXIT_USAGE);
    }
    for path in paths {
        let result = std::fs::read(path)
            .map_err(|_| yivacy_engine::YivacyError::new(yivacy_engine::ErrorCode::Io))
            .and_then(|bytes| yivacy_engine::validate_octagram_bytes(&bytes));
        if let Err(error) = result {
            log::error!(
                "Octagram model validation failed for {path} ({})",
                error.code().as_u32()
            );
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
            log::info!("server already running");
            return ExitCode::SUCCESS;
        }
        Err(error) => {
            log::error!("failed to acquire server mutex: {error}");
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
            let level = config.log_level.parse().expect("validated log level");
            log::set_max_level(level);
            host_options.octagram_model_id = config.active_octagram_model_id().map(str::to_owned);
            host_options.key_mappings = yivacy_host::key_mappings::build_key_mappings(
                &config.toggle_input_shortcuts,
                &config.paging_shortcuts,
                config.paired_symbols,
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
    let image_path = host_options
        .dictionary
        .clone()
        .unwrap_or_else(|| root.dictionary_cache());
    let image = image_path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned());
    if engine_parameters.reranker.enabled {
        host_options.reranker_paths = resolve_bundled_reranker_paths();
    }
    host_options.parameters = Arc::new(engine_parameters);
    let host = match EngineHost::open_with_transaction(host_options, &transaction) {
        Ok(host) => host,
        Err(failure) => {
            log::error!("engine initialization failed: {failure}");
            return ExitCode::from(EXIT_DICTIONARY);
        }
    };
    drop(transaction);
    let status = host.status();
    log::info!(
        "engine ready version={} commit={} dictionary_entries={} image={} learning_available={} learning_pending={}",
        status.engine_version,
        env!("YIVACY_ENGINE_COMMIT"),
        status.dictionary_size,
        image.as_deref().unwrap_or("none"),
        host.learning_available(),
        host.learning_pending()
    );
    if !test_dictionary && !ProcessMutex::exists(UI_MUTEX_NAME) {
        spawn_ui_process(None);
    }
    match server::serve(host, server_parameters) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            log::error!("engine listener stopped: {error}");
            ExitCode::from(EXIT_SERVER)
        }
    }
}

#[cfg(windows)]
fn resolve_bundled_reranker_paths() -> Option<yivacy_host::files::RerankerFilePaths> {
    let exe = std::env::current_exe().ok()?;
    let exe_dir = exe.parent()?;
    let reranker_dir = exe_dir.join(yivacy_host::package::DEFAULT_RERANKER_DIR);
    let paths = yivacy_host::files::RerankerFilePaths::from_dir(
        &reranker_dir,
        yivacy_host::files::resolve_ort_dylib(None, &[exe_dir], &[]),
    );
    paths.onnx_path.is_file().then_some(paths)
}

/// Returns the current local date-time sampled from a single clock instant.
///
/// Uses the Windows local time zone on Windows and UTC (`utc_offset_minutes = 0`) on other targets.
fn local_date_time() -> yivacy_engine::LocalDateTime {
    use std::time::{SystemTime, UNIX_EPOCH};
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let unix_seconds = i64::try_from(now.as_secs()).unwrap_or(i64::MAX);
    yivacy_engine::LocalDateTime::from_unix_seconds(unix_seconds, utc_offset_minutes())
}

#[cfg(windows)]
fn utc_offset_minutes() -> i16 {
    use windows::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};

    const TIME_ZONE_ID_STANDARD: u32 = 1;
    const TIME_ZONE_ID_DAYLIGHT: u32 = 2;
    const TIME_ZONE_ID_INVALID: u32 = u32::MAX;
    let mut zone = TIME_ZONE_INFORMATION::default();
    // SAFETY: `zone` is a valid out-pointer for the duration of the call.
    let id = unsafe { GetTimeZoneInformation(&mut zone) };
    if id == TIME_ZONE_ID_INVALID {
        return 0;
    }
    let bias = match id {
        TIME_ZONE_ID_STANDARD => zone.Bias.saturating_add(zone.StandardBias),
        TIME_ZONE_ID_DAYLIGHT => zone.Bias.saturating_add(zone.DaylightBias),
        _ => zone.Bias,
    };
    bias.checked_neg()
        .and_then(|minutes| i16::try_from(minutes).ok())
        .unwrap_or(0)
}

#[cfg(not(windows))]
fn utc_offset_minutes() -> i16 {
    0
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
    yivacy_engine::ExtensionResources::from_overrides(
        emoji_json.as_deref(),
        symbol_json.as_deref(),
        Some(Arc::new(local_date_time)),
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
    log::error!("engine listener requires Windows");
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
