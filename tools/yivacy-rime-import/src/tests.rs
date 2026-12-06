use super::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use yivacy_dict::MemoryDictionary;
use yivacy_host::DiagnosticSeverity;

macro_rules! yivacy_tests {
    (user_dictionary) => {
        use super::*;

        #[test]
        fn skips_bad_rows_and_round_trips_readings_weights_and_original_text() {
            let source = concat!(
                "\u{feff}---\r\nname: transfer\r\ncolumns: [text, code, weight]\r\n...\r\n",
                "重\r\n",
                "错误\tbad7\t5\r\n",
                "無效\twu xiao\t-1\r\n",
                "臺灣\ttái wān\t22\r\n",
                "先\txian\t9\r\n",
                "西安\txi an\t10\r\n",
                "補詞\t\t4\r\n",
                "Make\tmake\t1\r\n",
                "Make項目\tmake xiang mu\t2\r\n",
                "# Comment\r\n",
            );
            let mut batch = parse_user_dictionary(source.as_bytes()).unwrap();
            assert_eq!(batch.unsupported, 3);
            assert!(batch
                .entries
                .iter()
                .any(|row| row.text == "Make項目" && row.reading == ["make", "xiang", "mu"]));
            for code in ["zhong", "chong"] {
                assert!(batch
                    .entries
                    .iter()
                    .any(|row| row.text == "重" && row.code == code && row.weight == 1));
            }
            assert!(batch
                .entries
                .iter()
                .any(|row| row.text == "臺灣" && row.code == "taiwan" && row.weight == 22));
            assert!(batch
                .entries
                .iter()
                .any(|row| row.text == "補詞" && row.code == "buci" && row.weight == 4));
            batch.entries.push(UserDictionaryTransferRow {
                text: "坏\t行".into(),
                code: "huaihang".into(),
                reading: vec![],
                weight: 1,
            });
            batch.entries.push(UserDictionaryTransferRow {
                text: "Make".into(),
                code: "make".into(),
                reading: vec![],
                weight: 1,
            });
            let (text, skipped) = render_user_dictionary(batch.entries);
            assert_eq!(skipped, 2);
            assert!(text.contains("先\txian\t9\n西安\txi an\t10\n"));
            let round_trip = parse_user_dictionary(text.as_bytes()).unwrap();
            assert_eq!(round_trip.unsupported, 0);
            assert!(round_trip
                .entries
                .iter()
                .any(|row| row.text == "西安" && row.reading == ["xi", "an"]));
        }

        #[test]
        fn infers_missing_code_after_an_explicit_weight_column() {
            let source = "---\nname: transfer\ncolumns: [text, weight, code]\n...\n補詞\t42\n";
            let batch = parse_user_dictionary(source.as_bytes()).unwrap();
            assert_eq!(batch.unsupported, 0);
            assert!(batch
                .entries
                .iter()
                .any(|row| row.code == "buci" && row.weight == 42));
        }

        #[test]
        fn rejects_invalid_files_and_accepts_an_empty_export() {
            for bad in [
                b"\xff".as_slice(),
                b"---\nname: incomplete\n",
                b"---\ncolumns: [wrong]\n...\n",
            ] {
                assert!(parse_user_dictionary(bad).is_err());
            }
            let (text, skipped) = render_user_dictionary(Vec::new());
            assert_eq!(skipped, 0);
            let batch = parse_user_dictionary(text.as_bytes()).unwrap();
            assert!(batch.entries.is_empty());
            assert_eq!(batch.unsupported, 0);
        }
    };
}

