//! `yivacy-engine`: the algorithm backend process.
//!
//! Usage:
//!
//! ```text
//! yivacy-engine [--address <host:port>] [--pack <path.yvp>] [--profile <id>] [--log <path>]
//! ```
//!
//! The process owns the engine snapshot and every live input session. The
//! Windows TSF bridge connects over the engine channel; restarting this process
//! applies algorithm changes without touching the bridge or the candidate
//! window.

use std::path::PathBuf;
use std::process::ExitCode;

use yivacy_data::DataRoot;
use yivacy_dict::{built_in_entries, MemoryDictionary};
use yivacy_ipc::engine::ENGINE_HTTP_ADDR;
use yivacy_runtime::Engine;
use yivacy_types::{ErrorCode, YivacyError};
use yivacy_user::{LearningSinkAdapter, LearningStore};

/// Usage or unsupported platform.
const EXIT_USAGE: u8 = 2;
/// The HTTP address is already owned by a running engine.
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
                    "usage: yivacy-engine [--address <host:port>] [--pack <path.yvp>] [--profile <id>] [--data-dir <path>] [--dictionary-id <id>]... [--config-generation <n>] [--log <path>]"
                        .to_owned(),
                );
            }
            other => return Err(format!("unsupported argument: {other}")),
        }
    }
    Ok(options)
}

fn load_dictionary(options: &Options, root: &DataRoot) -> Result<MemoryDictionary, YivacyError> {
    if let Some(path) = &options.pack {
        return yivacy_pack::load_file_for_profile(&options.profile, path);
    }
    let mut entries = built_in_entries().entries().cloned().collect::<Vec<_>>();
    for id in &options.dictionary_ids {
        let path = root
            .dictionary_pack(id)
            .map_err(|_| YivacyError::new(ErrorCode::InvalidInput))?;
        let dictionary = yivacy_pack::load_file_for_profile(&options.profile, &path)?;
        entries.extend(dictionary.entries().cloned());
    }
    Ok(MemoryDictionary::new(entries))
}
#[cfg(windows)]
fn run(options: Options) -> ExitCode {
    let root = match options.data_dir.as_ref() {
        Some(path) => match DataRoot::from_path(path) {
            Ok(root) => root,
            Err(_) => return ExitCode::from(EXIT_USAGE),
        },
        None => DataRoot::default_for_current_user(),
    };
    if root.ensure_layout().is_err() {
        return ExitCode::from(EXIT_PACK);
    }
    let dictionary = match load_dictionary(&options, &root) {
        Ok(dictionary) => dictionary,
        Err(failure) => {
            eprintln!(
                "yivacy-engine: dictionary load failed ({})",
                failure.code().as_u32()
            );
            return ExitCode::from(EXIT_PACK);
        }
    };
    let learning = match root
        .profile_db(&options.profile)
        .and_then(|path| LearningStore::open(path).map_err(|_| yivacy_data::DataError::Io))
    {
        Ok(store) => Some(LearningSinkAdapter::new(store)),
        Err(_) => None,
    };
    let mut engine = Engine::with_dictionary(dictionary);
    if let Some(sink) = learning {
        engine = engine.with_learning_sink(sink);
    }
    let pack_id = options.pack.as_ref().and_then(|path| {
        path.file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
    });
    println!(
        "yivacy-engine {} profile {} generation {} dictionary {} pack {}",
        env!("CARGO_PKG_VERSION"),
        options.profile,
        options.config_generation,
        engine.dictionary_size(),
        pack_id.as_deref().unwrap_or("builtin")
    );
    let server_options = yivacy_engine::server::ServerOptions {
        address: options.address,
        log_path: options.log,
    };
    match yivacy_engine::server::serve(
        engine,
        options.profile,
        pack_id,
        env!("CARGO_PKG_VERSION").to_owned(),
        server_options,
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(yivacy_engine::server::ServerError::AddressBusy) => {
            eprintln!("yivacy-engine: another engine already owns the HTTP address");
            ExitCode::from(EXIT_ADDRESS_BUSY)
        }
        Err(error) => {
            eprintln!("yivacy-engine: listener stopped ({error})");
            ExitCode::from(EXIT_SERVER)
        }
    }
}

#[cfg(not(windows))]
fn run(_options: Options) -> ExitCode {
    eprintln!("yivacy-engine: the engine listener requires a Windows host");
    ExitCode::from(EXIT_USAGE)
}
