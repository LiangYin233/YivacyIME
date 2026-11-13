macro_rules! tests {
    (support) => {
    fn temporary_root(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "yivacy-cli-{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock should be after epoch")
                .as_nanos()
        ))
    }


    };
    (main) => {
        tests!(support);

        #[test]
        fn dictionary_commands_route_sources_and_reject_retired_commands() {
            let root = temporary_root("check-routing");
            std::fs::create_dir_all(&root).unwrap();
            let source = root.join("fixture.dict.yaml");
            std::fs::write(
                &source,
                "---\nname: fixture\ncolumns: [text, code, weight]\n...\n书 shu 100\n",
            ).unwrap();
            for input in [&source, &root] {
                let mut args = vec!["dict".to_owned(), "check".to_owned(), input.to_string_lossy().into_owned()];
                assert_eq!(super::run(args.clone()), 0);
                args.push("--strict".to_owned());
                assert_eq!(super::run(args), 0);
            }
            std::fs::write(
                &source,
                "---\nname: fixture\ncolumns: [text, code, weight]\n...\n书 shu 100\n书 shu 200\n",
            ).unwrap();
            let mut args = vec!["dict".to_owned(), "check".to_owned(), source.to_string_lossy().into_owned()];
            assert_eq!(super::run(args.clone()), 0);
            args.push("--strict".to_owned());
            assert_eq!(super::run(args), 3);

            let out = root.join("out");
            assert_eq!(
                super::run(vec![
                    "dict".to_owned(),
                    "build".to_owned(),
                    "--source".to_owned(),
                    root.to_string_lossy().into_owned(),
                    "--out".to_owned(),
                    out.to_string_lossy().into_owned(),
                ]),
                0
            );
            assert!(out.join("dictionary.bin").is_file());
            assert!(out.join("manifest.json").is_file());

            assert_eq!(super::run(vec!["dict".to_owned()]), 2);
            assert_eq!(super::run(vec!["dict".to_owned(), "build".to_owned()]), 2);
            assert_eq!(super::run(vec!["dict".to_owned(), "check".to_owned()]), 2);
            assert_eq!(
                super::run(vec!["pack".to_owned(), "verify".to_owned(), "dictionary.yvp".to_owned()]),
                2
            );
            std::fs::remove_dir_all(root).unwrap();
        }
    };
    (user) => {
        use super::*;
        tests!(support);

        #[test]
        fn exporting_replaces_an_existing_backup_with_complete_json() {
            let root = temporary_root("user-export");
            std::fs::create_dir_all(&root).unwrap();
            let output = root.join("backup.json");
            std::fs::write(&output, b"previous backup").unwrap();
            assert_eq!(export_user_data(&root.join("user.db"), &output), 0);
            let export: serde_json::Value = serde_json::from_slice(&std::fs::read(&output).unwrap()).unwrap();
            assert!(export["entries"].is_array());
            std::fs::remove_dir_all(root).unwrap();
        }
    };
    (model) => {
        use super::*;
        tests!(support);
    fn valid_grammar_bytes() -> Vec<u8> {
        let mut bytes = vec![0u8; 52];
        const FORMAT: &[u8] = b"Rime::Grammar/1.0";
        bytes[..FORMAT.len()].copy_from_slice(FORMAT);
        bytes[36..40].copy_from_slice(&2u32.to_le_bytes());
        bytes[40..44].copy_from_slice(&4i32.to_le_bytes());
        bytes[48..52].copy_from_slice(&1u32.to_le_bytes());
        bytes
    }

    #[test]
    fn model_import_stages_without_changing_existing_config_unless_enabled() {
        let path = temporary_root("model-import");
        std::fs::create_dir_all(&path).expect("test root should be created");
        let source = path.join("user-grammar.gram");
        std::fs::write(&source, valid_grammar_bytes()).expect("grammar should be written");
        let data_dir = path.join("profile");
        let root = DataRoot::from_path(&data_dir).expect("profile path is absolute");

        assert_eq!(
            run_model_extended(&[
                "model".to_owned(),
                "import".to_owned(),
                source.to_string_lossy().into_owned(),
                "--data-dir".to_owned(),
                data_dir.to_string_lossy().into_owned(),
            ]),
            0
        );
        assert_eq!(root.read_runtime_config().unwrap(), None);
        assert_eq!(
            std::fs::read(root.octagram_model("import-1").unwrap()).unwrap(),
            valid_grammar_bytes()
        );
        let metadata: serde_json::Value = serde_json::from_slice(
            &std::fs::read(root.octagram_model_metadata("import-1").unwrap()).unwrap(),
        )
        .unwrap();
        assert_eq!(metadata, serde_json::json!({"name": "user-grammar"}));

        std::fs::write(root.desired_config_path(), b"broken config").unwrap();
        assert_eq!(
            run_model_extended(&[
                "model".to_owned(),
                "import".to_owned(),
                source.to_string_lossy().into_owned(),
                "--data-dir".to_owned(),
                data_dir.to_string_lossy().into_owned(),
            ]),
            0
        );
        assert!(root.read_runtime_config().is_err());

        let mut existing = yivacy_host::RuntimeConfig::default();
        let mut parameters = yivacy_host::EngineParameters::default();
        parameters.learning.enabled = false;
        existing.log_level = "info".to_owned();
        std::fs::write(
            root.desired_config_path(),
            serde_json::to_vec_pretty(&existing).unwrap(),
        )
        .unwrap();
        {
            let mut transaction = root.transaction();
            transaction
                .update_engine_parameters(|stored| {
                    *stored = parameters.clone();
                    Ok::<_, yivacy_host::ConfigError>(())
                })
                .unwrap();
        }

        assert_eq!(
            run_model_extended(&[
                "model".to_owned(),
                "import".to_owned(),
                source.to_string_lossy().into_owned(),
                "--data-dir".to_owned(),
                data_dir.to_string_lossy().into_owned(),
            ]),
            0
        );
        assert_eq!(root.read_runtime_config().unwrap(), Some(existing.clone()));

        assert_eq!(
            run_model_extended(&[
                "model".to_owned(),
                "import".to_owned(),
                source.to_string_lossy().into_owned(),
                "--data-dir".to_owned(),
                data_dir.to_string_lossy().into_owned(),
                "--enable".to_owned(),
            ]),
            0
        );
        let enabled = root.read_runtime_config().unwrap().unwrap();
        assert_eq!(enabled.octagram_model_id.as_deref(), Some("import-4"));
        assert!(!root.read_engine_parameters().unwrap().unwrap().learning.enabled);
        assert_eq!(enabled.log_level, existing.log_level);
        let _ = std::fs::remove_dir_all(path);
    }

    #[test]
    fn invalid_model_import_does_not_publish_a_resource_or_config() {
        let path = temporary_root("invalid-model-import");
        std::fs::create_dir_all(&path).expect("test root should be created");
        let source = path.join("invalid.gram");
        std::fs::write(&source, b"not an Octagram model").expect("invalid model should be written");
        let data_dir = path.join("profile");

        assert_eq!(
            run_model_extended(&[
                "model".to_owned(),
                "import".to_owned(),
                source.to_string_lossy().into_owned(),
                "--data-dir".to_owned(),
                data_dir.to_string_lossy().into_owned(),
            ]),
            3
        );
        let root = DataRoot::from_path(&data_dir).unwrap();
        assert!(!root.octagram_models_dir().exists());
        assert_eq!(root.read_runtime_config().unwrap(), None);
        let _ = std::fs::remove_dir_all(path);
    }


    };
    (dictionary) => {
        use super::*;
        tests!(support);

        #[test]
        fn dictionary_check_reports_row_errors_and_optional_strict_warnings() {
            let root = temporary_root("dict-check");
            std::fs::create_dir_all(&root).unwrap();
            let source = root.join("fixture.dict.yaml");
            std::fs::write(
                &source,
                "---\nname: fixture\ncolumns: [text, code, weight]\n...\n书 shu 100\n",
            ).unwrap();
            assert_eq!(check(&root, false), 0);
            assert_eq!(check(&source, false), 0);
            assert_eq!(check(&source, true), 0);

            std::fs::write(
                &source,
                "---\nname: fixture\ncolumns: [text, code, weight]\n...\n书 shu 100\n书 shu 200\n",
            ).unwrap();
            assert_eq!(check(&root, false), 0);
            assert_eq!(check(&root, true), 3);

            std::fs::write(
                &source,
                "---\nname: fixture\ncolumns: [text, code, weight]\n...\n书 shu 100\n书 shu 99%\n",
            ).unwrap();
            assert_eq!(check(&root, false), 3);
            assert_eq!(check(&root, true), 3);

            std::fs::remove_dir_all(root).unwrap();
        }

        #[test]
        fn dictionary_build_writes_the_image_before_the_manifest() {
            let root = temporary_root("dict-build");
            std::fs::create_dir_all(&root).unwrap();
            let source = root.join("fixture.dict.yaml");
            std::fs::write(
                &source,
                "---\ncolumns: [text, code, weight]\n...\n书 shu 100\n词 ci 5\n",
            ).unwrap();
            let out = root.join("nested/out");

            assert_eq!(build(&root, &out), 0);
            let image = std::fs::read(out.join(IMAGE_FILE)).unwrap();
            assert_eq!(
                yivacy_dict::MemoryDictionary::from_bytes(image)
                    .unwrap()
                    .candidate_count(),
                2
            );
            let manifest: yivacy_rime_import::BuildManifest =
                serde_json::from_slice(&std::fs::read(out.join(MANIFEST_FILE)).unwrap()).unwrap();
            assert_eq!(manifest.total_rows, 2);
            assert_eq!(manifest.files.len(), 1);
            assert_eq!(manifest.files[0].file, "fixture.dict.yaml");
            assert_eq!(manifest.source_digest.len(), 64);

            std::fs::write(
                &source,
                "---\nvocabulary: preset\ncolumns: [text, code, weight]\n...\n书 shu 100\n",
            ).unwrap();
            let invalid_out = root.join("invalid");
            assert_eq!(build(&root, &invalid_out), 3);
            assert!(!invalid_out.join(IMAGE_FILE).exists());
            assert!(!invalid_out.join(MANIFEST_FILE).exists());
            assert_eq!(build(&root.join("missing"), &invalid_out), 3);
            assert!(!invalid_out.join(IMAGE_FILE).exists());

            std::fs::remove_dir_all(root).unwrap();
        }
    };
}
