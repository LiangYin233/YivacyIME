//! Shared Windows PE version-resource generator for `build.rs` scripts.
//!
//! Compiles a `VERSIONINFO` resource script with the Windows SDK `rc.exe` tool
//! and emits Cargo linker flags targeting only the final binary or `cdylib`,
//! leaving unit-test runners untouched.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const COMPANY_NAME: &str = "Yivacy IME";
pub const PRODUCT_NAME: &str = "Yivacy IME";

/// Target artifact kind that receives the compiled Windows `.res` file.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResourceTarget<'a> {
    Binary(&'a str),
    Cdylib,
}

impl ResourceTarget<'_> {
    const fn file_type(self) -> u32 {
        match self {
            Self::Binary(_) => 0x1, // VFT_APP
            Self::Cdylib => 0x2,    // VFT_DLL
        }
    }
}

/// Package-specific strings embedded alongside Cargo's semantic version.
#[derive(Clone, Copy, Debug)]
pub struct PackageMetadata<'a> {
    pub target: ResourceTarget<'a>,
    pub file_description: &'a str,
    pub file_name: &'a str,
}

/// Generates and links a Windows PE version resource for the current Cargo package.
pub fn embed_version_resource(metadata: &PackageMetadata<'_>) {
    println!("cargo:rerun-if-env-changed=RC");
    println!("cargo:rerun-if-env-changed=YIVACY_BUILD_VERSION");
    if let Ok(target) = env::var("TARGET") {
        println!("cargo:rerun-if-env-changed=RC_{target}");
        println!("cargo:rerun-if-env-changed=RC_{}", target.replace('-', "_"));
    }

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo sets OUT_DIR"));
    let rc_path = out_dir.join("yivacy-version.rc");
    let res_path = out_dir.join("yivacy-version.res");

    let build_version = env::var("YIVACY_BUILD_VERSION")
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty());
    let version = build_version
        .clone()
        .unwrap_or_else(|| env::var("CARGO_PKG_VERSION").expect("Cargo sets CARGO_PKG_VERSION"));
    let parts = build_version
        .as_deref()
        .and_then(parse_version_parts)
        .unwrap_or_else(cargo_version_parts);
    let rc_source = render_rc_script(metadata, &version, parts);
    fs::write(&rc_path, rc_source).expect("write generated Windows resource script");

    compile_resource(&rc_path, &res_path);
    emit_link_directive(metadata.target, &res_path);
}

fn parse_version_parts(version: &str) -> Option<(u16, u16, u16, u16)> {
    let core = version.split(['-', '+']).next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.parse().ok()?;
    let build = match parts.next() {
        Some(value) => value.parse().ok()?,
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch, build))
}

fn cargo_version_parts() -> (u16, u16, u16, u16) {
    let parse = |name: &str| -> u16 {
        env::var(name)
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(0)
    };
    (
        parse("CARGO_PKG_VERSION_MAJOR"),
        parse("CARGO_PKG_VERSION_MINOR"),
        parse("CARGO_PKG_VERSION_PATCH"),
        0,
    )
}

fn render_rc_script(
    metadata: &PackageMetadata<'_>,
    version: &str,
    (major, minor, patch, build): (u16, u16, u16, u16),
) -> String {
    let entries = [
        ("CompanyName", COMPANY_NAME),
        ("FileDescription", metadata.file_description),
        ("FileVersion", version),
        ("InternalName", metadata.file_name),
        ("OriginalFilename", metadata.file_name),
        ("ProductName", PRODUCT_NAME),
        ("ProductVersion", version),
    ];

    let mut script = format!(
        "#pragma code_page(65001)\n\
         1 VERSIONINFO\n\
         FILEVERSION {major}, {minor}, {patch}, {build}\n\
         PRODUCTVERSION {major}, {minor}, {patch}, {build}\n\
         FILEFLAGSMASK 0x3f\n\
         FILEFLAGS 0x0\n\
         FILEOS 0x40004\n\
         FILETYPE {:#x}\n\
         FILESUBTYPE 0x0\n\
         {{\n\
         BLOCK \"StringFileInfo\"\n\
         {{\n\
         BLOCK \"000004b0\"\n\
         {{\n",
        metadata.target.file_type()
    );
    for (key, value) in entries {
        script.push_str(&format!(
            "VALUE \"{}\", \"{}\"\n",
            escape_rc_string(key),
            escape_rc_string(value)
        ));
    }
    script.push_str(
        "}\n\
         }\n\
         BLOCK \"VarFileInfo\"\n\
         {\n\
         VALUE \"Translation\", 0x0, 0x04b0\n\
         }\n\
         }\n",
    );
    script
}

fn escape_rc_string(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => escaped.push_str("\\\\"),
            '"' => escaped.push_str("\"\""),
            '\r' | '\n' | '\0' => escaped.push(' '),
            other => escaped.push(other),
        }
    }
    escaped
}

fn emit_link_directive(target: ResourceTarget<'_>, res_path: &Path) {
    match target {
        ResourceTarget::Binary(bin_name) => {
            println!("cargo:rustc-link-arg-bin={bin_name}={}", res_path.display());
        }
        ResourceTarget::Cdylib => {
            println!("cargo:rustc-link-arg-cdylib={}", res_path.display());
        }
    }
}

