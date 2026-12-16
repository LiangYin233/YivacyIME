use yivacy_host::files as host_file;

mod benchmark;
mod data;
mod dictionary;
mod host;
mod model;
mod runtime;
#[cfg(windows)]
mod tsf_registration;
mod user;

#[cfg(test)]
mod tests;

use benchmark::{benchmark, BenchmarkSize};
use clap::{Parser, Subcommand};
use data::{run_data, DataCommand};
use dictionary::{run_dictionary, DictCommand};
use host::{engine_command, run_tsf, EngineCommand, TsfCommand};
use model::{run_model, ModelCommand};
use runtime::{run_runtime, RuntimeCommand};
use std::ffi::OsString;
use user::{run_user, UserCommand};

#[derive(Parser)]
#[command(name = "yivacy", about = "Yivacy IME command-line tools")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Check or build Rime dictionary sources.
    #[command(subcommand)]
    Dict(DictCommand),
    /// Import Octagram grammar models.
    #[command(subcommand)]
    Model(ModelCommand),
    /// Export or import offline user learning data.
    #[command(subcommand)]
    User(UserCommand),
    /// Measure synthetic dictionary build and lookup time.
    Benchmark {
        /// Comma-separated sizes: 100k, 500k, 1m.
        #[arg(long, required = true, value_delimiter = ',', value_parser = benchmark::parse_size)]
        sizes: Vec<BenchmarkSize>,
    },
    /// Register or activate the TSF profile.
    #[command(subcommand)]
    Tsf(TsfCommand),
    /// Initialize or clear the user data directory.
    #[command(subcommand)]
    Data(DataCommand),
    /// Stop, refresh, or verify runtime components.
    #[command(subcommand)]
    Runtime(RuntimeCommand),
    /// Report or stop the running engine.
    #[command(subcommand)]
    Engine(EngineCommand),
}

fn main() {
    let code = run(std::env::args_os());
    if code != 0 {
        std::process::exit(code);
    }
}

fn run(args: impl IntoIterator<Item = OsString>) -> i32 {
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(error) => {
            let _ = error.print();
            return error.exit_code();
        }
    };
    match cli.command {
        Command::Dict(command) => run_dictionary(command),
        Command::Model(command) => run_model(command),
        Command::User(command) => run_user(command),
        Command::Benchmark { sizes } => benchmark(&sizes),
        Command::Tsf(command) => run_tsf(command),
        Command::Data(command) => run_data(command),
        Command::Runtime(command) => run_runtime(command),
        Command::Engine(command) => engine_command(command),
    }
}

#[cfg(test)]
mod main_tests {
    crate::tests::yivacy_tests!(main);
}
