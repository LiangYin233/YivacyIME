//! Deterministic in-memory dictionary values used by fixtures and the future pack loader.

use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use yivacy_profile::InputProfile;
use yivacy_types::{ErrorCode, YivacyError};

/// Severity of one build-time import diagnostic.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum DiagnosticSeverity {
    Warning,
    Error,
}

/// A source-location diagnostic. Text values are intentionally omitted.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ImportDiagnostic {
    pub file: String,
    pub line: u32,
    pub severity: DiagnosticSeverity,
    pub message: String,
}

/// Stable manifest emitted beside a Rime-derived pack.
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RimeManifest {
    pub format_version: u16,
    pub profile_id: String,
    pub importer_version: String,
    pub source_files: Vec<ManifestSource>,
    pub normalization_rules: String,
    pub dedupe_policy: String,
    pub entry_count: usize,
    pub warning_count: usize,
    pub error_count: usize,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct ManifestSource {
    pub path: String,
    pub size: u64,
    pub sha256: String,
}

/// Result of importing one or more Rime dictionary files.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RimeImportReport {
    pub dictionary: MemoryDictionary,
    pub diagnostics: Vec<ImportDiagnostic>,
    pub manifest: RimeManifest,
}

impl RimeImportReport {
    pub fn has_errors(&self, strict: bool) -> bool {
        strict
            && self
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity != DiagnosticSeverity::Warning)
            || self
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error)
    }

    /// Returns the SHA-256 of the stable manifest JSON representation.
    /// The bytes are also the exact sidecar contents written by the CLI.
    pub fn manifest_bytes(&self) -> Result<Vec<u8>, YivacyError> {
        serde_json::to_vec_pretty(&self.manifest).map_err(|_| YivacyError::new(ErrorCode::Internal))
    }

    /// Returns the manifest hash embedded into a compiled pack header.
    pub fn manifest_hash(&self) -> Result<[u8; 32], YivacyError> {
        let bytes = self.manifest_bytes()?;
        use sha2::{Digest, Sha256};
        Ok(Sha256::digest(bytes).into())
    }
}

/// A build-time dictionary row accepted by the current exact-lookup engine.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DictionaryEntry {
    /// Candidate surface form.
    pub text: String,
    /// Full input code mapped to this surface form.
    pub code: String,
    /// Non-negative, source-independent ranking weight.
    pub weight: i32,
}

impl DictionaryEntry {
    /// Creates one candidate row.
    pub fn new(text: impl Into<String>, code: impl Into<String>, weight: i32) -> Self {
        Self {
            text: text.into(),
            code: code.into(),
            weight,
        }
    }
}

/// Immutable, deterministic mapping of exact codes to candidate rows.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct MemoryDictionary {
    entries: BTreeMap<String, Vec<DictionaryEntry>>,
    abbreviations: BTreeMap<String, Vec<String>>,
    candidate_count: usize,
}

impl MemoryDictionary {
    /// Builds a memory dictionary and merges duplicate `(code, text)` rows by maximum weight.
    pub fn new(entries: impl IntoIterator<Item = DictionaryEntry>) -> Self {
        let mut grouped: BTreeMap<String, BTreeMap<String, i32>> = BTreeMap::new();
        for entry in entries {
            if entry.text.is_empty() || entry.code.is_empty() {
                continue;
            }
            grouped
                .entry(entry.code)
                .or_default()
                .entry(entry.text)
                .and_modify(|weight| *weight = (*weight).max(entry.weight))
                .or_insert(entry.weight.max(0));
        }

        let entries: BTreeMap<String, Vec<DictionaryEntry>> = grouped
            .into_iter()
            .map(|(code, candidates)| {
                let mut values: Vec<_> = candidates
                    .into_iter()
                    .map(|(text, weight)| DictionaryEntry::new(text, code.clone(), weight))
                    .collect();
                values.sort_by(|left, right| {
                    right
                        .weight
                        .cmp(&left.weight)
                        .then_with(|| left.text.cmp(&right.text))
                });
                (code, values)
            })
            .collect();
        let candidate_count = entries.values().map(Vec::len).sum();
        let mut abbreviations: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let profile = InputProfile::pinyin();
        for code in entries.keys() {
            for form in profile.abbreviation_forms(code) {
                if form.len() <= 4 {
                    abbreviations.entry(form).or_default().push(code.clone());
                }
            }
        }
        for codes in abbreviations.values_mut() {
            codes.sort();
            codes.dedup();
        }
        Self {
            entries,
            abbreviations,
            candidate_count,
        }
    }

    /// Returns the exact candidates for one normalized code.
    pub fn lookup(&self, code: &str, limit: usize) -> &[DictionaryEntry] {
        self.entries
            .get(code)
            .map_or(&[], |entries| &entries[..entries.len().min(limit)])
    }

