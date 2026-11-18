use super::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use yivacy_dict::MemoryDictionary;
use yivacy_host::DiagnosticSeverity;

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

    let bad = dir.0.join("bad.dict.yaml");
    std::fs::write(&bad, "---\nname: bad\n...\n坏码\thuai1\t10\n").unwrap();
    let failed = build_directory(&dir.0).unwrap();
    assert!(failed
        .diagnostics
        .iter()
        .any(|d| d.severity == DiagnosticSeverity::Error));
    assert_eq!(failed.dictionary.candidate_count(), 0);
    assert_eq!(failed.manifest.total_rows, 0);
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
