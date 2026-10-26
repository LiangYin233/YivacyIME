use super::{
    decode_jsonl_entries, dictionary_from_jsonl, dictionary_to_jsonl, import_rime_path,
    DiagnosticSeverity,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use yivacy_dict::MemoryDictionary;

fn lookup_first<'a>(
    dictionary: &'a MemoryDictionary,
    code: &str,
    limit: usize,
) -> yivacy_dict::DictionaryEntryView<'a> {
    dictionary
        .lookup(code, limit)
        .next()
        .expect("fixture lookup should return a row")
}

fn temporary_path(label: &str, extension: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    std::env::temp_dir().join(format!(
        "yivacy-rime-import-{label}-{}-{}.{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed),
        extension
    ))
}

#[test]
fn rime_import_reports_duplicate_and_invalid_rows_without_text_leaks() {
    let path = temporary_path("diagnostic", "yaml");
    let contents = "---\nname: fixture\ncolumns: [text, code, weight]\n...\n词 ci 3\n词 ci 7\n坏 invalid! 2\n缺少列\n";
    std::fs::write(&path, contents).expect("fixture should write");
    let mut report = import_rime_path(&path).expect("rime fixture should parse");
    assert_eq!(lookup_first(&report.dictionary, "ci", 9).weight(), 7);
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
    report
        .diagnostics
        .retain(|diagnostic| diagnostic.severity == DiagnosticSeverity::Warning);
    assert!(!report.has_errors(false));
    assert!(report.has_errors(true));
    let _ = std::fs::remove_file(path);
}

#[test]
fn rime_import_joins_spaced_pinyin_and_accepts_tabbed_rows() {
    let path = temporary_path("spaced-pinyin", "yaml");
    let contents = "---\nname: fixture\ncolumns: [text, code, weight]\n...\n阿爸父\ta ba fu\t100\n输入法 shu ru fa\n";
    std::fs::write(&path, contents).expect("fixture should write");
    let report = import_rime_path(&path).expect("rime fixture should parse");
    assert_eq!(
        lookup_first(&report.dictionary, "abafu", 9).text(),
        "阿爸父"
    );
    assert_eq!(lookup_first(&report.dictionary, "abafu", 9).weight(), 100);
    assert_eq!(lookup_first(&report.dictionary, "shurufa", 9).weight(), 0);
    assert!(report.diagnostics.is_empty());
    let _ = std::fs::remove_file(path);
}

#[test]
fn rime_import_preserves_pronunciation_boundaries_and_custom_codes() {
    let path = temporary_path("readings", "yaml");
    let contents = "---\nname: fixture\ncolumns: [text, code, weight]\n...\n西安\txi an\t3\n西安\txi an\t7\n西安\txian\t6\n先\txian\t5\n远上寒山石径斜\tyshssjx\t9\n";
    std::fs::write(&path, contents).expect("fixture should write");
    let report = import_rime_path(&path).expect("rime fixture should parse");
    assert_eq!(report.dictionary.candidate_count(), 4);
    assert_eq!(report.manifest.warning_count, 1);
    assert_eq!(report.dictionary.lookup("xian", 8).count(), 3);
    assert_eq!(
        report
            .dictionary
            .lookup_edge("xian", Some(&["xi".to_owned(), "an".to_owned()]), 8)
            .map(|entry| (
                entry.text(),
                entry.weight(),
                entry.reading_is_authoritative()
            ))
            .collect::<Vec<_>>(),
        vec![("西安", 7, true)]
    );
    assert_eq!(
        report
            .dictionary
            .lookup_edge("xian", Some(&["xian".to_owned()]), 8)
            .map(|entry| entry.text())
            .collect::<Vec<_>>(),
        vec!["西安", "先"]
    );
    let custom = lookup_first(&report.dictionary, "yshssjx", 1);
    assert!(!custom.reading_is_authoritative());
    assert_eq!(custom.code(), "yshssjx");
    let _ = std::fs::remove_file(path);
}

#[test]
fn literal_source_marker_keeps_valid_syllable_looking_codes_out_of_pinyin_lookup() {
    let path = temporary_path("literal", "yaml");
    let contents = "---\nname: poem\nyivacy_code_kind: literal\ncolumns: [text, code, weight]\n...\n蛙声两岸 wa 9\n";
    std::fs::write(&path, contents).expect("fixture should write");
    let report = import_rime_path(&path).expect("literal fixture should parse");
    let entry = lookup_first(&report.dictionary, "wa", 1);
    assert!(entry.syllables().next().is_none());
    assert!(!entry.reading_is_authoritative());
    assert!(report
        .dictionary
        .codes_matching_pinyin_graph(&yivacy_pinyin::PinyinGraph::new("wa", 0), 0, 64, 16)
        .is_empty());

    let round_trip = dictionary_from_jsonl(&dictionary_to_jsonl(&report.dictionary))
        .expect("literal sentinel should round-trip");
    assert_eq!(lookup_first(&round_trip, "wa", 1).syllables().count(), 0);
    let _ = std::fs::remove_file(path);
}

