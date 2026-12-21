//! Installer operations run before Tauri, WebView creation and the UI mutex.
mod data;
mod runtime;
#[cfg(test)]
mod tests;

use std::ffi::OsString;

pub(super) fn run(args: &[OsString]) -> Option<i32> {
    let result = match args {
        [flag] if flag == "--init-data" => data::init_data(None, None, false),
        [flag, clear] if flag == "--init-data" && clear == "--clear" => {
            data::init_data(None, None, true)
        }
        [flag] if flag == "--clear-data" => data::clear_data(None, &[]),
        [flag, root] if flag == "--stop-runtime" => {
            runtime::stop(&[root.into()]).map_err(runtime_error)
        }
        [flag] if flag == "--refresh-runtime" => runtime::refresh().map_err(runtime_error),
        [flag] if flag == "--verify-runtime" => runtime::verify().map_err(runtime_error),
        _ => return None,
    };
    Some(match result {
        Ok(()) => 0,
        Err((code, message)) => {
            eprintln!("{message}");
            code
        }
    })
}

fn runtime_error(error: std::io::Error) -> (i32, String) {
    (4, error.to_string())
}