    /// Returns the total number of distinct `(code, text)` dictionary rows.
    pub fn candidate_count(&self) -> usize {
        self.candidate_count
    }

    /// Returns all entries in deterministic code/text order for controlled merging.
    pub fn entries(&self) -> impl Iterator<Item = &DictionaryEntry> {
        self.entries.values().flat_map(|entries| entries.iter())
    }

    /// Returns complete dictionary codes indexed by an exact abbreviation form.
    pub fn codes_for_abbreviation<'a>(
        &'a self,
        abbreviation: &str,
    ) -> impl Iterator<Item = &'a str> {
        self.abbreviations
            .get(abbreviation)
            .into_iter()
            .flatten()
            .map(String::as_str)
    }

    /// Returns all normalized codes in deterministic byte order for model
    /// construction. The returned strings borrow the immutable dictionary.
    pub fn codes(&self) -> impl Iterator<Item = &str> {
        self.entries.keys().map(String::as_str)
    }

    /// Returns codes that begin with `prefix` in deterministic order.
    pub fn codes_with_prefix<'a>(&'a self, prefix: &str) -> impl Iterator<Item = &'a str> {
        let prefix = prefix.to_owned();
        self.entries
            .range(prefix.clone()..)
            .take_while(move |(code, _)| code.starts_with(&prefix))
            .map(|(code, _)| code.as_str())
    }

    /// Encodes the minimal deterministic fixture format, one JSON object per line.
    pub fn to_jsonl(&self) -> String {
        let mut output = String::new();
        for entries in self.entries.values() {
            for entry in entries {
                let text = serde_json::to_string(&entry.text).expect("a Rust string is valid JSON");
                let code = serde_json::to_string(&entry.code).expect("a Rust string is valid JSON");
                output.push_str(&format!(
                    "{{\"text\":{text},\"code\":{code},\"weight\":{}}}\n",
                    entry.weight
                ));
            }
        }
        output
    }

    /// Decodes the minimal JSONL fixture format without silently accepting malformed rows.
    pub fn from_jsonl(contents: &str) -> Result<Self, YivacyError> {
        let mut entries = Vec::new();
        for line in contents.lines().filter(|line| !line.trim().is_empty()) {
            let value: serde_json::Value =
                serde_json::from_str(line).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
            let text = value
                .get("text")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| YivacyError::new(ErrorCode::Parse))?;
            let code = value
                .get("code")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| YivacyError::new(ErrorCode::Parse))?;
            let weight = value
                .get("weight")
                .and_then(serde_json::Value::as_i64)
                .filter(|weight| (0..=i64::from(i32::MAX)).contains(weight))
                .ok_or_else(|| YivacyError::new(ErrorCode::Parse))? as i32;
            entries.push(DictionaryEntry::new(text, code, weight));
        }
        Ok(Self::new(entries))
    }
}

/// Imports the supported, line-oriented subset of Rime `*.dict.yaml` files.
///
/// Rime stores a YAML metadata document followed by a `...` marker and a
/// whitespace-delimited table. The metadata is parsed as YAML; rows retain
/// their source line boundaries so diagnostics can identify the offending row.
pub fn import_rime_path(path: &Path, profile_id: &str) -> Result<RimeImportReport, YivacyError> {
    let profile = InputProfile::builtin(profile_id)?;
    let files = discover_rime_files(path)?;
    if files.is_empty() {
        return Err(YivacyError::new(ErrorCode::Parse));
    }
    let mut all_entries = Vec::new();
    let mut diagnostics = Vec::new();
    let mut sources = Vec::new();
    let mut seen = BTreeSet::new();
    for file in files {
        let bytes = std::fs::read(&file).map_err(|_| YivacyError::new(ErrorCode::Io))?;
        let contents =
            String::from_utf8(bytes.clone()).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
        sources.push(ManifestSource {
            path: file
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("dictionary.yaml")
                .to_owned(),
            size: bytes.len() as u64,
            sha256: sha256_hex(&bytes),
        });
        parse_rime_file(
            &file,
            &contents,
            &profile,
            &mut all_entries,
            &mut diagnostics,
            &mut seen,
        );
    }
    let dictionary = MemoryDictionary::new(all_entries);
    let warning_count = diagnostics
        .iter()
        .filter(|item| item.severity == DiagnosticSeverity::Warning)
        .count();
    let error_count = diagnostics
        .iter()
        .filter(|item| item.severity == DiagnosticSeverity::Error)
        .count();
    Ok(RimeImportReport {
        manifest: RimeManifest {
            format_version: 1,
            profile_id: profile.id,
            importer_version: env!("CARGO_PKG_VERSION").to_owned(),
            source_files: sources,
            normalization_rules: "trim_fields;nfc_not_applied;lowercase_code".to_owned(),
            dedupe_policy: "max".to_owned(),
            entry_count: dictionary.candidate_count(),
            warning_count,
            error_count,
        },
        dictionary,
        diagnostics,
    })
}

