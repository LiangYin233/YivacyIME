use crate::engine_host_data::{default_runtime_config, DataRoot};
use std::path::Path;
use yivacy_engine::validate_octagram_file;
use yivacy_types::ErrorCode;

pub(super) fn run_model_extended(args: &[String]) -> i32 {
    if args.get(1).map(String::as_str) != Some("import") {
        eprintln!("unsupported model command");
        return 2;
    }
    let Some(source) = args.get(2).map(Path::new) else {
        eprintln!("model import requires a .gram source file");
        return 2;
    };
    let mut data_dir = None;
    let mut enable = false;
    let mut index = 3;
    while index < args.len() {
        match args[index].as_str() {
            "--data-dir" if data_dir.is_none() => {
                let Some(value) = args.get(index + 1) else {
                    eprintln!("model import --data-dir requires an absolute path");
                    return 2;
                };
                data_dir = Some(Path::new(value));
                index += 2;
            }
            "--enable" if !enable => {
                enable = true;
                index += 1;
            }
            other => {
                eprintln!("unsupported model import argument: {other}");
                return 2;
            }
        }
    }
    let Some(data_dir) = data_dir else {
        eprintln!("model import requires --data-dir <absolute>");
        return 2;
    };
    let Ok(root) = DataRoot::from_path(data_dir) else {
        eprintln!("model import requires an absolute data directory");
        return 2;
    };
    if let Err(error) = validate_octagram_file(source) {
        eprintln!(
            "Octagram model validation failed for {} ({})",
            source.display(),
            error.code().as_u32()
        );
        return if error.code() == ErrorCode::Io { 4 } else { 3 };
    }
    if root.ensure_layout().is_err() {
        eprintln!("model data directory could not be created");
        return 4;
    }

    let mut config = if enable {
        match root.read_runtime_config() {
            Ok(Some(config)) => Some(config),
            Ok(None) => match default_runtime_config() {
                Ok(config) => Some(config),
                Err(_) => {
                    eprintln!("default runtime config could not be created");
                    return 4;
                }
            },
            Err(_) => {
                eprintln!("runtime config could not be read");
                return 4;
            }
        }
    } else {
        None
    };
    let next_generation = if let Some(config) = config.as_ref() {
        match config.generation.checked_add(1) {
            Some(generation) => Some(generation),
            None => {
                eprintln!("runtime config generation is exhausted");
                return 4;
            }
        }
    } else {
        None
    };

    let id = match next_octagram_import_id(&root) {
        Ok(id) => id,
        Err(()) => {
            eprintln!("no available imported Octagram model id");
            return 4;
        }
    };
    let name = source
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.trim().is_empty() && name.chars().count() <= 256)
        .unwrap_or_else(|| "Octagram model".to_owned());
    if root.stage_octagram_model(source, &id, &name).is_err() {
        eprintln!("Octagram model could not be staged in the data directory");
        return 4;
    }
    if let (Some(config), Some(generation)) = (config.as_mut(), next_generation) {
        config.generation = generation;
        config.octagram_model_id = Some(id.clone());
        if root.write_runtime_config(config).is_err() {
            eprintln!("Octagram model was staged, but runtime config could not be written");
            return 4;
        }
    }
    println!(
        "imported Octagram model {name:?} as {id}{}",
        if enable { " and enabled it" } else { "" }
    );
    0
}

fn next_octagram_import_id(root: &DataRoot) -> Result<String, ()> {
    let entries = std::fs::read_dir(root.octagram_models_dir()).map_err(|_| ())?;
    let used: std::collections::BTreeSet<_> = entries
        .map(|entry| {
            entry
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .map_err(|_| ())
        })
        .collect::<Result<_, _>>()?;
    let mut serial = 1u64;
    loop {
        let id = format!("import-{serial}");
        if !used.contains(&id) {
            return Ok(id);
        }
        serial = serial.checked_add(1).ok_or(())?;
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    tests!(model);
}
