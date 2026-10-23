fn main() {
    let icons = std::path::Path::new("icons");
    std::fs::create_dir_all(icons).expect("create Tauri icon directory");
    let source = std::path::Path::new("../../../assets/logo.ico");
    let icon = icons.join("icon.ico");
    std::fs::copy(source, &icon).expect("copy规范 Yivacy icon");
    println!("cargo:rerun-if-changed={}", source.display());
    tauri_build::build()
}
