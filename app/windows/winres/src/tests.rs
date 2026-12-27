macro_rules! yivacy_tests {
    (lib) => {
        use super::*;

        #[test]
        fn renders_version_script_and_parses_sdk_and_registry_inputs() {
            let script = render_rc_script(
                &PackageMetadata {
                    target: ResourceTarget::Cdylib,
                    icon: Some(Path::new("logo.ico")),
                    file_description: r#"Test "Quoted" \ Path"#,
                    file_name: "yivacy_tsf.dll",
                },
                "0.25.3",
                (0, 25, 3, 0),
            );
            assert!(script.contains("#pragma code_page(65001)"));
            assert!(script.contains("FILEVERSION 0, 25, 3, 0"));
            assert!(script.contains("PRODUCTVERSION 0, 25, 3, 0"));
            assert!(script.contains("FILETYPE 0x2"));
            assert!(script.contains("1 ICON \"logo.ico\""));
            assert!(script.contains(r#"VALUE "FileDescription", "Test ""Quoted"" \\ Path""#));
            assert!(script.contains(r#"VALUE "OriginalFilename", "yivacy_tsf.dll""#));
            assert!(script.contains(r#"VALUE "FileVersion", "0.25.3""#));

            assert_eq!(parse_version_parts("2026.12.21-1961987"), Some((2026, 12, 21, 0)));
            assert_eq!(parse_version_parts("2026.01.05+abc1234"), Some((2026, 1, 5, 0)));
            assert_eq!(parse_version_parts("1.2.3.4"), Some((1, 2, 3, 4)));
            assert_eq!(parse_version_parts("dev-abc1234"), None);

            assert_eq!(parse_sdk_version("10.0.26100.0"), Some((10, 0, 26100, 0)));
            assert_eq!(parse_sdk_version("x64"), None);
            assert!(parse_sdk_version("10.0.26100.0") > parse_sdk_version("10.0.22621.0"));

            let reg_out = "\r\nHKEY_LOCAL_MACHINE\\SOFTWARE\\Microsoft\\Windows Kits\\Installed Roots\r\n    KitsRoot10    REG_SZ    C:\\Program Files (x86)\\Windows Kits\\10\\\r\n";
            assert_eq!(
                parse_reg_query_sz(reg_out, "KitsRoot10").as_deref(),
                Some("C:\\Program Files (x86)\\Windows Kits\\10\\")
            );
        }

        #[cfg(windows)]
        #[test]
        fn locates_windows_sdk_rc_and_compiles_res_file() {
            let rc_exe = find_rc_exe().expect("Windows SDK rc.exe should be discoverable");
            assert!(rc_exe.is_file());

            let temp = env::temp_dir().join(format!("yivacy-winres-test-{}", std::process::id()));
            fs::create_dir_all(&temp).unwrap();
            let rc_path = temp.join("test.rc");
            let res_path = temp.join("test.res");
            let script = render_rc_script(
                &PackageMetadata {
                    target: ResourceTarget::Binary("yivacy-test"),
                    icon: None,
                    file_description: "Yivacy Test Binary",
                    file_name: "yivacy-test.exe",
                },
                "1.2.3",
                (1, 2, 3, 0),
            );
            fs::write(&rc_path, script).unwrap();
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
            assert!(fs::metadata(&res_path).unwrap().len() > 0);
            let _ = fs::remove_dir_all(&temp);
        }
    };
}
