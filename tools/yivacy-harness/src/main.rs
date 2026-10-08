use std::path::PathBuf;

fn main() {
    if let Err((code, message)) = run() {
        eprintln!("{message}");
        std::process::exit(code);
    }
}

fn run() -> Result<(), (i32, String)> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() != 2 || args[0] != "--script" {
        return Err((
            2,
            "usage: yivacy-harness --script <fixture.json>".to_owned(),
        ));
    }
    let path = PathBuf::from(&args[1]);
    let report = yivacy_harness::run_file(&path).map_err(|_| {
        (
            3,
            format!("harness script failed validation: {}", path.display()),
        )
    })?;
    let json = serde_json::to_string_pretty(&report)
        .map_err(|_| (10, "harness could not serialize its report".to_owned()))?;
    println!("{json}");
    Ok(())
}