pub(super) use yivacy_tests;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "yivacy-rime-import-{tag}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).expect("temp directory should be created");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn compiles_and_merges_yaml_dicts_and_drops_image_when_any_row_errors() {
    let dir = TempDir::new("compile");
    let a = dir.0.join("a.dict.yaml");
    let b = dir.0.join("b.dict.yaml");
    let build_sub = dir.0.join("build");
    std::fs::create_dir_all(&build_sub).unwrap();

    // Non-.dict.yaml files and subdirectories (like `build/`) must be ignored.
    std::fs::write(dir.0.join("notes.yaml"), "ignored: true\n").unwrap();
    std::fs::write(
        build_sub.join("stale.dict.yaml"),
        "---\nname: ignored\n...\n坏\thuai\t999\n",
    )
    .unwrap();

    // Clean merge across TSV column order and whitespace-delimited formats.
    std::fs::write(
        &a,
        "---\nname: core\ncolumns:\n  - code\n  - text\n  - weight\n...\nni hao\t你好\t50\n",
    )
    .unwrap();
    std::fs::write(&b, "---\nname: extra\n...\n世界 shi jie 80\n拼音 pin yin\n").unwrap();

    let report = build_directory(&dir.0).unwrap();
    assert_eq!(report.manifest.total_rows, 3);
    assert_eq!(report.manifest.files.len(), 2);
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
    assert_eq!(report.dictionary.lookup("huai", 10).count(), 0);

    // Invalid weights emit a Warning and skip the row; Error severity (such as invalid code) drops the image.
    let skip_weight = dir.0.join("skip_weight.dict.yaml");
    std::fs::write(
        &skip_weight,
        "---\nname: skip_weight\n...\n正常\tzheng chang\t10\n百分\tbai fen\t50%\n坏权\thuai quan\t-5\n单位\tdan wei\t10s\n",
    )
    .unwrap();
    let skipped_report = build_directory(&dir.0).unwrap();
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
    let warn_codes = dir.0.join("warn_codes.dict.yaml");
    std::fs::write(
        &warn_codes,
        "---\nname: warn_codes\n...\n\
         5G\t5g\n\
         坏码\thuai1\t10\n\
         C++\tc++\n\
         Type-C接口\tType-C'jiē'kǒu\n\
         正常带数字词\twǔ'G'shǒu'jī\n",
    )
    .unwrap();
    let warned_report = build_directory(&dir.0).unwrap();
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

    let bad = dir.0.join("bad.dict.yaml");
    std::fs::write(&bad, "---\nname: bad\n...\n坏码\t\t10\n").unwrap();
    let failed = build_directory(&dir.0).unwrap();
    assert!(failed
        .diagnostics
        .iter()
        .any(|d| d.severity == DiagnosticSeverity::Error));
    assert_eq!(failed.dictionary.candidate_count(), 0);
    assert_eq!(failed.manifest.total_rows, 0);
}

#[test]
fn imports_mixed_chinese_english_entries_with_expected_syllables_and_case_folding() {
    let dir = TempDir::new("mixed");
    let file = dir.0.join("mixed.dict.yaml");
    std::fs::write(
        &file,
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
         blue\tblue\n",
    )
    .unwrap();

    let report = build_file(&file).unwrap();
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
    let dir = TempDir::new("toned-annotation");
    let file = dir.0.join("toned.dict.yaml");
    std::fs::write(
        &file,
        "---\nname: toned\n...\n\
         鼻塞\tbí sāi\t100\t鼻塞(sè)\n\
         绿色\tlǜ sè\t200\n\
         呣\tm\u{0300}\t4\n\
         嗯\tǹg\t5\n\
         𰻝𰻝面\tbiáng biáng miàn\t45\n\
         挼\truá\t60\n",
    )
    .unwrap();
    let report = build_file(&file).unwrap();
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
    let dir = TempDir::new("digest");
    // Empty source directory compiles into an empty dictionary cleanly.
    let empty_report = build_directory(&dir.0).unwrap();
    assert_eq!(empty_report.dictionary.candidate_count(), 0);

    let dict_file = dir.0.join("solo.dict.yaml");
    std::fs::write(&dict_file, "---\nname: solo\n...\n测试\tce shi\t42\n").unwrap();
    std::fs::write(dir.0.join("readme.txt"), "ignored").unwrap();

    let digest_before = source_digest(&dir.0).unwrap();
    std::fs::write(dir.0.join("readme.txt"), "modified ignored file").unwrap();
    assert_eq!(source_digest(&dir.0).unwrap(), digest_before);

    let report = build_file(&dict_file).unwrap();
    let image = MemoryDictionary::from_bytes(report.dictionary.to_image_bytes().to_vec()).unwrap();
    assert_eq!(image.lookup("ceshi", 10).next().unwrap().text(), "测试");

    // Modifying `.dict.yaml` must change source digest.
    std::fs::write(&dict_file, "---\nname: solo\n...\n测试\tce shi\t43\n").unwrap();
    assert_ne!(source_digest(&dir.0).unwrap(), digest_before);
}

