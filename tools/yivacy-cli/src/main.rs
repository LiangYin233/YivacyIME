#[allow(dead_code)]
#[path = "../../../src/server/src/engine_host/host_data.rs"]
mod engine_host_data;
#[path = "../../../src/shared/host_file.rs"]
mod host_file;

mod benchmark;
mod dictionary;
mod host;
mod model;
mod pack;
mod user;

use benchmark::benchmark;
use dictionary::{check_jsonl, import_jsonl, run_dict_extended};
use host::{engine_command, tsf_activate, tsf_registration};
use model::run_model_extended;
use pack::{build_fixture, inspect_pack, verify_pack, verify_pack_with_source};
use std::path::Path;
use user::{export_user_data, import_user_data};

fn main() {
    let code = run(std::env::args().skip(1).collect());
    if code != 0 {
        std::process::exit(code);
    }
}

fn run(args: Vec<String>) -> i32 {
    match args.as_slice() {
        [domain, command, file] if domain == "pack" && command == "verify" => {
            verify_pack(Path::new(file))
        }
        [domain, command, file] if domain == "pack" && command == "inspect" => {
            inspect_pack(Path::new(file))
        }
        [domain, command, file, source_flag, source]
            if domain == "pack" && command == "verify" && source_flag == "--source" =>
        {
            verify_pack_with_source(Path::new(file), Path::new(source))
        }
        [domain, command, output] if domain == "pack" && command == "build-fixture" => {
            build_fixture(Path::new(output))
        }
        [domain, command, file] if domain == "dict" && command == "check" => {
            check_jsonl(Path::new(file))
        }
        [domain, command, input, output] if domain == "dict" && command == "import-jsonl" => {
            import_jsonl(Path::new(input), Path::new(output))
        }
        [domain, command, database, output] if domain == "user" && command == "export" => {
            export_user_data(Path::new(database), Path::new(output))
        }
        [domain, command, database, input] if domain == "user" && command == "import" => {
            import_user_data(Path::new(database), Path::new(input))
        }
        [command, flag, sizes] if command == "benchmark" && flag == "--sizes" => benchmark(sizes),
        [domain, command, dll_path] if domain == "tsf" && command == "register" => {
            tsf_registration(true, Some(Path::new(dll_path)))
        }
        [domain, command] if domain == "tsf" && command == "register" => {
            tsf_registration(true, None)
        }
        [domain, command] if domain == "tsf" && command == "unregister" => {
            tsf_registration(false, None)
        }
        [domain, command] if domain == "tsf" && command == "activate" => tsf_activate(),
        [domain, command] if domain == "engine" => engine_command(command),
        _ => {
            if args.first().is_some_and(|value| value == "dict") {
                run_dict_extended(&args)
            } else if args.first().is_some_and(|value| value == "model") {
                run_model_extended(&args)
            } else {
                eprintln!("usage: yivacy pack verify|inspect <pack.yvp> [--source <manifest>] | pack build-fixture <pack.yvp> | dict check <entries.jsonl> | dict check <rime.yaml> [--strict] | dict import-rime <path> --out <pack.yvp> [--allow-invalid] | dict import-jsonl <entries.jsonl> <pack.yvp> | model import <source.gram> --data-dir <absolute> [--enable] | user export <db> <json> | user import <db> <json> | benchmark --sizes <list> | tsf register [dll] | tsf unregister | tsf activate | engine status|stop");
                2
            }
        }
    }
}
