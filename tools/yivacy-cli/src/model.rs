use std::path::Path;
use yivacy_engine::validate_octagram_file;
use yivacy_host::{DataRoot, ResourceKind};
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
    let name = source
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.trim().is_empty() && name.chars().count() <= 256)
        .unwrap_or_else(|| "Octagram model".to_owned());
    let metadata = serde_json::json!({ "name": name });
    let staged = match std::fs::File::open(source)
        .and_then(|file| root.stage_resource(ResourceKind::Octagram, file, &metadata))
    {
        Ok(staged) => staged,
        Err(_) => {
            eprintln!("Octagram model could not be staged in the data directory");
            return 4;
        }
    };
    if let Err(error) = validate_octagram_file(staged.payload_path()) {
        eprintln!(
            "Octagram model validation failed for {} ({})",
            source.display(),
            error.code().as_u32()
        );
        return if error.code() == ErrorCode::Io { 4 } else { 3 };
    }
    let mut transaction = match root.transaction() {
        Ok(transaction) => transaction,
        Err(_) => {
            eprintln!("model data directory could not be locked");
            return 4;
        }
    };
    let published = match transaction.publish_resource(staged, enable) {
        Ok(published) => published,
        Err(_) => {
            eprintln!("Octagram model could not be published");
            return 4;
        }
    };
    let id = published.id;
    println!(
        "imported Octagram model {name:?} as {id}{}",
        if enable { " and enabled it" } else { "" }
    );
    0
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    tests!(model);
}
