use std::path::Path;
use yivacy_host::DataRoot;
use yivacy_model::validate_octagram_file;
use yivacy_types::ErrorCode;

pub(super) fn run_model_extended(args: &[String]) -> i32 {
    if args.first().map(String::as_str) != Some("import") {
        eprintln!("unsupported model command");
        return 2;
    }
    let Some(source) = args.get(1).map(Path::new) else {
        eprintln!("model import requires a .gram source file");
        return 2;
    };
    let mut data_dir = None;
    let mut enable = false;
    let mut index = 2;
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
        .and_then(|file| root.stage_octagram_model(file, &metadata))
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
    let mut transaction = root.transaction();
    let published = if enable {
        transaction
            .publish_and_enable_octagram_model(staged)
            .map(|(id, _)| id)
    } else {
        transaction.publish_octagram_model(staged)
    };
    let id = match published {
        Ok(id) => id,
        Err(_) => {
            eprintln!("Octagram model could not be published");
            return 4;
        }
    };
    println!(
        "imported Octagram model {name:?} as {id}{}",
        if enable { " and enabled it" } else { "" }
    );
    0
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(model);
}
