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
        fn dictionary_check_routes_rime_files_and_directories_with_optional_strictness() {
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
        existing.dictionary_ids = vec!["my-dictionary".to_owned()];
        let mut parameters = yivacy_host::EngineParameters::default();
        parameters.learning.enabled = false;
        existing.log_level = "info".to_owned();
        std::fs::write(
            root.desired_config_path(),
            serde_json::to_vec_pretty(&existing).unwrap(),
        )
        .unwrap();
        {
            let mut transaction = root.transaction().unwrap();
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
        assert_eq!(enabled.dictionary_ids, existing.dictionary_ids);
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
    fn jsonl_check_and_import_share_read_and_parse_errors() {
        let root = temporary_root("jsonl");
        std::fs::create_dir_all(&root).unwrap();
        let source = root.join("dictionary.jsonl");
        let output = root.join("dictionary.yvp");
        assert_eq!(check_jsonl(&source), 4);
        assert_eq!(import_jsonl(&source, &output), 4);
        assert!(!output.exists());

        std::fs::write(&source, "{invalid").unwrap();
        assert_eq!(check_jsonl(&source), 3);
        assert_eq!(import_jsonl(&source, &output), 3);
        assert!(!output.exists());

        let dictionary = MemoryDictionary::new([yivacy_dict::DictionaryEntry::from_syllables(
            "书",
            ["shu"],
            100,
        )]);
        std::fs::write(&source, yivacy_rime_import::dictionary_to_jsonl(&dictionary)).unwrap();
        assert_eq!(check_jsonl(&source), 0);
        assert_eq!(import_jsonl(&source, &output), 0);
        let dictionary = yivacy_dict::pack::load_file(&output).unwrap();
        assert_eq!(dictionary.candidate_count(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn rime_import_writes_a_single_version_v1_yvp_pack() {
        let root = temporary_root("rime-import");
        std::fs::create_dir_all(&root).expect("test root should be created");
        let source = root.join("fixture.dict.yaml");
        let output = root.join("fixture.yvp");
        std::fs::write(
            &source,
            "---\nname: fixture\ncolumns: [text, code, weight]\n...\n书 shu 100\n",
        )
        .expect("Rime fixture should be written");

        assert_eq!(import_rime(&source, &output, false), 0);
        let pack = std::fs::read(&output).expect("YVP pack should be written");
        assert_eq!(&pack[..4], b"YVP\0");
        assert_eq!(u16::from_le_bytes(pack[4..6].try_into().unwrap()), 1);
        assert_eq!(&pack[8..12], b"YDI1");

        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);
        let dictionary = yivacy_dict::pack::load_file(&output).expect("YVP pack should load");
        assert_eq!(dictionary.candidate_count(), 1);

        let _ = std::fs::remove_dir_all(root);
    }
    };
    (pack) => {
        tests!(support);

        #[test]
        fn verify_rejects_unsupported_pack_versions() {
            let root = temporary_root("unsupported-pack");
            std::fs::create_dir_all(&root).expect("test root should be created");
            let path = root.join("unsupported-v2.yvp");
            let mut bytes = yivacy_dict::pack::encode(&built_in_entries());
            bytes[4..6].copy_from_slice(&2u16.to_le_bytes());
            std::fs::write(&path, bytes).expect("unsupported-version pack should be written");

            assert_eq!(verify_pack(&path), 5);
            let _ = std::fs::remove_dir_all(root);
        }
    };
}
