use super::{import_rime_path, DiagnosticSeverity, DictionaryEntry, MemoryDictionary};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use yivacy_types::ErrorCode;

fn temporary_path(label: &str, extension: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    std::env::temp_dir().join(format!(
        "yivacy-dict-{label}-{}-{}.{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed),
        extension
    ))
}

#[test]
fn duplicate_entries_merge_by_max_and_sort_deterministically() {
    let dictionary = MemoryDictionary::new([
        DictionaryEntry::new("词", "ci", 1),
        DictionaryEntry::new("字", "ci", 3),
        DictionaryEntry::new("词", "ci", 5),
    ]);
    assert_eq!(dictionary.lookup("ci", 10)[0].text, "词");
    assert_eq!(dictionary.lookup("ci", 10)[0].weight, 5);
    assert_eq!(dictionary.candidate_count(), 2);
}

#[test]
fn jsonl_fixtures_round_trip_with_strict_row_diagnostics() {
    let dictionary = MemoryDictionary::new([DictionaryEntry::new("输入法\n", "shurufa", 7)]);
    let jsonl = dictionary.to_jsonl();
    let restored = MemoryDictionary::from_jsonl(&jsonl).expect("fixture should be valid");
    assert_eq!(restored, dictionary);
    assert_eq!(
        MemoryDictionary::from_jsonl("{\"code\":\"x\"}")
            .err()
            .map(|e| e.code()),
        Some(ErrorCode::Parse)
    );
}

#[test]
fn rime_import_reports_duplicate_and_invalid_rows_without_text_leaks() {
    let path = temporary_path("diagnostic", "yaml");
    let contents = "---\nname: fixture\ncolumns: [text, code, weight]\n...\n词 ci 3\n词 ci 7\n坏 invalid! 2\n缺少列\n";
    std::fs::write(&path, contents).expect("fixture should write");
    let report = import_rime_path(&path, "pinyin").expect("rime fixture should parse");
    assert_eq!(report.dictionary.lookup("ci", 9)[0].weight, 7);
    assert_eq!(report.manifest.entry_count, 1);
    assert_eq!(report.manifest.warning_count, 1);
    assert_eq!(report.manifest.error_count, 2);
    assert!(report.diagnostics.iter().any(|diagnostic| {
        diagnostic.severity == DiagnosticSeverity::Warning
            && diagnostic.message == "duplicate_merged_max"
    }));
    assert!(report
        .diagnostics
        .iter()
        .all(|diagnostic| !diagnostic.message.contains("invalid!")));
    let _ = std::fs::remove_file(path);
}

#[test]
fn rime_import_joins_spaced_pinyin_and_accepts_tabbed_rows() {
    let path = temporary_path("spaced-pinyin", "yaml");
    let contents = "---\nname: fixture\ncolumns: [text, code, weight]\n...\n阿爸父\ta ba fu\t100\n输入法 shu ru fa\n";
    std::fs::write(&path, contents).expect("fixture should write");
    let report = import_rime_path(&path, "pinyin").expect("rime fixture should parse");
    assert_eq!(report.dictionary.lookup("abafu", 9)[0].text, "阿爸父");
    assert_eq!(report.dictionary.lookup("abafu", 9)[0].weight, 100);
    assert_eq!(report.dictionary.lookup("shurufa", 9)[0].weight, 0);
    assert!(report.diagnostics.is_empty());
    let _ = std::fs::remove_file(path);
}

#[test]
fn rime_import_honors_custom_column_order_and_lowercases_codes() {
    let path = temporary_path("columns", "yaml");
    let contents = "---\nname: fixture\ncolumns: [code, weight, text]\n...\nCI 4 词\n";
    std::fs::write(&path, contents).expect("fixture should write");
    let report = import_rime_path(&path, "pinyin").expect("rime fixture should parse");
    assert_eq!(report.dictionary.lookup("ci", 9)[0].text, "词");
    assert_eq!(report.dictionary.lookup("ci", 9)[0].weight, 4);
    assert!(report.diagnostics.is_empty());
    let _ = std::fs::remove_file(path);
}
