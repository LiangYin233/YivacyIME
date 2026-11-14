use super::{build_directory, build_file, source_digest, DiagnosticSeverity};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use yivacy_dict::MemoryDictionary;
use yivacy_types::ErrorCode;

fn temporary_directory(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let path = std::env::temp_dir().join(format!(
        "yivacy-rime-import-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&path).expect("temporary directory should be created");
    path
}

fn write_source(dir: &Path, name: &str, contents: &str) {
    std::fs::write(dir.join(name), contents).expect("fixture source should write");
}

fn header(columns: &str) -> String {
    format!("---\nname: fixture\ncolumns: {columns}\n...\n")
}

fn messages(report: &super::BuildReport) -> Vec<&str> {
    report
        .diagnostics
        .iter()
        .map(|diagnostic| diagnostic.message.as_str())
        .collect()
}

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

#[test]
fn directory_build_scans_only_top_level_dict_yaml_sorted_by_file_name() {
    let root = temporary_directory("scan");
    write_source(
        &root,
        "b.dict.yaml",
        &format!("{}书 shu 100\n", header("[text, code, weight]")),
    );
    write_source(
        &root,
        "a.dict.yaml",
        &format!("{}词 ci 50\n", header("[text, code, weight]")),
    );
    write_source(&root, "notes.yaml", "columns: [stem, code]\n");
    write_source(&root, "notes.custom.yaml", "patch:\n  - x\n");
    std::fs::create_dir_all(root.join("build")).expect("build directory should be created");
    write_source(
        &root.join("build"),
        "generated.dict.yaml",
        &format!("{}假 jia 1\n", header("[text, code, weight]")),
    );
    std::fs::create_dir_all(root.join("nested")).expect("nested directory should be created");
    write_source(
        &root.join("nested"),
        "nested.dict.yaml",
        &format!("{}假 jia 1\n", header("[text, code, weight]")),
    );

    let report = build_directory(&root).expect("directory build should succeed");
    assert!(report.diagnostics.is_empty(), "{:?}", report.diagnostics);
    assert_eq!(
        report
            .manifest
            .files
            .iter()
            .map(|source| (source.file.as_str(), source.name.as_str(), source.rows))
            .collect::<Vec<_>>(),
        vec![("a.dict.yaml", "fixture", 1), ("b.dict.yaml", "fixture", 1)]
    );
    assert_eq!(report.manifest.total_rows, 2);
    assert_eq!(report.dictionary.candidate_count(), 2);
    assert_eq!(lookup_first(&report.dictionary, "ci", 8).text(), "词");
    assert_eq!(lookup_first(&report.dictionary, "shu", 8).text(), "书");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn build_directory_rejects_missing_and_builds_empty_source_directories() {
    let root = temporary_directory("empty");
    let empty_report = build_directory(&root).expect("empty source directory should build");
    assert!(empty_report.diagnostics.is_empty());
    assert_eq!(empty_report.dictionary.candidate_count(), 0);
    assert_eq!(empty_report.manifest.total_rows, 0);
    assert!(empty_report.manifest.files.is_empty());
    assert_eq!(
        source_digest(&root).expect("empty digest should compute"),
        empty_report.manifest.source_digest
    );

    assert_eq!(
        build_directory(&root.join("missing"))
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::Parse)
    );
    write_source(&root, "only.yaml", "name: not-a-dictionary\n");
    let non_dict_report =
        build_directory(&root).expect("directory without .dict.yaml sources should build empty");
    assert_eq!(non_dict_report.dictionary.candidate_count(), 0);
    assert_eq!(non_dict_report.manifest.total_rows, 0);
    assert!(non_dict_report.manifest.files.is_empty());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn merging_is_deterministic_and_the_digest_tracks_the_source_set() {
    let root = temporary_directory("digest");
    write_source(
        &root,
        "a.dict.yaml",
        &format!("{}词 ci 3\n", header("[text, code, weight]")),
    );
    write_source(
        &root,
        "b.dict.yaml",
        &format!("{}词 ci 7\n", header("[text, code, weight]")),
    );

    let first = build_directory(&root).expect("directory build should succeed");
    let second = build_directory(&root).expect("directory build should succeed");
    assert_eq!(
        first.dictionary.to_image_bytes(),
        second.dictionary.to_image_bytes()
    );
    assert_eq!(first.manifest, second.manifest);
    assert_eq!(first.dictionary.candidate_count(), 1);
    assert_eq!(lookup_first(&first.dictionary, "ci", 8).weight(), 7);
    assert_eq!(messages(&first), vec!["duplicate_merged_max"]);
    assert_eq!(
        first
            .manifest
            .files
            .iter()
            .map(|file| file.file.as_str())
            .collect::<Vec<_>>(),
        vec!["a.dict.yaml", "b.dict.yaml"]
    );

    let digest = source_digest(&root).expect("digest should compute");
    assert_eq!(digest, first.manifest.source_digest);
    assert_eq!(digest.len(), 64);
    assert!(digest
        .chars()
        .all(|ch| ch.is_ascii_hexdigit() && !ch.is_ascii_uppercase()));

    write_source(
        &root,
        "c.dict.yaml",
        &format!("{}书 shu 5\n", header("[text, code, weight]")),
    );
    assert_ne!(source_digest(&root).expect("digest should compute"), digest);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn header_policy_splits_blocking_errors_from_warnings() {
    let root = temporary_directory("policy");
    for (extra, severity, message) in [
        (
            "use_preset_vocabulary: true\n",
            DiagnosticSeverity::Error,
            "use_preset_vocabulary_unsupported",
        ),
        (
            "vocabulary: luna_pinyin\n",
            DiagnosticSeverity::Error,
            "vocabulary_unsupported",
        ),
        (
            "__include: other.yaml\n",
            DiagnosticSeverity::Error,
            "unsupported_metadata___include",
        ),
        (
            "import_tables: [other]\n",
            DiagnosticSeverity::Warning,
            "import_tables_merged",
        ),
        (
            "sort: original\n",
            DiagnosticSeverity::Warning,
            "sort_original_ignored",
        ),
        (
            "encoder:\n  rules: []\n",
            DiagnosticSeverity::Warning,
            "unsupported_metadata_encoder",
        ),
    ] {
        let contents =
            format!("---\nname: fixture\n{extra}columns: [text, code, weight]\n...\n词 ci 3\n");
        write_source(&root, "fixture.dict.yaml", &contents);
        let report = build_directory(&root).expect("header fixtures should build");
        let diagnostic = report
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.message == message)
            .unwrap_or_else(|| panic!("missing diagnostic {message}"));
        assert_eq!(diagnostic.severity, severity, "{message}");
        assert_eq!(diagnostic.line, 1);
        if severity == DiagnosticSeverity::Error {
            assert_eq!(report.dictionary.candidate_count(), 0);
            assert_eq!(report.manifest.total_rows, 0);
            assert!(report.manifest.warnings.is_empty());
        } else {
            assert_eq!(report.dictionary.candidate_count(), 1);
            assert_eq!(
                report.manifest.warnings,
                vec![(*diagnostic).clone()],
                "{message}"
            );
        }
    }

    for (columns, message) in [
        ("[text, stem, code]", "columns_contain_unknown_field"),
        ("[text, code, code]", "columns_contain_duplicate_field"),
        ("[text]", "columns_require_text_and_code"),
    ] {
        let contents = format!("---\nname: fixture\ncolumns: {columns}\n...\n词 ci 3\n");
        write_source(&root, "fixture.dict.yaml", &contents);
        let report = build_directory(&root).expect("columns fixtures should build");
        assert_eq!(messages(&report), vec![message], "{columns}");
        assert_eq!(report.dictionary.candidate_count(), 0);
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn row_problems_are_errors_that_invalidate_the_whole_dictionary() {
    let root = temporary_directory("rows");
    let long_text = "😀".repeat(257);
    let contents = format!(
        "{}书 shu 100\n缺码\n书 shu 99%\n书 shu -3\n书 shu1 4\n{long_text} shu 5\n",
        header("[text, code, weight]")
    );
    write_source(&root, "fixture.dict.yaml", &contents);

    let report = build_directory(&root).expect("row fixtures should build");
    assert_eq!(
        messages(&report),
        vec![
            "row_has_too_few_columns",
            "weight_is_invalid",
            "weight_is_invalid",
            "code_is_invalid_for_full_pinyin",
            "text_is_empty_or_too_long",
        ]
    );
    assert!(report
        .diagnostics
        .iter()
        .all(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error));
    assert_eq!(report.dictionary.candidate_count(), 0);
    assert_eq!(report.manifest.total_rows, 0);
    assert_eq!(report.manifest.files[0].rows, 1);

    write_source(
        &root,
        "fixture.dict.yaml",
        "---\ncolumns: [code, text, weight]\n...\nci\t\t6\n",
    );
    let report = build_directory(&root).expect("empty text should produce diagnostics");
    assert_eq!(messages(&report), vec!["text_is_empty_or_too_long"]);
    assert_eq!(report.dictionary.candidate_count(), 0);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn duplicate_rows_merge_the_maximum_weight_and_warn_without_leaking_text() {
    let root = temporary_directory("duplicate");
    write_source(
        &root,
        "fixture.dict.yaml",
        &format!(
            "{}词 ci 3\n词 ci 7\n坏 invalid! 2\n",
            header("[text, code, weight]")
        ),
    );

    let report = build_directory(&root).expect("fixture should build");
    assert_eq!(report.dictionary.candidate_count(), 0);
    assert_eq!(
        messages(&report),
        vec!["duplicate_merged_max", "code_is_invalid_for_full_pinyin"]
    );

    write_source(
        &root,
        "fixture.dict.yaml",
        &format!("{}词 ci 3\n词 ci 7\n", header("[text, code, weight]")),
    );
    let report = build_directory(&root).expect("fixture should build");
    assert_eq!(lookup_first(&report.dictionary, "ci", 9).weight(), 7);
    assert_eq!(report.dictionary.candidate_count(), 1);
    assert_eq!(report.manifest.files[0].rows, 2);
    assert_eq!(report.manifest.total_rows, 1);
    assert_eq!(messages(&report), vec!["duplicate_merged_max"]);
    assert_eq!(report.diagnostics[0].severity, DiagnosticSeverity::Warning);
    assert!(
        report
            .diagnostics
            .iter()
            .all(|diagnostic| !diagnostic.message.contains("词")
                && !diagnostic.message.contains("ci"))
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn spaced_pinyin_tabs_and_custom_column_order_are_supported() {
    let root = temporary_directory("rows-format");
    write_source(
        &root,
        "fixture.dict.yaml",
        &format!(
            "{}阿爸父\ta ba fu\t100\n输入法 shu ru fa\n",
            header("[text, code, weight]")
        ),
    );
    let report = build_directory(&root).expect("fixture should build");
    assert_eq!(
        lookup_first(&report.dictionary, "abafu", 9).text(),
        "阿爸父"
    );
    assert_eq!(lookup_first(&report.dictionary, "abafu", 9).weight(), 100);
    assert_eq!(lookup_first(&report.dictionary, "shurufa", 9).weight(), 0);
    assert!(report.diagnostics.is_empty());

    write_source(
        &root,
        "fixture.dict.yaml",
        "---\nname: fixture\ncolumns: [code, weight, text]\n...\nCI 4 词\n",
    );
    let report = build_directory(&root).expect("fixture should build");
    assert_eq!(lookup_first(&report.dictionary, "ci", 9).text(), "词");
    assert_eq!(lookup_first(&report.dictionary, "ci", 9).weight(), 4);
    assert!(report.diagnostics.is_empty());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn pronunciations_keep_their_explicit_boundaries() {
    let root = temporary_directory("readings");
    write_source(
        &root,
        "fixture.dict.yaml",
        &format!(
            "{}西安\txi an\t3\n西安\txi an\t7\n西安\txian\t6\n先\txian\t5\n远上寒山石径斜\tyshssjx\t9\n",
            header("[text, code, weight]")
        ),
    );
    let report = build_directory(&root).expect("fixture should build");
    assert_eq!(report.dictionary.candidate_count(), 4);
    assert_eq!(messages(&report), vec!["duplicate_merged_max"]);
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
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn literal_code_kind_keeps_syllable_looking_codes_out_of_pinyin_lookup() {
    let root = temporary_directory("literal");
    write_source(
        &root,
        "poem.dict.yaml",
        "---\nname: poem\nyivacy_code_kind: literal\ncolumns: [text, code, weight]\n...\n蛙声两岸 wa 9\n",
    );
    let report = build_directory(&root).expect("literal fixture should build");
    assert!(report.diagnostics.is_empty());
    assert_eq!(report.manifest.files[0].name, "poem");
    let entry = lookup_first(&report.dictionary, "wa", 1);
    assert!(entry.syllables().next().is_none());
    assert!(!entry.reading_is_authoritative());
    assert!(report
        .dictionary
        .codes_matching_pinyin_graph(
            &yivacy_pinyin::PinyinGraph::new("wa", 0),
            0,
            64,
            16,
            None,
            None
        )
        .expect("un-cancelled graph query succeeds")
        .0
        .is_empty());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn manifest_names_default_to_the_file_stem_and_skip_other_yaml() {
    let root = temporary_directory("manifest");
    write_source(
        &root,
        "user-words.dict.yaml",
        "---\ncolumns: [text, code, weight]\n...\n词 ci 3\n书 shu 4\n",
    );
    let report = build_directory(&root).expect("fixture should build");
    assert_eq!(
        report
            .manifest
            .files
            .iter()
            .map(|source| (source.file.as_str(), source.name.as_str(), source.rows))
            .collect::<Vec<_>>(),
        vec![("user-words.dict.yaml", "user-words", 2)]
    );
    assert!(report.manifest.warnings.is_empty());
    assert_eq!(report.dictionary.candidate_count(), 2);

    write_source(
        &root,
        "user-words.dict.yaml",
        "---\nname: custom\ncolumns: [text, code, weight]\n...\n词 ci 3\n",
    );
    let report = build_directory(&root).expect("fixture should build");
    assert_eq!(report.manifest.files[0].name, "custom");
    assert_eq!(lookup_first(&report.dictionary, "ci", 8).weight(), 3);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn build_file_matches_the_directory_build_for_one_source() {
    let root = temporary_directory("single");
    let contents = format!("{}词 ci 3\n", header("[text, code, weight]"));
    write_source(&root, "fixture.dict.yaml", &contents);
    let file_report =
        build_file(&root.join("fixture.dict.yaml")).expect("file build should succeed");
    let dir_report = build_directory(&root).expect("directory build should succeed");
    assert_eq!(
        file_report.dictionary.to_image_bytes(),
        dir_report.dictionary.to_image_bytes()
    );
    assert_eq!(file_report.manifest, dir_report.manifest);
    assert_eq!(
        build_file(&root.join("missing.dict.yaml"))
            .err()
            .map(|error| error.code()),
        Some(ErrorCode::Io)
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn text_length_uses_unicode_characters() {
    let root = temporary_directory("text-length");
    let contents = format!(
        "{}k{} ci 1\n{} ci 1\n",
        header("[text, code, weight]"),
        "😀".repeat(255),
        "😀".repeat(257)
    );
    write_source(&root, "fixture.dict.yaml", &contents);
    let report = build_directory(&root).expect("oversized rows should produce diagnostics");
    assert_eq!(report.dictionary.candidate_count(), 0);
    assert_eq!(messages(&report), vec!["text_is_empty_or_too_long"]);
    assert_eq!(report.diagnostics[0].severity, DiagnosticSeverity::Error);

    write_source(
        &root,
        "fixture.dict.yaml",
        &format!(
            "{}{} ci 1\n",
            header("[text, code, weight]"),
            "😀".repeat(256)
        ),
    );
    let report = build_directory(&root).expect("boundary rows should build");
    assert!(report.diagnostics.is_empty());
    assert_eq!(report.dictionary.candidate_count(), 1);
    let _ = std::fs::remove_dir_all(root);
}