#[test]
fn parses_whitespace_rows_across_column_orders_and_ignores_missing_ellipsis_headers_as_rows() {
    let dir = TempDir::new("columns-and-header");

    let code_text_weight = dir.0.join("ctw.dict.yaml");
    std::fs::write(
        &code_text_weight,
        "---\nname: ctw\ncolumns:\n  - code\n  - text\n  - weight\n...\nni hao 你好 50\npin yin 拼音\n",
    )
    .unwrap();
    let r1 = build_file(&code_text_weight).unwrap();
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

    let code_weight_text = dir.0.join("cwt.dict.yaml");
    std::fs::write(
        &code_weight_text,
        "---\nname: cwt\ncolumns:\n  - code\n  - weight\n  - text\n...\nni hao 75 你好\nshi jie 世界\n",
    )
    .unwrap();
    let r2 = build_file(&code_weight_text).unwrap();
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

    let other_orders = dir.0.join("wct.dict.yaml");
    std::fs::write(
        &other_orders,
        "---\nname: wct\ncolumns:\n  - weight\n  - code\n  - text\n...\n90 bei jing 北京\n",
    )
    .unwrap();
    let r3 = build_file(&other_orders).unwrap();
    assert!(
        r3.diagnostics.is_empty(),
        "unexpected diagnostics: {:?}",
        r3.diagnostics
    );
    let beijing: Vec<_> = r3.dictionary.lookup("beijing", 8).collect();
    assert_eq!(beijing[0].text(), "北京");
    assert_eq!(beijing[0].weight(), 90);

    let twc = dir.0.join("twc.dict.yaml");
    std::fs::write(
        &twc,
        "---\nname: twc\ncolumns:\n  - text\n  - weight\n  - code\n...\n上海 60 shang hai\n",
    )
    .unwrap();
    let r4 = build_file(&twc).unwrap();
    assert!(
        r4.diagnostics.is_empty(),
        "unexpected diagnostics: {:?}",
        r4.diagnostics
    );
    let shanghai: Vec<_> = r4.dictionary.lookup("shanghai", 8).collect();
    assert_eq!(shanghai[0].text(), "上海");
    assert_eq!(shanghai[0].weight(), 60);

    // Header-only YAML without `...` imports 0 rows and emits no diagnostics.
    let header_only = dir.0.join("header_only.dict.yaml");
    std::fs::write(&header_only, "---\nname: empty\n").unwrap();
    let r5 = build_file(&header_only).unwrap();
    assert!(
        r5.diagnostics.is_empty(),
        "unexpected diagnostics: {:?}",
        r5.diagnostics
    );
    assert_eq!(r5.manifest.total_rows, 0);

    // Invalid YAML without `...` reports only `invalid_yaml_header`, never row errors.
    let broken_header = dir.0.join("broken_header.dict.yaml");
    std::fs::write(&broken_header, "---\nname: [unclosed\nversion: \"1.0\"\n").unwrap();
    let r6 = build_file(&broken_header).unwrap();
    assert_eq!(r6.diagnostics.len(), 1);
    assert_eq!(r6.diagnostics[0].message, "invalid_yaml_header");
    assert_eq!(r6.manifest.total_rows, 0);
}

