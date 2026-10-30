use std::{env, fs, path::PathBuf};

fn main() {
    let target = env::var("TARGET").expect("Cargo sets TARGET for build scripts");
    if target.contains("windows-msvc") {
        let manifest_template =
            PathBuf::from(env::var_os("CARGO_MANIFEST_DIR").expect("manifest directory is set"))
                .join("app.manifest");
        let manifest_template_contents = fs::read_to_string(&manifest_template)
            .expect("installer manifest template should be readable");
        let package_version = env::var("CARGO_PKG_VERSION").expect("package version is set");
        let manifest_contents =
            manifest_template_contents.replace("@APP_VERSION@", &package_version);
        let manifest =
            PathBuf::from(env::var_os("OUT_DIR").expect("build output directory is set"))
                .join("installer.manifest");
        fs::write(&manifest, manifest_contents).expect("installer manifest should be written");

        println!("cargo:rerun-if-changed={}", manifest_template.display());
        println!("cargo:rerun-if-changed=Cargo.toml");
        println!("cargo:rustc-link-arg-bin=installer=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bin=installer=/MANIFESTINPUT:{}",
            manifest.display()
        );
    }
}