fn discover_rime_files(path: &Path) -> Result<Vec<PathBuf>, YivacyError> {
    let mut files = Vec::new();
    if path.is_file() {
        files.push(path.to_path_buf());
    } else if path.is_dir() {
        let entries = std::fs::read_dir(path).map_err(|_| YivacyError::new(ErrorCode::Io))?;
        for entry in entries {
            let entry = entry.map_err(|_| YivacyError::new(ErrorCode::Io))?;
            let candidate = entry.path();
            if candidate.is_file()
                && candidate
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| matches!(extension, "yaml" | "yml"))
            {
                files.push(candidate);
            }
        }
    } else {
        return Err(YivacyError::new(ErrorCode::Io));
    }
    files.sort();
    Ok(files)
}

fn parse_rime_file(
    path: &Path,
    contents: &str,
    profile: &InputProfile,
    entries: &mut Vec<DictionaryEntry>,
    diagnostics: &mut Vec<ImportDiagnostic>,
    seen: &mut BTreeSet<(String, String)>,
) {
    let file = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("dictionary.yaml")
        .to_owned();
    let marker = contents.lines().position(|line| line.trim() == "...");
    let lines: Vec<&str> = contents.lines().collect();
    let (header, row_start, rows) = marker
        .map(|index| {
            (
                lines[..=index].join("\n"),
                index + 2,
                lines[index + 1..].to_vec(),
            )
        })
        .unwrap_or_else(|| (contents.to_owned(), 1, lines.clone()));
    let columns = match serde_yaml::from_str::<serde_yaml::Value>(&header) {
        Ok(value) => parse_rime_header(&value, &file, diagnostics),
        Err(_) => {
            diagnostics.push(ImportDiagnostic {
                file: file.clone(),
                line: 1,
                severity: DiagnosticSeverity::Error,
                message: "invalid_yaml_header".to_owned(),
            });
            Some(vec![
                "text".to_owned(),
                "code".to_owned(),
                "weight".to_owned(),
            ])
        }
    };
    let Some(columns) = columns else { return };
    let text_index = columns.iter().position(|column| column == "text");
    let code_index = columns.iter().position(|column| column == "code");
    let weight_index = columns.iter().position(|column| column == "weight");
    if text_index.is_none() || code_index.is_none() {
        diagnostics.push(ImportDiagnostic {
            file,
            line: 1,
            severity: DiagnosticSeverity::Error,
            message: "columns_require_text_and_code".to_owned(),
        });
        return;
    }
    for (offset, line) in rows.into_iter().enumerate() {
        let line_number = row_start + offset;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let fields = parse_rime_row(trimmed, &columns);
        let required_fields = columns.len();
        if fields.len() < required_fields {
            diagnostics.push(ImportDiagnostic {
                file: file.clone(),
                line: line_number as u32,
                severity: DiagnosticSeverity::Error,
                message: "row_has_too_few_columns".to_owned(),
            });
            continue;
        }
        let text = fields[text_index.unwrap()].trim();
        let raw_code = fields[code_index.unwrap()].trim();
        let code: String = raw_code
            .chars()
            .filter(|ch| !ch.is_whitespace())
            .map(|ch| profile.normalize_code_char(ch))
            .collect();
        if text.is_empty() || text.chars().count() > 256 {
            diagnostics.push(ImportDiagnostic {
                file: file.clone(),
                line: line_number as u32,
                severity: DiagnosticSeverity::Error,
                message: "text_is_empty_or_too_long".to_owned(),
            });
            continue;
        }
        if code.is_empty()
            || code.chars().count() > usize::from(profile.max_code_length)
            || code.chars().any(|ch| !profile.contains_code_char(ch))
        {
            diagnostics.push(ImportDiagnostic {
                file: file.clone(),
                line: line_number as u32,
                severity: DiagnosticSeverity::Error,
                message: "code_is_invalid_for_profile".to_owned(),
            });
            continue;
        }
        let weight = match weight_index.and_then(|index| fields.get(index).map(String::as_str)) {
            Some(value) if value.trim().is_empty() => 0,
            Some(value) => match parse_weight(value) {
                Some(weight) => weight,
                None => {
                    diagnostics.push(ImportDiagnostic {
                        file: file.clone(),
                        line: line_number as u32,
                        severity: DiagnosticSeverity::Error,
                        message: "weight_is_invalid".to_owned(),
                    });
                    continue;
                }
            },
            None => 0,
        };
        let key = (code.clone(), text.to_owned());
        if !seen.insert(key) {
            diagnostics.push(ImportDiagnostic {
                file: file.clone(),
                line: line_number as u32,
                severity: DiagnosticSeverity::Warning,
                message: "duplicate_merged_max".to_owned(),
            });
        }
        entries.push(DictionaryEntry::new(text, code, weight));
    }
}