#[test]
fn streaming_builder_warns_on_duplicate_rows_and_retains_max_weight() {
    let dir = TempDir::new("duplicate-max");
    let file = dir.0.join("dup.dict.yaml");
    std::fs::write(
        &file,
        "---\nname: dup\n...\n\
         测试\tce shi\t10\n\
         测试\tce shi\t50\n\
         测试\tce shi\t20\n",
    )
    .unwrap();
    let report = build_file(&file).unwrap();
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
    let dir = TempDir::new("auto-pinyin");

    // Explicit `columns: [text]` and `[text, weight]` (both tab and whitespace delimited).
    let codeless = dir.0.join("codeless.dict.yaml");
    std::fs::write(
        &codeless,
        "---\nname: codeless\ncolumns:\n  - text\n  - weight\n...\n\
         重庆\t90\n\
         银行 80\n\
         绿色\n\
         略\t15\n\
         AD钙奶\t40\n\
         make\n",
    )
    .unwrap();

    let report = build_file(&codeless).unwrap();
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

    // Default header without explicit `columns:` supports omitted code rows,
    // rejects invalid weights with Warning, and drops image if explicit code is empty.
    let mixed_default = dir.0.join("default_mixed.dict.yaml");
    std::fs::write(
        &mixed_default,
        "---\nname: default_mixed\n...\n\
         明确\tming que\t60\n\
         单列词\n\
         双列带权\t70\n\
         空白带权 75\n\
         5G手机\n\
         坏权\t50%\n\
         呣\n",
    )
    .unwrap();
    let mixed_report = build_file(&mixed_default).unwrap();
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
    let strict_columns = dir.0.join("strict.dict.yaml");
    std::fs::write(
        &strict_columns,
        "---\nname: strict\ncolumns:\n  - text\n  - code\n  - weight\n...\n单列\n",
    )
    .unwrap();
    let strict_report = build_file(&strict_columns).unwrap();
    assert!(
        strict_report
            .diagnostics
            .iter()
            .any(|d| d.severity == DiagnosticSeverity::Error
                && d.message == "row_has_too_few_columns")
    );
    assert_eq!(strict_report.dictionary.candidate_count(), 0);

    // `yivacy_code_kind: literal` requires a `code` column.
    let bad_literal = dir.0.join("bad_literal.dict.yaml");
    std::fs::write(
        &bad_literal,
        "---\nname: bad_literal\nyivacy_code_kind: literal\ncolumns:\n  - text\n...\n测试\n",
    )
    .unwrap();
    let bad_literal_report = build_file(&bad_literal).unwrap();
    assert!(bad_literal_report.diagnostics.iter().any(|d| {
        d.severity == DiagnosticSeverity::Error
            && d.message == "yivacy_code_kind_literal_requires_code"
    }));
}

#[test]
fn caps_auto_pinyin_polyphone_expansion_and_converts_traditional_entries_to_simplified() {
    let dir = TempDir::new("t2s-and-polyphone-cap");

    // 5 polyphonic characters (> 16 combinations) collapse to the single primary reading.
    // Traditional entries convert to Simplified, and duplicates merge by max weight.
    let file = dir.0.join("t2s.dict.yaml");
    std::fs::write(
        &file,
        "---\nname: t2s\ncolumns:\n  - text\n  - weight\n...\n\
         重長行樂還\t10\n\
         頭髮\t55\n\
         圖書館\t80\n\
         AD鈣奶\t66\n",
    )
    .unwrap();

    let report = build_file(&file).unwrap();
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

    // Primary-only fallback for the 5-char polyphone keeps total candidates far below combinatorial expansion.
    assert!(report.dictionary.candidate_count() < 10);

    // Explicit-code Traditional and Simplified rows merge after T2s conversion.
    let merged = dir.0.join("merged.dict.yaml");
    std::fs::write(
        &merged,
        "---\nname: merged\n...\n\
         測試\tce shi\t20\t繁體注釋\n\
         测试\tce shi\t90\n",
    )
    .unwrap();
    let merged_report = build_file(&merged).unwrap();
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