fn compile_resource(rc_path: &Path, res_path: &Path) {
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env == "msvc" {
        let rc_exe = find_rc_exe().expect("locate Windows SDK rc.exe for PE version resources");
        compile_with_tool(
            "rc.exe",
            &rc_exe,
            &[
                OsStr::new("/nologo"),
                OsStr::new("/x"),
                OsStr::new("/fo"),
                res_path.as_os_str(),
                rc_path.as_os_str(),
            ],
        );
        return;
    }

    let windres = find_windres()
        .unwrap_or_else(|| panic!("locate windres for non-MSVC Windows target env {target_env}"));
    compile_with_tool(
        "windres",
        &windres,
        &[
            OsStr::new("-O"),
            OsStr::new("coff"),
            OsStr::new("-i"),
            rc_path.as_os_str(),
            OsStr::new("-o"),
            res_path.as_os_str(),
        ],
    );
}

fn compile_with_tool(tool_name: &str, tool_path: &Path, args: &[&OsStr]) {
    let output = Command::new(tool_path)
        .args(args)
        .output()
        .unwrap_or_else(|error| panic!("run {}: {error}", tool_path.display()));
    assert!(
        output.status.success(),
        "{tool_name} failed ({}): {}{}",
        tool_path.display(),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn find_rc_exe() -> Option<PathBuf> {
    if let Some(explicit) = env_override_tool(&["RC"]) {
        return Some(explicit);
    }
    if let Some(on_path) = find_on_path("rc.exe") {
        return Some(on_path);
    }

    let arch = host_sdk_arch();
    for root in windows_kits_roots() {
        let bin_dir = root.join("bin");
        if let Some(found) = find_versioned_rc(&bin_dir, arch) {
            return Some(found);
        }
        let direct = bin_dir.join(arch).join("rc.exe");
        if direct.is_file() {
            return Some(direct);
        }
    }
    None
}

fn find_windres() -> Option<PathBuf> {
    if let Some(explicit) = env_override_tool(&["RC", "WINDRES"]) {
        return Some(explicit);
    }
    let target = env::var("TARGET").unwrap_or_default();
    let prefixed = match target.split('-').next() {
        Some("x86_64") => "x86_64-w64-mingw32-windres",
        Some("i686") => "i686-w64-mingw32-windres",
        Some("aarch64") => "aarch64-w64-mingw32-windres",
        _ => "windres",
    };
    find_on_path(prefixed).or_else(|| find_on_path("windres"))
}

fn env_override_tool(prefixes: &[&str]) -> Option<PathBuf> {
    let target = env::var("TARGET").ok();
    for prefix in prefixes {
        if let Some(target) = target.as_deref() {
            for key in [
                format!("{prefix}_{target}"),
                format!("{prefix}_{}", target.replace('-', "_")),
            ] {
                if let Some(value) = env::var_os(&key).filter(|v| !v.is_empty()) {
                    return Some(PathBuf::from(value));
                }
            }
        }
        if let Some(value) = env::var_os(prefix).filter(|v| !v.is_empty()) {
            return Some(PathBuf::from(value));
        }
    }
    None
}

fn find_on_path(tool: &str) -> Option<PathBuf> {
    let path = env::var_os("PATH")?;
    env::split_paths(&path)
        .map(|dir| dir.join(tool))
        .find(|candidate| candidate.is_file())
}

fn host_sdk_arch() -> &'static str {
    let host = env::var("HOST").unwrap_or_default();
    if host.starts_with("x86_64-") {
        "x64"
    } else if host.starts_with("aarch64-") {
        "arm64"
    } else {
        "x86"
    }
}

fn windows_kits_roots() -> Vec<PathBuf> {
    let mut roots = Vec::new();
    for key in [
        r"HKLM\SOFTWARE\Microsoft\Windows Kits\Installed Roots",
        r"HKLM\SOFTWARE\WOW6432Node\Microsoft\Windows Kits\Installed Roots",
    ] {
        for value_name in ["KitsRoot10", "KitsRoot81"] {
            if let Some(path) = query_registry_sz(key, value_name) {
                push_unique_dir(&mut roots, path);
            }
        }
    }
    for env_key in ["ProgramFiles(x86)", "ProgramFiles"] {
        if let Some(base) = env::var_os(env_key) {
            let base = PathBuf::from(base);
            push_unique_dir(&mut roots, base.join(r"Windows Kits\10"));
            push_unique_dir(&mut roots, base.join(r"Windows Kits\8.1"));
        }
    }
    roots
}

fn push_unique_dir(roots: &mut Vec<PathBuf>, candidate: PathBuf) {
    if candidate.is_dir() && !roots.contains(&candidate) {
        roots.push(candidate);
    }
}

fn query_registry_sz(key: &str, value_name: &str) -> Option<PathBuf> {
    let output = Command::new("reg.exe")
        .args(["query", key, "/v", value_name])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_reg_query_sz(&stdout, value_name).map(PathBuf::from)
}

fn parse_reg_query_sz(stdout: &str, value_name: &str) -> Option<String> {
    for line in stdout.lines().map(str::trim) {
        let Some(rest) = line.strip_prefix(value_name) else {
            continue;
        };
        let rest = rest.trim_start();
        if let Some(path) = rest.strip_prefix("REG_SZ") {
            let trimmed = path.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

fn find_versioned_rc(bin_dir: &Path, arch: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(bin_dir).ok()?;
    let mut versions: Vec<((u32, u32, u32, u32), PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if !entry.file_type().ok()?.is_dir() {
                return None;
            }
            let name = entry.file_name().into_string().ok()?;
            let version = parse_sdk_version(&name)?;
            let candidate = path.join(arch).join("rc.exe");
            candidate.is_file().then_some((version, candidate))
        })
        .collect();
    versions.sort_by_key(|right| std::cmp::Reverse(right.0));
    versions.into_iter().next().map(|(_, path)| path)
}

fn parse_sdk_version(name: &str) -> Option<(u32, u32, u32, u32)> {
    let mut parts = name.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let build = parts.next()?.parse().ok()?;
    let rev = parts.next()?.parse().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, build, rev))
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(lib);
}
