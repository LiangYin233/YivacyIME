fn main() {
    let icons = std::path::Path::new("icons");
    std::fs::create_dir_all(icons).expect("create Tauri icon directory");
    let icon = icons.join("icon.ico");
    if !icon.exists() {
        // Minimal 1x1 32-bit ICO used for the borderless candidate process.
        let bytes: [u8; 70] = [
            0, 0, 1, 0, 1, 0, 1, 1, 0, 0, 1, 0, 32, 0, 48, 0, 0, 0, 22, 0, 0, 0, 40, 0, 0, 0, 1, 0,
            0, 0, 2, 0, 0, 0, 1, 0, 32, 0, 0, 0, 0, 0, 4, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0, 0, 0, 0, 0, 0x9c, 0x66, 0x20, 0xff, 0, 0, 0, 0,
        ];
        std::fs::write(&icon, bytes).expect("write Tauri icon");
    }
    tauri_build::build()
}