#[test]
fn rime_import_honors_custom_column_order_and_lowercases_codes() {
    let path = temporary_path("columns", "yaml");
    let contents = "---\nname: fixture\ncolumns: [code, weight, text]\n...\nCI 4 词\n";
    std::fs::write(&path, contents).expect("fixture should write");
    let report = import_rime_path(&path).expect("rime fixture should parse");
    assert_eq!(lookup_first(&report.dictionary, "ci", 9).text(), "词");
    assert_eq!(lookup_first(&report.dictionary, "ci", 9).weight(), 4);
    assert!(report.diagnostics.is_empty());
    for (columns, diagnostic) in [
        ("[text, code, 1, weight]", "columns_must_be_strings"),
        ("text", "columns_must_be_sequence"),
        ("[text, code, code]", "columns_contain_duplicate_field"),
    ] {
        let contents = format!("---\nname: fixture\ncolumns: {columns}\n...\n词\tci\t7\t100\n");
        std::fs::write(&path, contents).expect("invalid column fixture should write");
        let report = import_rime_path(&path).expect("header should produce diagnostics");
        assert_eq!(report.manifest.entry_count, 0);
        assert!(report.has_errors(false));
        assert!(report
            .diagnostics
            .iter()
            .any(|item| item.message == diagnostic));
    }
    let _ = std::fs::remove_file(path);
}

#[test]
fn jsonl_fixtures_round_trip_with_strict_row_diagnostics() {
    let entry = yivacy_dict::DictionaryEntry::from_syllables("输入法\n", ["shu", "ru", "fa"], 7);
    let dictionary = MemoryDictionary::new([entry.clone()]);
    let jsonl = dictionary_to_jsonl(&dictionary);
    assert_eq!(
        decode_jsonl_entries(&jsonl).expect("entry decoder should be valid"),
        vec![entry]
    );
    let restored = dictionary_from_jsonl(&jsonl).expect("fixture should be valid");
    assert_eq!(restored, dictionary);
    assert_eq!(
        dictionary_from_jsonl("{\"code\":\"x\"}")
            .err()
            .map(|error| error.code()),
        Some(yivacy_types::ErrorCode::Parse)
    );
    let inferred = decode_jsonl_entries("{\"text\":\"输入法\",\"code\":\"shurufa\",\"weight\":7}")
        .expect("legacy row should infer syllable boundaries");
    assert_eq!(
        inferred,
        vec![yivacy_dict::DictionaryEntry::from_syllables(
            "输入法",
            ["shu", "ru", "fa"],
            7
        )]
    );
}

#[test]
fn jsonl_text_length_uses_utf16_commit_units() {
    let row = |text: &str| {
        format!(
            "{{\"text\":{},\"code\":\"ci\",\"weight\":1}}",
            serde_json::to_string(text).unwrap()
        )
    };
    for length in [1023, 1024] {
        assert!(decode_jsonl_entries(&row(&"a".repeat(length))).is_ok());
    }
    for text in [
        "a".repeat(1025),
        "a".repeat(1100),
        "a".repeat(70_000),
        "😀".repeat(513),
    ] {
        assert_eq!(
            decode_jsonl_entries(&row(&text))
                .err()
                .map(|error| error.code()),
            Some(yivacy_types::ErrorCode::Parse)
        );
    }
    assert!(decode_jsonl_entries(&row(&"😀".repeat(512))).is_ok());
}

#[test]
fn rime_text_length_uses_utf16_units_and_reports_oversized_rows() {
    let path = temporary_path("text-length", "yaml");
    let rows = [
        "a".repeat(1023),
        "a".repeat(1024),
        "a".repeat(1025),
        "a".repeat(1100),
        "a".repeat(70_000),
        "😀".repeat(512),
        "😀".repeat(513),
    ]
    .into_iter()
    .map(|text| format!("{text} ci 1"))
    .collect::<Vec<_>>()
    .join("\n");
    let contents = format!("---\nname: fixture\ncolumns: [text, code, weight]\n...\n{rows}\n");
    std::fs::write(&path, contents).expect("length fixture should write");

    let report = import_rime_path(&path).expect("oversized rows should produce diagnostics");
    assert_eq!(report.dictionary.lookup("ci", usize::MAX).count(), 3);
    assert_eq!(report.manifest.entry_count, 3);
    assert_eq!(report.manifest.error_count, 4);
    assert_eq!(
        report
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.message == "text_is_empty_or_too_long")
            .count(),
        4
    );
    let _ = std::fs::remove_file(path);
}

#[test]
fn authoritative_readings_round_trip_without_collapsing_flat_code_collisions() {
    let dictionary = MemoryDictionary::new([
        yivacy_dict::DictionaryEntry::from_syllables("先", ["xian"], 10),
        yivacy_dict::DictionaryEntry::from_syllables("西安", ["xi", "an"], 7),
    ]);
    assert_eq!(dictionary.candidate_count(), 2);
    let jsonl = dictionary_to_jsonl(&dictionary);
    assert!(jsonl.contains("\"syllables\":[\"xian\"]"));
    assert!(jsonl.contains("\"syllables\":[\"xi\",\"an\"]"));
    let restored = dictionary_from_jsonl(&jsonl).expect("authoritative readings decode");
    assert_eq!(restored, dictionary);
    assert_eq!(restored.lookup("xian", 8).len(), 2);
}

#[test]
fn jsonl_rows_reject_mismatched_authoritative_boundaries() {
    assert!(decode_jsonl_entries(
        r#"{"text":"先","code":"xi'an","weight":1,"syllables":["xian"]}"#
    )
    .is_err());
}
