use std::fs;
use std::path::Path;

fn main() {
    let icons = Path::new("icons");
    fs::create_dir_all(icons).expect("create Tauri icon directory");
    let source = Path::new("../../../assets/logo.ico");
    let icon = icons.join("icon.ico");
    let contents = fs::read(source).expect("read Yivacy icon");
    let unchanged = fs::read(&icon).is_ok_and(|existing| existing == contents);
    if !unchanged {
        fs::write(&icon, contents).expect("write Yivacy icon");
    }
    println!("cargo:rerun-if-changed={}", source.display());
    tauri_build::build()
}
