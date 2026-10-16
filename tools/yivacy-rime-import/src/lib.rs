//! Build-time importer for the supported Rime dictionary YAML subset.

use serde::Serialize;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use yivacy_dict::{DictionaryEntry, MemoryDictionary};
use yivacy_pinyin::{
    canonicalize_code, contains_code_char, is_pinyin_syllable, normalize_code_char,
    split_pinyin_paths, MAX_CODE_LENGTH,
};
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
        self.diagnostics
            .iter()
            .any(|diagnostic| strict || diagnostic.severity == DiagnosticSeverity::Error)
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

/// Imports the supported, line-oriented subset of Rime `*.dict.yaml` files.
///
/// Rime stores a YAML metadata document followed by a `...` marker and a
/// whitespace-delimited table. The metadata is parsed as YAML; rows retain
/// their source line boundaries so diagnostics can identify the offending row.
pub fn import_rime_path(path: &Path) -> Result<RimeImportReport, YivacyError> {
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
            format_version: 2,
            importer_version: env!("CARGO_PKG_VERSION").to_owned(),
            source_files: sources,
            normalization_rules: "trim_fields;nfc_not_applied;lowercase_code;preserve_explicit_syllable_boundaries;preserve_literal_code_kind".to_owned(),
            dedupe_policy: "max_weight_by_pronunciation_and_text".to_owned(),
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
    entries: &mut Vec<DictionaryEntry>,
    diagnostics: &mut Vec<ImportDiagnostic>,
    seen: &mut BTreeSet<(String, Vec<String>, String)>,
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
    let parsed_header = match serde_yaml::from_str::<serde_yaml::Value>(&header) {
        Ok(value) => parse_rime_header(&value, &file, diagnostics),
        Err(_) => {
            diagnostics.push(ImportDiagnostic {
                file: file.clone(),
                line: 1,
                severity: DiagnosticSeverity::Error,
                message: "invalid_yaml_header".to_owned(),
            });
            Some((
                vec!["text".to_owned(), "code".to_owned(), "weight".to_owned()],
                false,
            ))
        }
    };
    let Some((columns, literal_codes)) = parsed_header else {
        return;
    };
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
        let normalized_raw_code: String = raw_code.chars().map(normalize_code_char).collect();
        let has_explicit_boundaries = normalized_raw_code
            .chars()
            .any(|ch| ch.is_whitespace() || ch == '\'');
        let raw_syllables: Vec<String> = normalized_raw_code
            .split(|ch: char| ch.is_whitespace() || ch == '\'')
            .filter(|syllable| !syllable.is_empty())
            .map(canonicalize_code)
            .collect();
        let code = raw_syllables.concat();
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
            || code.chars().count() > MAX_CODE_LENGTH
            || code.chars().any(|ch| !contains_code_char(ch))
        {
            diagnostics.push(ImportDiagnostic {
                file: file.clone(),
                line: line_number as u32,
                severity: DiagnosticSeverity::Error,
                message: "code_is_invalid_for_full_pinyin".to_owned(),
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
        let syllables = if literal_codes {
            None
        } else if has_explicit_boundaries {
            (!raw_syllables.is_empty()
                && raw_syllables
                    .iter()
                    .all(|syllable| is_pinyin_syllable(syllable)))
            .then_some(raw_syllables)
        } else if is_pinyin_syllable(&code) {
            Some(vec![code.clone()])
        } else {
            let paths = split_pinyin_paths(&code);
            paths
                .iter()
                .find(|path| path.len() == text.chars().count())
                .cloned()
                .or_else(|| paths.into_iter().next())
        };
        let entry = if literal_codes {
            DictionaryEntry::from_literal_code(text, code, weight)
        } else if let Some(syllables) = syllables {
            DictionaryEntry::from_syllables(text, syllables, weight)
        } else {
            DictionaryEntry::from_literal_code(text, code, weight)
        };
        let key = (
            entry.code.clone(),
            entry.syllables.clone(),
            entry.text.clone(),
        );
        if !seen.insert(key) {
            diagnostics.push(ImportDiagnostic {
                file: file.clone(),
                line: line_number as u32,
                severity: DiagnosticSeverity::Warning,
                message: "duplicate_merged_max".to_owned(),
            });
        }
        entries.push(entry);
    }
}

fn parse_rime_header(
    value: &serde_yaml::Value,
    file: &str,
    diagnostics: &mut Vec<ImportDiagnostic>,
) -> Option<(Vec<String>, bool)> {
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
        "yivacy_code_kind",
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
    let columns = match mapping.get(serde_yaml::Value::String("columns".to_owned())) {
        None => vec!["text".to_owned(), "code".to_owned(), "weight".to_owned()],
        Some(value) => {
            let Some(values) = value.as_sequence() else {
                diagnostics.push(ImportDiagnostic {
                    file: file.to_owned(),
                    line: 1,
                    severity: DiagnosticSeverity::Error,
                    message: "columns_must_be_sequence".to_owned(),
                });
                return None;
            };
            let Some(columns) = values
                .iter()
                .map(|value| value.as_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
            else {
                diagnostics.push(ImportDiagnostic {
                    file: file.to_owned(),
                    line: 1,
                    severity: DiagnosticSeverity::Error,
                    message: "columns_must_be_strings".to_owned(),
                });
                return None;
            };
            columns
        }
    };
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
    if columns.iter().collect::<BTreeSet<_>>().len() != columns.len() {
        diagnostics.push(ImportDiagnostic {
            file: file.to_owned(),
            line: 1,
            severity: DiagnosticSeverity::Error,
            message: "columns_contain_duplicate_field".to_owned(),
        });
        return None;
    }
    let literal_codes = match mapping.get(serde_yaml::Value::String("yivacy_code_kind".to_owned()))
    {
        None => false,
        Some(value) if value.as_str() == Some("literal") => true,
        Some(_) => {
            diagnostics.push(ImportDiagnostic {
                file: file.to_owned(),
                line: 1,
                severity: DiagnosticSeverity::Error,
                message: "yivacy_code_kind_must_be_literal".to_owned(),
            });
            return None;
        }
    };
    Some((columns, literal_codes))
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
        fields[code_index] = values[1..].join(" ");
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
#[cfg(test)]
mod tests;