fn parse_rime_header(
    value: &serde_yaml::Value,
    file: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Option<Vec<String>> {
    let Some(mapping) = value.as_mapping() else {
        diagnostics.push(ImportDiagnostic {
            file: file.to_owned(),
            line: 1,
            severity: DiagnosticSeverity::Error,
            message: "yaml_header_must_be_mapping".to_owned(),
        });
        return None;
    };
    let allowed = [
        "name",
        "version",
        "sort",
        "columns",
        "use_preset_vocabulary",
    ];
    for key in mapping.keys().filter_map(serde_yaml::Value::as_str) {
        if !allowed.contains(&key) {
            let severity = if matches!(
                key,
                "__include" | "patch" | "schema" | "speller" | "translator"
            ) {
                DiagnosticSeverity::Error
            } else {
                DiagnosticSeverity::Warning
            };
            diagnostics.push(ImportDiagnostic {
                file: file.to_owned(),
                line: 1,
                severity,
                message: format!("unsupported_metadata_{key}"),
            });
        }
    }
    let columns = mapping
        .get(serde_yaml::Value::String("columns".to_owned()))
        .and_then(serde_yaml::Value::as_sequence)
        .map(|values| {
            values
                .iter()
                .filter_map(serde_yaml::Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|| vec!["text".to_owned(), "code".to_owned(), "weight".to_owned()]);
    if columns.is_empty()
        || columns
            .iter()
            .any(|column| !matches!(column.as_str(), "text" | "code" | "weight"))
    {
        diagnostics.push(ImportDiagnostic {
            file: file.to_owned(),
            line: 1,
            severity: DiagnosticSeverity::Error,
            message: "columns_contain_unknown_field".to_owned(),
        });
        return None;
    }
    Some(columns)
}

fn parse_rime_row(line: &str, columns: &[String]) -> Vec<String> {
    if line.contains('\t') {
        let mut fields: Vec<String> = line.split('\t').map(str::trim).map(str::to_owned).collect();
        if fields.len() == columns.len().saturating_sub(1)
            && columns.iter().any(|column| column == "weight")
        {
            let weight_index = columns
                .iter()
                .position(|column| column == "weight")
                .unwrap();
            fields.insert(weight_index, String::new());
        }
        return fields;
    }

    let tokens: Vec<&str> = line.split_whitespace().collect();
    let Some(text_index) = columns.iter().position(|column| column == "text") else {
        return tokens.iter().map(|token| (*token).to_owned()).collect();
    };
    let Some(code_index) = columns.iter().position(|column| column == "code") else {
        return tokens.iter().map(|token| (*token).to_owned()).collect();
    };
    let weight_index = columns.iter().position(|column| column == "weight");
    let weight_token_index = weight_index.and_then(|index| {
        let token_index = match index {
            0 => Some(0),
            1 => Some(1),
            _ => tokens.len().checked_sub(1),
        }?;
        parse_weight(tokens.get(token_index)?).map(|_| token_index)
    });
    let mut values: Vec<&str> = tokens.clone();
    if let Some(token_index) = weight_token_index {
        values.remove(token_index);
    }
    if values.len() < 2 {
        return tokens.iter().map(|token| (*token).to_owned()).collect();
    }

    let mut fields = vec![String::new(); columns.len()];
    if text_index < code_index {
        fields[text_index] = values[0].to_owned();
        fields[code_index] = values[1..].concat();
    } else {
        fields[code_index] = values[0].to_owned();
        fields[text_index] = values[1..].join(" ");
    }
    if let (Some(weight_index), Some(token_index)) = (weight_index, weight_token_index) {
        fields[weight_index] = tokens[token_index].to_owned();
    }
    fields
}

fn parse_weight(value: &str) -> Option<i32> {
    let number = value.parse::<f64>().ok()?;
    if !number.is_finite() || number < 0.0 || number > f64::from(i32::MAX) {
        return None;
    }
    Some(number.round() as i32)
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The product ships without default dictionary rows; users load verified YVP
/// packs through the settings page or the CLI import workflow.
pub fn built_in_entries() -> MemoryDictionary {
    MemoryDictionary::new([])
}

#[cfg(test)]
mod tests {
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
}
