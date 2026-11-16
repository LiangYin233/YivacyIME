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

    // Any row with Error severity (percentage/negative weight or empty text) drops the dictionary image.
    let bad = dir.0.join("bad.dict.yaml");
    std::fs::write(
        &bad,
        "---\nname: bad\n...\n正常\tzheng chang\t10\n百分\tbai fen\t50%\n坏权\thuai quan\t-5\n",
    )
    .unwrap();
    let failed = build_directory(&dir.0).unwrap();
    assert!(failed
        .diagnostics
        .iter()
        .any(|d| d.severity == DiagnosticSeverity::Error));
    assert_eq!(failed.dictionary.candidate_count(), 0);
    assert_eq!(failed.manifest.total_rows, 0);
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
