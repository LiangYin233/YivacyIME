//! `yivacy-engine`: the algorithm backend process.
//!
//! Usage:
//!
//! ```text
//! yivacy-engine [--pipe <name>] [--pack <path.yvp>] [--profile <id>] [--log <path>]
//! ```
//!
//! The process owns the engine snapshot and every live input session. The
//! Windows TSF bridge connects over the engine channel; restarting this process
//! applies algorithm changes without touching the bridge or the candidate
//! window.

use std::path::PathBuf;
use std::process::ExitCode;

use yivacy_ipc::engine::ENGINE_PIPE_NAME;
use yivacy_runtime::Engine;

/// Usage or unsupported platform.
const EXIT_USAGE: u8 = 2;
/// This pipe name is already owned by a running engine.
const EXIT_PIPE_BUSY: u8 = 3;
/// The requested pack could not be verified or loaded.
const EXIT_PACK: u8 = 4;
/// The listener failed after startup.
const EXIT_SERVER: u8 = 5;

struct Options {
    pipe_name: String,
    pack: Option<PathBuf>,
    profile: String,
    log: Option<PathBuf>,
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
            "--help" | "-h" => {
                return Err(
                    "usage: yivacy-engine [--pipe <name>] [--pack <path.yvp>] [--profile <id>] [--log <path>]"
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
    let engine = match &options.pack {
        Some(path) => match Engine::from_pack_file_for_profile(&options.profile, path) {
            Ok(engine) => engine,
            Err(failure) => {
                eprintln!(
                    "yivacy-engine: pack {} failed verification (error {})",
                    path.display(),
                    failure.code().as_u32()
                );
                return ExitCode::from(EXIT_PACK);
            }
        },
        None => Engine::new(),
    };
    let pack_id = options.pack.as_ref().and_then(|path| {
        path.file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
    });
    println!(
        "yivacy-engine {} listening on {} (profile {}, dictionary {}, pack {})",
        env!("CARGO_PKG_VERSION"),
        options.pipe_name,
        options.profile,
        engine.dictionary_size(),
        pack_id.as_deref().unwrap_or("builtin")
    );
    let server_options = yivacy_engine::server::ServerOptions {
        pipe_name: options.pipe_name,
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
        Err(yivacy_engine::server::ServerError::PipeBusy) => {
            eprintln!("yivacy-engine: another engine already owns this pipe name");
            ExitCode::from(EXIT_PIPE_BUSY)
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
