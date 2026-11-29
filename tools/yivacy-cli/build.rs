fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    yivacy_winres::embed_version_resource(&yivacy_winres::PackageMetadata {
        target: yivacy_winres::ResourceTarget::Binary("yivacy"),
        file_description: "Yivacy IME CLI",
        file_name: "yivacy.exe",
    });
}
