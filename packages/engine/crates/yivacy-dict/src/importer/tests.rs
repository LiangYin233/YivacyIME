macro_rules! yivacy_tests {
    (compiler) => {
        use super::*;

        fn source_input<'a>(file: &'a str, text: &'a str) -> DictionarySourceInput<'a> {
            DictionarySourceInput {
                file,
                bytes: text.as_bytes(),
                modified_unix_nanos: 0,
            }
        }

        #[test]
        fn compiles_and_merges_yaml_dicts_and_drops_image_when_any_row_errors() {
            let a = "---\nname: core\ncolumns:\n  - code\n  - text\n  - weight\n...\nni hao\t你好\t50\n";
            let b = "---\nname: extra\n...\n世界 shi jie 80\n拼音 pin yin\n";

            let report = build_sources(
                [
                    source_input("b.dict.yaml", b),
                    source_input("a.dict.yaml", a),
                ],
                BuildOptions::default(),
            )
            .unwrap();
            assert_eq!(report.manifest.total_rows, 3);
            assert_eq!(report.manifest.files.len(), 2);
            assert_eq!(report.manifest.files[0].file, "a.dict.yaml");
            assert_eq!(report.manifest.files[1].file, "b.dict.yaml");
            assert!(report.diagnostics.is_empty());

            let nihao: Vec<_> = report.dictionary.lookup("nihao", 10).collect();
            assert_eq!(nihao.len(), 1);
            assert_eq!(nihao[0].text(), "你好");
            assert_eq!(nihao[0].weight(), 50);

            let world: Vec<_> = report.dictionary.lookup("shijie", 10).collect();
            assert_eq!(world[0].text(), "世界");
            assert_eq!(world[0].weight(), 80);

            let pinyin: Vec<_> = report.dictionary.lookup("pinyin", 10).collect();
            assert_eq!(pinyin[0].text(), "拼音");

            // Invalid weights emit a Warning and skip the row; Error severity (such as empty text) drops the image.
            let skip_weight = "---\nname: skip_weight\n...\n正常\tzheng chang\t10\n百分\tbai fen\t50%\n坏权\thuai quan\t-5\n单位\tdan wei\t10s\n";
            let skipped_report = build_sources(
                [
                    source_input("a.dict.yaml", a),
                    source_input("b.dict.yaml", b),
                    source_input("skip_weight.dict.yaml", skip_weight),
                ],
                BuildOptions::default(),
            )
            .unwrap();
            assert!(skipped_report
                .diagnostics
                .iter()
                .all(|d| d.severity == DiagnosticSeverity::Warning));
            assert_eq!(skipped_report.diagnostics.len(), 3);
            assert_eq!(
                skipped_report.dictionary.lookup("zhengchang", 10).count(),
                1
            );
            assert_eq!(skipped_report.dictionary.lookup("baifen", 10).count(), 0);
            assert_eq!(skipped_report.dictionary.lookup("huaiquan", 10).count(), 0);
            assert_eq!(skipped_report.dictionary.lookup("danwei", 10).count(), 0);

            // Digits/symbols in codes emit Warnings and skip the row; Error severity drops the image.
            let warn_codes = "---\nname: warn_codes\n...\n\
                 5G\t5g\n\
                 坏码\thuai1\t10\n\
                 C++\tc++\n\
                 Type-C接口\tType-C'jiē'kǒu\n\
                 正常带数字词\twǔ'G'shǒu'jī\n";
            let warned_report = build_sources(
                [
                    source_input("a.dict.yaml", a),
                    source_input("b.dict.yaml", b),
                    source_input("skip_weight.dict.yaml", skip_weight),
                    source_input("warn_codes.dict.yaml", warn_codes),
                ],
                BuildOptions::default(),
            )
            .unwrap();
            assert!(warned_report
                .diagnostics
                .iter()
                .all(|d| d.severity == DiagnosticSeverity::Warning));
            assert_eq!(warned_report.diagnostics.len(), 7);
            assert!(
                warned_report
                    .diagnostics
                    .iter()
                    .filter(|d| d.message == "code_contains_unsupported_chars")
                    .count()
                    == 4
            );
            assert_eq!(
                warned_report
                    .dictionary
                    .lookup("wugshouji", 10)
                    .next()
                    .unwrap()
                    .text(),
                "正常带数字词"
            );
            assert_eq!(warned_report.dictionary.lookup("c", 10).count(), 0);

            // Empty text stays fatal, so the whole image is dropped.
            let failed = build_sources(
                [
                    source_input("a.dict.yaml", a),
                    source_input(
                        "bad.dict.yaml",
                        "---\nname: bad\ncolumns: [code, text, weight]\n...\nbad\t\t10\n",
                    ),
                ],
                BuildOptions::default(),
            )
            .unwrap();
            assert!(failed
                .diagnostics
                .iter()
                .any(|d| d.severity == DiagnosticSeverity::Error && d.message == "text_is_empty"));
            assert_eq!(failed.dictionary.candidate_count(), 0);
            assert_eq!(failed.manifest.total_rows, 0);
        }

        #[test]
        fn imports_mixed_chinese_english_entries_with_expected_syllables_and_case_folding() {
            let report = build_source(
                "mixed.dict.yaml",
                "---\nname: mixed\nversion: \"LTS\"\nsort: original\n...\n\
                 AD钙奶\tAD'gài'nǎi\n\
                 Bluetooth耳机\tBluetooth'ěr'jī\n\
                 三无Marblue\tsān'wú'Marblue\n\
                 5G手机\twǔ'G'shǒu'jī\n\
                 5G\twug\n\
                 5G\twu g\n\
                 Model S\tModel'S\n\
                 哆啦A梦\tduō'lā'A'mèng\n\
                 make\tmake\n\
                 blue\tblue\n"
                    .as_bytes(),
            )
            .unwrap();
            assert!(
                report
                    .diagnostics
                    .iter()
                    .all(|d| d.severity == DiagnosticSeverity::Warning),
                "unexpected errors: {:?}",
                report.diagnostics
            );

            let ad: Vec<_> = report.dictionary.lookup("adgainai", 8).collect();
            assert_eq!(ad[0].text(), "AD钙奶");
            assert_eq!(
                ad[0].syllables().collect::<Vec<_>>(),
                vec!["ad", "gai", "nai"]
            );

            let bt: Vec<_> = report.dictionary.lookup("bluetootherji", 8).collect();
            assert_eq!(bt[0].text(), "Bluetooth耳机");
            assert_eq!(
                bt[0].syllables().collect::<Vec<_>>(),
                vec!["bluetooth", "er", "ji"]
            );

            let marblue: Vec<_> = report.dictionary.lookup("sanwumarblue", 8).collect();
            assert_eq!(marblue[0].text(), "三无Marblue");
            assert_eq!(
                marblue[0].syllables().collect::<Vec<_>>(),
                vec!["san", "wu", "marblue"]
            );

            let g5_phone: Vec<_> = report.dictionary.lookup("wugshouji", 8).collect();
            assert_eq!(g5_phone[0].text(), "5G手机");
            assert_eq!(
                g5_phone[0].syllables().collect::<Vec<_>>(),
                vec!["wu", "g", "shou", "ji"]
            );

            let wug: Vec<_> = report.dictionary.lookup("wug", 8).collect();
            assert_eq!(wug.len(), 2);
            assert!(wug.iter().any(|e| !e.reading_is_authoritative()));
            assert!(wug
                .iter()
                .any(|e| e.reading_is_authoritative() && e.syllables().eq(["wu", "g"])));

            let model_s: Vec<_> = report.dictionary.lookup("models", 8).collect();
            assert_eq!(model_s[0].text(), "Model S");
            assert!(!model_s[0].reading_is_authoritative());

            let doraemon: Vec<_> = report.dictionary.lookup("duolaameng", 8).collect();
            assert_eq!(doraemon[0].text(), "哆啦A梦");
            assert_eq!(
                doraemon[0].syllables().collect::<Vec<_>>(),
                vec!["duo", "la", "a", "meng"]
            );

            let make_rows: Vec<_> = report.dictionary.lookup("make", 8).collect();
            assert_eq!(make_rows[0].text(), "make");
            assert!(!make_rows[0].reading_is_authoritative());

            let blue_rows: Vec<_> = report.dictionary.lookup("blue", 8).collect();
            assert_eq!(blue_rows[0].text(), "blue");
            assert!(!blue_rows[0].reading_is_authoritative());
            assert_eq!(report.dictionary.lookup("blve", 8).count(), 0);
        }

        #[test]
        fn supports_toned_pinyin_new_syllables_and_fourth_column_annotation() {
            let report = build_source(
                "toned.dict.yaml",
                "---\nname: toned\n...\n\
                 鼻塞\tbí sāi\t100\t鼻塞(sè)\n\
                 绿色\tlǜ sè\t200\n\
                 呣\tm\u{0300}\t4\n\
                 嗯\tǹg\t5\n\
                 𰻝𰻝面\tbiáng biáng miàn\t45\n\
                 挼\truá\t60\n"
                    .as_bytes(),
            )
            .unwrap();
            assert!(
                report.diagnostics.is_empty(),
                "unexpected diagnostics: {:?}",
                report.diagnostics
            );

            let bisai: Vec<_> = report.dictionary.lookup("bisai", 10).collect();
            assert_eq!(bisai.len(), 1);
            assert_eq!(bisai[0].text(), "鼻塞");
            assert_eq!(bisai[0].annotation(), Some("鼻塞(sè)"));
            assert_eq!(bisai[0].syllables().collect::<Vec<_>>(), vec!["bi", "sai"]);

            let lvse: Vec<_> = report.dictionary.lookup("lvse", 10).collect();
            assert_eq!(lvse.len(), 1);
            assert_eq!(lvse[0].syllables().collect::<Vec<_>>(), vec!["lv", "se"]);

            let biang: Vec<_> = report.dictionary.lookup("biangbiangmian", 10).collect();
            assert_eq!(biang.len(), 1);
            assert_eq!(
                biang[0].syllables().collect::<Vec<_>>(),
                vec!["biang", "biang", "mian"]
            );

            let rua: Vec<_> = report.dictionary.lookup("rua", 10).collect();
            assert_eq!(rua.len(), 1);
            assert_eq!(rua[0].syllables().collect::<Vec<_>>(), vec!["rua"]);

            // `m` and `ng` stay erased at compile time without failing the import.
            assert_eq!(report.dictionary.lookup("m", 10).count(), 0);
            assert_eq!(report.dictionary.lookup("ng", 10).count(), 0);
        }

        #[test]
        fn image_bytes_round_trip_and_source_digest_tracks_content_changes() {
            let empty_report = build_sources([], BuildOptions::default()).unwrap();
            assert_eq!(empty_report.dictionary.candidate_count(), 0);

            let solo = "---\nname: solo\n...\n测试\tce shi\t42\n";
            let digest_before = sources_digest([source_input("solo.dict.yaml", solo)]);
            assert_eq!(
                sources_digest([source_input("solo.dict.yaml", solo)]),
                digest_before
            );

            let bytes_report = build_sources_to_bytes(
                [source_input("solo.dict.yaml", solo)],
                BuildOptions::default(),
            )
            .unwrap();
            assert_eq!(bytes_report.manifest.source_digest, digest_before);
            let image = MemoryDictionary::from_bytes(bytes_report.dictionary).unwrap();
            assert_eq!(image.lookup("ceshi", 10).next().unwrap().text(), "测试");

            // Modifying `.dict.yaml` must change source digest.
            let updated = "---\nname: solo\n...\n测试\tce shi\t43\n";
            assert_ne!(
                sources_digest([source_input("solo.dict.yaml", updated)]),
                digest_before
            );
        }

        #[test]
        fn parses_whitespace_rows_across_column_orders_and_ignores_missing_ellipsis_headers_as_rows() {
            let r1 = build_source(
                "ctw.dict.yaml",
                "---\nname: ctw\ncolumns:\n  - code\n  - text\n  - weight\n...\nni hao 你好 50\npin yin 拼音\n"
                    .as_bytes(),
            )
            .unwrap();
            assert!(
                r1.diagnostics.is_empty(),
                "unexpected diagnostics: {:?}",
                r1.diagnostics
            );
            assert_eq!(r1.manifest.total_rows, 2);
            let nihao: Vec<_> = r1.dictionary.lookup("nihao", 8).collect();
            assert_eq!(nihao[0].text(), "你好");
            assert_eq!(nihao[0].weight(), 50);
            let pinyin: Vec<_> = r1.dictionary.lookup("pinyin", 8).collect();
            assert_eq!(pinyin[0].text(), "拼音");
            assert_eq!(pinyin[0].weight(), 0);

            let r2 = build_source(
                "cwt.dict.yaml",
                "---\nname: cwt\ncolumns:\n  - code\n  - weight\n  - text\n...\nni hao 75 你好\nshi jie 世界\n"
                    .as_bytes(),
            )
            .unwrap();
            assert!(
                r2.diagnostics.is_empty(),
                "unexpected diagnostics: {:?}",
                r2.diagnostics
            );
            let nihao2: Vec<_> = r2.dictionary.lookup("nihao", 8).collect();
            assert_eq!(nihao2[0].text(), "你好");
            assert_eq!(nihao2[0].weight(), 75);
            let shijie: Vec<_> = r2.dictionary.lookup("shijie", 8).collect();
            assert_eq!(shijie[0].text(), "世界");
            assert_eq!(shijie[0].weight(), 0);

            let r3 = build_source(
                "wct.dict.yaml",
                "---\nname: wct\ncolumns:\n  - weight\n  - code\n  - text\n...\n90 bei jing 北京\n"
                    .as_bytes(),
            )
            .unwrap();
            assert!(
                r3.diagnostics.is_empty(),
                "unexpected diagnostics: {:?}",
                r3.diagnostics
            );
            let beijing: Vec<_> = r3.dictionary.lookup("beijing", 8).collect();
            assert_eq!(beijing[0].text(), "北京");
            assert_eq!(beijing[0].weight(), 90);

            let r4 = build_source(
                "twc.dict.yaml",
                "---\nname: twc\ncolumns:\n  - text\n  - weight\n  - code\n...\n上海 60 shang hai\n"
                    .as_bytes(),
            )
            .unwrap();
            assert!(
                r4.diagnostics.is_empty(),
                "unexpected diagnostics: {:?}",
                r4.diagnostics
            );
            let shanghai: Vec<_> = r4.dictionary.lookup("shanghai", 8).collect();
            assert_eq!(shanghai[0].text(), "上海");
            assert_eq!(shanghai[0].weight(), 60);

            // Header-only YAML without `...` imports 0 rows and emits no diagnostics.
            let r5 = build_source("header_only.dict.yaml", b"---\nname: empty\n").unwrap();
            assert!(
                r5.diagnostics.is_empty(),
                "unexpected diagnostics: {:?}",
                r5.diagnostics
            );
            assert_eq!(r5.manifest.total_rows, 0);

            // Invalid YAML without `...` reports only `invalid_yaml_header`, never row errors.
            let r6 = build_source(
                "broken_header.dict.yaml",
                b"---\nname: [unclosed\nversion: \"1.0\"\n",
            )
            .unwrap();
            assert_eq!(r6.diagnostics.len(), 1);
            assert_eq!(r6.diagnostics[0].message, "invalid_yaml_header");
            assert_eq!(r6.manifest.total_rows, 0);
        }

        #[test]
        fn streaming_builder_warns_on_duplicate_rows_and_retains_max_weight() {
            let report = build_source(
                "dup.dict.yaml",
                "---\nname: dup\n...\n\
                 测试\tce shi\t10\n\
                 测试\tce shi\t50\n\
                 测试\tce shi\t20\n"
                    .as_bytes(),
            )
            .unwrap();
            assert_eq!(report.manifest.files[0].rows, 3);
            assert_eq!(report.manifest.total_rows, 1);
            assert_eq!(
                report
                    .diagnostics
                    .iter()
                    .filter(|d| d.message == "duplicate_merged_max")
                    .count(),
                2
            );
            let rows: Vec<_> = report.dictionary.lookup("ceshi", 8).collect();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].weight(), 50);
        }

        #[test]
        fn auto_generates_multi_pinyin_for_codeless_columns_and_default_headers() {
            // Explicit `columns: [text]` and `[text, weight]` (both tab and whitespace delimited).
            let report = build_source(
                "codeless.dict.yaml",
                "---\nname: codeless\ncolumns:\n  - text\n  - weight\n...\n\
                 重庆\t90\n\
                 银行 80\n\
                 绿色\n\
                 略\t15\n\
                 AD钙奶\t40\n\
                 make\n"
                    .as_bytes(),
            )
            .unwrap();
            assert!(
                report.diagnostics.is_empty(),
                "unexpected diagnostics: {:?}",
                report.diagnostics
            );

            let cq1: Vec<_> = report.dictionary.lookup("chongqing", 8).collect();
            let cq2: Vec<_> = report.dictionary.lookup("zhongqing", 8).collect();
            assert_eq!(cq1.len(), 1);
            assert_eq!(cq1[0].text(), "重庆");
            assert_eq!(cq1[0].weight(), 90);
            assert_eq!(cq2.len(), 1);
            assert_eq!(cq2[0].text(), "重庆");

            let yh1: Vec<_> = report.dictionary.lookup("yinhang", 8).collect();
            let yh2: Vec<_> = report.dictionary.lookup("yinxing", 8).collect();
            assert_eq!(yh1[0].text(), "银行");
            assert_eq!(yh1[0].weight(), 80);
            assert_eq!(yh2[0].text(), "银行");

            let lvse: Vec<_> = report.dictionary.lookup("lvse", 8).collect();
            assert_eq!(lvse.len(), 1);
            assert_eq!(lvse[0].syllables().collect::<Vec<_>>(), vec!["lv", "se"]);
            assert_eq!(
                report
                    .dictionary
                    .lookup("lve", 8)
                    .next()
                    .unwrap()
                    .syllables()
                    .collect::<Vec<_>>(),
                vec!["lve"]
            );

            let ad: Vec<_> = report.dictionary.lookup("adgainai", 8).collect();
            assert_eq!(ad[0].text(), "AD钙奶");
            assert_eq!(
                ad[0].syllables().collect::<Vec<_>>(),
                vec!["ad", "gai", "nai"]
            );

            let make: Vec<_> = report.dictionary.lookup("make", 8).collect();
            assert_eq!(make[0].text(), "make");
            assert!(!make[0].reading_is_authoritative());

            // Default header without explicit `columns:` supports omitted code rows and
            // rejects invalid weights with a Warning.
            let mixed_report = build_source(
                "default_mixed.dict.yaml",
                "---\nname: default_mixed\n...\n\
                 明确\tming que\t60\n\
                 单列词\n\
                 双列带权\t70\n\
                 空白带权 75\n\
                 5G手机\n\
                 坏权\t50%\n\
                 呣\n"
                    .as_bytes(),
            )
            .unwrap();
            assert!(
                mixed_report
                    .diagnostics
                    .iter()
                    .all(|d| d.severity == DiagnosticSeverity::Warning),
                "unexpected errors: {:?}",
                mixed_report.diagnostics
            );
            assert_eq!(mixed_report.diagnostics.len(), 2);
            assert_eq!(
                mixed_report
                    .dictionary
                    .lookup("mingque", 8)
                    .next()
                    .unwrap()
                    .text(),
                "明确"
            );
            assert_eq!(
                mixed_report
                    .dictionary
                    .lookup("danlieci", 8)
                    .next()
                    .unwrap()
                    .text(),
                "单列词"
            );
            assert_eq!(
                mixed_report
                    .dictionary
                    .lookup("shuangliedaiquan", 8)
                    .next()
                    .unwrap()
                    .weight(),
                70
            );
            assert_eq!(
                mixed_report
                    .dictionary
                    .lookup("kongbaidaiquan", 8)
                    .next()
                    .unwrap()
                    .weight(),
                75
            );
            assert_eq!(mixed_report.dictionary.lookup("m", 8).count(), 0);

            // Explicit `columns: [text, code, weight]` still requires `code`.
            let strict_report = build_source(
                "strict.dict.yaml",
                "---\nname: strict\ncolumns:\n  - text\n  - code\n  - weight\n...\n单列\n".as_bytes(),
            )
            .unwrap();
            assert!(
                strict_report
                    .diagnostics
                    .iter()
                    .any(|d| d.severity == DiagnosticSeverity::Error
                        && d.message == "row_has_too_few_columns")
            );
            assert_eq!(strict_report.dictionary.candidate_count(), 0);

            // `yivacy_code_kind: literal` requires a `code` column.
            let bad_literal_report = build_source(
                "bad_literal.dict.yaml",
                "---\nname: bad_literal\nyivacy_code_kind: literal\ncolumns:\n  - text\n...\n测试\n"
                    .as_bytes(),
            )
            .unwrap();
            assert!(bad_literal_report.diagnostics.iter().any(|d| {
                d.severity == DiagnosticSeverity::Error
                    && d.message == "yivacy_code_kind_literal_requires_code"
            }));
        }

        #[test]
        fn preserves_zhu_in_simplified_terms_and_annotations() {
            let report = build_source(
                "zhu.dict.yaml",
                "---\nname: zhu\n...\n\
                 显著\txian zhu\t100\t效果顯著\n\
                 顯著\txian zhu\t50\n\
                 著稱\tzhu cheng\t100\t編著\n\
                 论著\tlun zhu\t100\n"
                    .as_bytes(),
            )
            .unwrap();
            assert_eq!(report.error_count, 0);
            assert_eq!(report.manifest.total_rows, 3);
            for (code, expected, annotation) in [
                ("xianzhu", "显著", Some("效果显著")),
                ("zhucheng", "著称", Some("编著")),
                ("lunzhu", "论著", None),
            ] {
                let entry = report.dictionary.lookup(code, 8).next().unwrap();
                assert_eq!(entry.text(), expected);
                assert_eq!(entry.weight(), 100);
                assert_eq!(entry.annotation(), annotation);
            }
        }

        #[test]
        fn caps_auto_pinyin_polyphone_expansion_and_converts_traditional_entries_to_simplified() {
            // 5 polyphonic characters (32 combinations) keep the 8 most likely readings.
            // Traditional entries convert to Simplified, and duplicates merge by max weight.
            let report = build_source(
                "t2s.dict.yaml",
                "---\nname: t2s\ncolumns:\n  - text\n  - weight\n...\n\
                 重長行樂還\t10\n\
                 頭髮\t55\n\
                 圖書館\t80\n\
                 AD鈣奶\t66\n"
                    .as_bytes(),
            )
            .unwrap();
            assert!(
                report.diagnostics.is_empty(),
                "unexpected diagnostics: {:?}",
                report.diagnostics
            );

            let hair: Vec<_> = report.dictionary.lookup("toufa", 8).collect();
            assert_eq!(hair.len(), 1);
            assert_eq!(hair[0].text(), "头发");
            assert_eq!(hair[0].weight(), 55);

            let library: Vec<_> = report.dictionary.lookup("tushuguan", 8).collect();
            assert_eq!(library.len(), 1);
            assert_eq!(library[0].text(), "图书馆");

            let ad: Vec<_> = report.dictionary.lookup("adgainai", 8).collect();
            assert_eq!(ad[0].text(), "AD钙奶");

            // The bounded expansion keeps total candidates far below the 32-combination product.
            assert_eq!(report.dictionary.candidate_count(), 11);

            // Explicit-code Traditional and Simplified rows merge after T2s conversion.
            let merged_report = build_source(
                "merged.dict.yaml",
                "---\nname: merged\n...\n\
                 測試\tce shi\t20\t繁體注釋\n\
                 测试\tce shi\t90\n"
                    .as_bytes(),
            )
            .unwrap();
            assert_eq!(merged_report.manifest.total_rows, 1);
            assert_eq!(
                merged_report
                    .diagnostics
                    .iter()
                    .filter(|d| d.message == "duplicate_merged_max")
                    .count(),
                1
            );
            let rows: Vec<_> = merged_report.dictionary.lookup("ceshi", 8).collect();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].text(), "测试");
            assert_eq!(rows[0].weight(), 90);
            assert_eq!(rows[0].annotation(), Some("繁体注释"));
        }

        #[test]
        fn reads_explicit_unseparated_polyphone_codes_by_equal_length_syllables() {
            let report = build_source(
                "readings.dict.yaml",
                "---\nname: readings\n...\n\
                 西安\txian\t50\n\
                 方案\tfangan\t60\n"
                    .as_bytes(),
            )
            .unwrap();
            assert!(
                report.diagnostics.is_empty(),
                "unexpected diagnostics: {:?}",
                report.diagnostics
            );
            let xian: Vec<_> = report.dictionary.lookup("xian", 8).collect();
            let xi_an = xian
                .iter()
                .find(|entry| entry.text() == "西安")
                .expect("西安 should be indexed under xian");
            assert_eq!(xi_an.syllables().collect::<Vec<_>>(), vec!["xi", "an"]);
            let fangan: Vec<_> = report.dictionary.lookup("fangan", 8).collect();
            let fang_an = fangan
                .iter()
                .find(|entry| entry.text() == "方案")
                .expect("方案 should be indexed under fangan");
            assert_eq!(fang_an.syllables().collect::<Vec<_>>(), vec!["fang", "an"]);
        }

        #[test]
        fn bounds_auto_pinyin_for_an_eighteen_combination_polyphone() {
            let report = build_source(
                "polyphone.dict.yaml",
                "---\nname: polyphone\ncolumns:\n  - text\n...\n\
                 参参长\n"
                    .as_bytes(),
            )
            .unwrap();
            assert!(
                report.diagnostics.is_empty(),
                "unexpected diagnostics: {:?}",
                report.diagnostics
            );
            assert_eq!(report.dictionary.candidate_count(), 8);
            for (code, expected) in [
                ("cancanzhang", true),
                ("cencanchang", true),
                ("cencenzhang", false),
            ] {
                let found = report
                    .dictionary
                    .lookup(code, 8)
                    .any(|entry| entry.text() == "参参长");
                assert_eq!(found, expected, "code={code}");
            }
        }

        #[test]
        fn warns_and_skips_overlong_text_code_and_annotation_rows() {
            use yivacy_types::MAX_ENTRY_CHARS;

            let long_text = "好".repeat(MAX_ENTRY_CHARS + 1);
            let long_code = "a".repeat(MAX_CODE_LENGTH + 1);
            let long_annotation = "注".repeat(MAX_ENTRY_CHARS + 1);
            let report = build_source(
                "limits.dict.yaml",
                format!(
                    "---\nname: limits\ncolumns: [text, code, weight, annotation]\n...\n\
                     正常\tzheng chang\t10\t\n\
                     {long_text}\tchang bian ma\t10\t\n\
                     好码\t{long_code}\t10\t\n\
                     好注\thao zhu\t10\t{long_annotation}\n"
                )
                .as_bytes(),
            )
            .unwrap();
            assert_eq!(report.error_count, 0);
            assert_eq!(report.warning_count, 3);
            let messages: Vec<&str> = report
                .diagnostics
                .iter()
                .map(|diagnostic| diagnostic.message.as_str())
                .collect();
            assert_eq!(
                messages,
                ["text_too_long", "code_too_long", "annotation_too_long"]
            );
            assert_eq!(report.manifest.total_rows, 1);
            assert_eq!(report.dictionary.lookup("zhengchang", 8).count(), 1);

            // Exactly `MAX_ENTRY_CHARS` is still accepted.
            let boundary_text = "好".repeat(MAX_ENTRY_CHARS);
            let boundary = build_source(
                "boundary.dict.yaml",
                format!("---\nname: boundary\n...\n{boundary_text}\thao\n").as_bytes(),
            )
            .unwrap();
            assert!(boundary.diagnostics.is_empty());
            assert_eq!(boundary.dictionary.lookup("hao", 8).count(), 1);

            // An empty explicit code falls back to inferred pinyin instead of failing the build.
            let inferred = build_source(
                "empty_code.dict.yaml",
                "---\nname: empty_code\n...\n补词\t\t4\n".as_bytes(),
            )
            .unwrap();
            assert_eq!(inferred.error_count, 0);
            assert!(inferred.diagnostics.is_empty());
            assert_eq!(
                inferred
                    .dictionary
                    .lookup("buci", 8)
                    .next()
                    .unwrap()
                    .weight(),
                4
            );

            // Literal codes cannot be inferred, so an empty one skips the row with a warning.
            let literal = build_source(
                "literal_empty.dict.yaml",
                "---\nname: literal_empty\nyivacy_code_kind: literal\ncolumns: [text, code, weight]\n...\n好\t\t10\n"
                    .as_bytes(),
            )
            .unwrap();
            assert_eq!(literal.error_count, 0);
            assert!(literal.diagnostics.iter().any(|diagnostic| {
                diagnostic.severity == DiagnosticSeverity::Warning && diagnostic.message == "code_is_empty"
            }));
        }
    };
}
