fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=Cargo.toml");
    let target_arch = std::env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    let file_name = if target_arch == "x86" {
        "yivacy_tsf_x86.dll"
    } else {
        "yivacy_tsf.dll"
    };
    if target_arch == "x86" && target_env == "msvc" {
        println!(
            "cargo:rustc-link-arg-cdylib=/EXPORT:DllGetClassObject=_DllGetClassObject@12,PRIVATE"
        );
        println!("cargo:rustc-link-arg-cdylib=/EXPORT:DllCanUnloadNow=_DllCanUnloadNow@0,PRIVATE");
    }
    yivacy_winres::embed_version_resource(&yivacy_winres::PackageMetadata {
        target: yivacy_winres::ResourceTarget::Cdylib,
        icon: Some(std::path::Path::new("../../../assets/logo.ico")),
        file_description: "Yivacy IME Text Service",
        file_name,
    });
}
