//! Build-time compiler for the supported Rime dictionary YAML subset.
//!
//! Every top-level `*.dict.yaml` under a source directory is parsed and merged
//! into one dictionary image plus a manifest. Row-level problems become
//! diagnostics; any error diagnostic invalidates the whole build.

use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use yivacy_dict::{DictionaryEntry, MemoryDictionary};
pub use yivacy_host::{BuildManifest, DiagnosticSeverity, ImportDiagnostic, SourceFile};
use yivacy_pinyin::{
    canonicalize_syllable, flatten_code, infer_reading, is_pinyin_syllable, normalize_code_char,
    MAX_CODE_LENGTH,
};
use yivacy_types::{is_valid_entry_text, ErrorCode, YivacyError};

/// Only files with this suffix are accepted as dictionary sources.
const SOURCE_SUFFIX: &str = ".dict.yaml";

/// Result of compiling one source file or a whole source directory.
pub struct BuildReport {
    pub dictionary: MemoryDictionary,
    pub manifest: BuildManifest,
    pub diagnostics: Vec<ImportDiagnostic>,
}

/// Appends one diagnostic to a report's list, preserving insertion order.
trait DiagnosticSink {
    fn push(&mut self, severity: DiagnosticSeverity, file: &str, line: u32, message: &str);
    fn error(&mut self, file: &str, line: u32, message: &str);
    fn warn(&mut self, file: &str, line: u32, message: &str);
}

impl DiagnosticSink for Vec<ImportDiagnostic> {
    fn push(&mut self, severity: DiagnosticSeverity, file: &str, line: u32, message: &str) {
        Vec::push(
            self,
            ImportDiagnostic {
                file: file.to_owned(),
                line,
                severity,
                message: message.to_owned(),
            },
        );
    }

    fn error(&mut self, file: &str, line: u32, message: &str) {
        DiagnosticSink::push(self, DiagnosticSeverity::Error, file, line, message);
    }

    fn warn(&mut self, file: &str, line: u32, message: &str) {
        DiagnosticSink::push(self, DiagnosticSeverity::Warning, file, line, message);
    }
}

/// Compiles every top-level `*.dict.yaml` under `dir` into one dictionary.
///
/// `build/` and any other YAML are ignored. A missing source directory is a
/// parse error, while an empty source set builds an empty dictionary; per-row
/// problems are reported through the build diagnostics.
pub fn build_directory(dir: &Path) -> Result<BuildReport, YivacyError> {
    let sources = discover_sources(dir)?;
    let mut digest = Sha256::new();
    let mut state = BuildState::default();
    let mut files = Vec::with_capacity(sources.len());
    for (name, path) in &sources {
        let bytes = std::fs::read(path).map_err(|_| YivacyError::new(ErrorCode::Io))?;
        hash_source(name, &bytes, &mut digest);
        let contents =
            std::str::from_utf8(&bytes).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
        files.push(state.parse_file(
            name,
            contents,
            bytes.len() as u64,
            modified_unix_nanos(path),
        ));
    }
    Ok(state.finish(hex_digest(digest), files))
}

/// Compiles a single dictionary source file.
pub fn build_file(path: &Path) -> Result<BuildReport, YivacyError> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| YivacyError::new(ErrorCode::Parse))?;
    let bytes = std::fs::read(path).map_err(|_| YivacyError::new(ErrorCode::Io))?;
    build_source(name, &bytes, bytes.len() as u64, modified_unix_nanos(path))
}

/// Computes the digest of the current source set so callers can detect staleness.
pub fn source_digest(dir: &Path) -> Result<String, YivacyError> {
    let mut digest = Sha256::new();
    for (name, path) in discover_sources(dir)? {
        let bytes = std::fs::read(&path).map_err(|_| YivacyError::new(ErrorCode::Io))?;
        hash_source(&name, &bytes, &mut digest);
    }
    Ok(hex_digest(digest))
}

fn build_source(
    name: &str,
    bytes: &[u8],
    source_bytes: u64,
    modified: u64,
) -> Result<BuildReport, YivacyError> {
    let contents = std::str::from_utf8(bytes).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
    let mut digest = Sha256::new();
    hash_source(name, bytes, &mut digest);
    let mut state = BuildState::default();
    let source = state.parse_file(name, contents, source_bytes, modified);
    Ok(state.finish(hex_digest(digest), vec![source]))
}

/// Modification time in nanoseconds since the Unix epoch, or zero when the
/// platform cannot report it.
fn modified_unix_nanos(path: &Path) -> u64 {
    std::fs::metadata(path)
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |duration| duration.as_nanos() as u64)
}

/// Lists the accepted source files sorted by file name.
fn discover_sources(dir: &Path) -> Result<Vec<(String, PathBuf)>, YivacyError> {
    let entries = std::fs::read_dir(dir).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
    let mut sources = Vec::new();
    for entry in entries {
        let entry = entry.map_err(|_| YivacyError::new(ErrorCode::Io))?;
        let is_file = entry
            .file_type()
            .map_err(|_| YivacyError::new(ErrorCode::Io))?
            .is_file();
        if !is_file {
            continue;
        }
        let file_name = entry.file_name();
        let Some(file_name) = file_name.to_str() else {
            continue;
        };
        if file_name.ends_with(SOURCE_SUFFIX) {
            sources.push((file_name.to_owned(), entry.path()));
        }
    }
    sources.sort_by(|left, right| left.0.cmp(&right.0));
    Ok(sources)
}

/// Feeds one source file into the digest in the order the manifest records it.
fn hash_source(file: &str, bytes: &[u8], digest: &mut Sha256) {
    digest.update(file.as_bytes());
    digest.update([0u8]);
    digest.update((bytes.len() as u64).to_le_bytes());
    digest.update(bytes);
}

fn hex_digest(digest: Sha256) -> String {
    use std::fmt::Write;

    digest
        .finalize()
        .iter()
        .fold(String::new(), |mut output, byte| {
            write!(output, "{byte:02x}").expect("writing to a String cannot fail");
            output
        })
}

/// Column layout and code kind of one source file header.
struct RimeHeader {
    columns: Vec<String>,
    literal_codes: bool,
}

#[derive(Default)]
struct BuildState {
    entries: Vec<DictionaryEntry>,
    diagnostics: Vec<ImportDiagnostic>,
    seen: BTreeSet<(String, Vec<String>, String)>,
}

impl BuildState {
    /// Parses one source file, appending its rows and diagnostics.
    fn parse_file(
        &mut self,
        file: &str,
        contents: &str,
        source_bytes: u64,
        modified: u64,
    ) -> SourceFile {
        let lines: Vec<&str> = contents.lines().collect();
        let marker = lines.iter().position(|line| line.trim() == "...");
        let (header, row_start, rows) = match marker {
            Some(index) => (lines[..=index].join("\n"), index + 2, &lines[index + 1..]),
            None => (contents.to_owned(), 1, lines.as_slice()),
        };
        let mut name = None;
        let parsed = match serde_yaml::from_str::<serde_yaml::Value>(&header) {
            Ok(value) => self.parse_header(&value, file, &mut name),
            Err(_) => {
                self.diagnostics.error(file, 1, "invalid_yaml_header");
                Some(RimeHeader {
                    columns: default_columns(),
                    literal_codes: false,
                })
            }
        };
        let rows_before = self.entries.len();
        if let Some(header) = parsed {
            self.parse_rows(file, rows, row_start, &header);
        }
        SourceFile {
            file: file.to_owned(),
            name: name.unwrap_or_else(|| default_name(file)),
            rows: self.entries.len() - rows_before,
            bytes: source_bytes,
            modified_unix_nanos: modified,
        }
    }

    fn parse_header(
        &mut self,
        value: &serde_yaml::Value,
        file: &str,
        name: &mut Option<String>,
    ) -> Option<RimeHeader> {
        let Some(mapping) = value.as_mapping() else {
            self.diagnostics
                .error(file, 1, "yaml_header_must_be_mapping");
            return None;
        };
        for (key, value) in mapping {
            let Some(key) = key.as_str() else {
                continue;
            };
            match key {
                "name" => match value.as_str() {
                    Some(text) => *name = Some(text.to_owned()),
                    None => self.diagnostics.error(file, 1, "name_must_be_string"),
                },
                "version" | "columns" | "yivacy_code_kind" => {}
                "sort" => match value.as_str() {
                    Some("by_weight") => {}
                    Some("original") => self.diagnostics.warn(file, 1, "sort_original_ignored"),
                    _ => self.diagnostics.warn(file, 1, "unsupported_metadata_sort"),
                },
                "use_preset_vocabulary" => {
                    if value.as_bool() != Some(false) {
                        self.diagnostics
                            .error(file, 1, "use_preset_vocabulary_unsupported");
                    }
                }
                "vocabulary" => self.diagnostics.error(file, 1, "vocabulary_unsupported"),
                "import_tables" => self.diagnostics.warn(file, 1, "import_tables_merged"),
                "__include" | "patch" | "schema" | "speller" | "translator" => {
                    self.diagnostics
                        .error(file, 1, &format!("unsupported_metadata_{key}"));
                }
                _ => self
                    .diagnostics
                    .warn(file, 1, &format!("unsupported_metadata_{key}")),
            }
        }

        let columns = match mapping.get(serde_yaml::Value::String("columns".to_owned())) {
            None => default_columns(),
            Some(value) => {
                let Some(values) = value.as_sequence() else {
                    self.diagnostics.error(file, 1, "columns_must_be_sequence");
                    return None;
                };
                let Some(columns) = values
                    .iter()
                    .map(|value| value.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
                else {
                    self.diagnostics.error(file, 1, "columns_must_be_strings");
                    return None;
                };
                columns
            }
        };
        if columns.is_empty()
            || columns
                .iter()
                .any(|column| !matches!(column.as_str(), "text" | "code" | "weight" | "annotation"))
        {
            self.diagnostics
                .error(file, 1, "columns_contain_unknown_field");
            return None;
        }
        if columns.iter().collect::<BTreeSet<_>>().len() != columns.len() {
            self.diagnostics
                .error(file, 1, "columns_contain_duplicate_field");
            return None;
        }
        if !columns.iter().any(|column| column == "text")
            || !columns.iter().any(|column| column == "code")
        {
            self.diagnostics
                .error(file, 1, "columns_require_text_and_code");
            return None;
        }
        let literal_codes =
            match mapping.get(serde_yaml::Value::String("yivacy_code_kind".to_owned())) {
                None => false,
                Some(value) if value.as_str() == Some("literal") => true,
                Some(_) => {
                    self.diagnostics
                        .error(file, 1, "yivacy_code_kind_must_be_literal");
                    return None;
                }
            };
        Some(RimeHeader {
            columns,
            literal_codes,
        })
    }

    fn parse_rows(&mut self, file: &str, rows: &[&str], row_start: usize, header: &RimeHeader) {
        let columns = &header.columns;
        let text_index = columns
            .iter()
            .position(|column| column == "text")
            .expect("header validation requires a text column");
        let code_index = columns
            .iter()
            .position(|column| column == "code")
            .expect("header validation requires a code column");
        let weight_index = columns.iter().position(|column| column == "weight");
        let annotation_index = columns.iter().position(|column| column == "annotation");
        for (offset, line) in rows.iter().enumerate() {
            let line_number = (row_start + offset) as u32;
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let fields = parse_rime_row(trimmed, columns);
            if fields.len() < columns.len() {
                self.diagnostics
                    .error(file, line_number, "row_has_too_few_columns");
                continue;
            }
            let text = fields[text_index].trim();
            let raw_code = fields[code_index].trim();
            let normalized_raw_code = if header.literal_codes {
                raw_code.chars().map(normalize_code_char).collect()
            } else {
                normalize_pinyin_source_code(raw_code)
            };
            let has_explicit_boundaries = normalized_raw_code
                .chars()
                .any(|ch| ch.is_whitespace() || ch == '\'');
            let raw_tokens: Vec<String> = normalized_raw_code
                .split(|ch: char| ch.is_whitespace() || ch == '\'')
                .filter(|token| !token.is_empty())
                .map(str::to_owned)
                .collect();
            let raw_joined = raw_tokens.concat();
            if !is_valid_entry_text(text) {
                self.diagnostics
                    .error(file, line_number, "text_is_empty_or_too_long");
                continue;
            }
            if raw_joined.is_empty() || raw_joined.chars().count() > MAX_CODE_LENGTH {
                self.diagnostics
                    .error(file, line_number, "code_is_invalid_for_full_pinyin");
                continue;
            }
            if !raw_joined.bytes().all(|byte| byte.is_ascii_lowercase()) {
                self.diagnostics
                    .warn(file, line_number, "code_contains_unsupported_chars");
                continue;
            }
            let weight = match weight_index.and_then(|index| fields.get(index).map(String::as_str))
            {
                Some(value) if value.trim().is_empty() => 0,
                Some(value) => match parse_weight(value) {
                    Some(weight) => weight,
                    None => {
                        self.diagnostics
                            .warn(file, line_number, "weight_is_invalid");
                        continue;
                    }
                },
                None => 0,
            };
            let raw_annotation = annotation_index
                .or_else(|| (columns.len() < fields.len()).then_some(columns.len()))
                .and_then(|index| fields.get(index))
                .map(|value| value.trim())
                .filter(|value| !value.is_empty());
            if raw_annotation.is_some_and(|annotation| !is_valid_entry_text(annotation)) {
                self.diagnostics
                    .error(file, line_number, "annotation_is_too_long");
                continue;
            }
            let syllables = if header.literal_codes {
                None
            } else if has_explicit_boundaries {
                let canonical: Vec<String> = raw_tokens
                    .iter()
                    .map(|token| canonicalize_syllable(token))
                    .collect();
                canonical
                    .iter()
                    .any(|token| is_pinyin_syllable(token))
                    .then_some(canonical)
            } else if !text.is_ascii() {
                infer_reading(text, &flatten_code(&raw_joined))
            } else {
                None
            };
            let mut entry = match syllables {
                Some(syllables) => DictionaryEntry::from_syllables(text, syllables, weight),
                None => DictionaryEntry::from_literal_code(text, raw_joined, weight),
            };
            if let Some(annotation) = raw_annotation {
                entry = entry.with_annotation(annotation);
            }
            let key = (
                entry.code.clone(),
                entry.syllables.clone(),
                entry.text.clone(),
            );
            if !self.seen.insert(key) {
                self.diagnostics
                    .warn(file, line_number, "duplicate_merged_average");
            }
            self.entries.push(entry);
        }
    }

    /// Finalizes the report, dropping the dictionary when any row failed.
    fn finish(self, source_digest: String, files: Vec<SourceFile>) -> BuildReport {
        let invalid = self
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.severity == DiagnosticSeverity::Error);
        let dictionary = if invalid {
            MemoryDictionary::new([])
        } else {
            MemoryDictionary::new(self.entries)
        };
        let warnings: Vec<ImportDiagnostic> = self
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == DiagnosticSeverity::Warning)
            .cloned()
            .collect();
        let manifest = BuildManifest {
            source_digest,
            total_rows: dictionary.candidate_count(),
            files,
            warnings,
        };
        BuildReport {
            dictionary,
            manifest,
            diagnostics: self.diagnostics,
        }
    }
}

fn default_columns() -> Vec<String> {
    vec!["text".to_owned(), "code".to_owned(), "weight".to_owned()]
}

fn default_name(file: &str) -> String {
    file.strip_suffix(SOURCE_SUFFIX).unwrap_or(file).to_owned()
}

fn parse_rime_row(line: &str, columns: &[String]) -> Vec<String> {
    if line.contains('\t') {
        let mut fields: Vec<String> = line.split('\t').map(str::trim).map(str::to_owned).collect();
        let missing = columns.len().saturating_sub(fields.len());
        let weight_index = columns.iter().position(|column| column == "weight");
        let trailing_annotation = columns.last().is_some_and(|column| column == "annotation");
        match (missing, weight_index, trailing_annotation) {
            (1, _, true) => fields.push(String::new()),
            (1, Some(weight_index), false) => fields.insert(weight_index, String::new()),
            (2, Some(weight_index), true) => {
                fields.insert(weight_index, String::new());
                fields.push(String::new());
            }
            _ => {}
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
        token_looks_like_weight(tokens.get(token_index)?).then_some(token_index)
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

/// Returns whether the token occupies the weight column.
///
/// Numeric text and percentages are reserved for weights so that an invalid
/// weight is reported as such instead of being folded into the code column.
fn token_looks_like_weight(token: &str) -> bool {
    token.ends_with('%') || token.parse::<f64>().is_ok()
}

fn normalize_pinyin_source_code(raw_code: &str) -> String {
    let mut normalized = String::with_capacity(raw_code.len());
    let mut chars = raw_code.chars().peekable();
    while let Some(ch) = chars.next() {
        if matches!(ch, 'u' | 'U') && chars.peek() == Some(&'\u{0308}') {
            chars.next();
            normalized.push('v');
            continue;
        }
        if matches!(
            ch,
            '\u{0300}' | '\u{0301}' | '\u{0302}' | '\u{0304}' | '\u{030C}'
        ) {
            continue;
        }
        normalized.push(normalize_pinyin_tone_char(ch));
    }
    normalized
}

fn normalize_pinyin_tone_char(ch: char) -> char {
    match ch {
        'ā' | 'á' | 'ǎ' | 'à' | 'Ā' | 'Á' | 'Ǎ' | 'À' => 'a',
        'ē' | 'é' | 'ě' | 'è' | 'ê' | 'Ē' | 'É' | 'Ě' | 'È' | 'Ê' => 'e',
        'ī' | 'í' | 'ǐ' | 'ì' | 'Ī' | 'Í' | 'Ǐ' | 'Ì' => 'i',
        'ō' | 'ó' | 'ǒ' | 'ò' | 'Ō' | 'Ó' | 'Ǒ' | 'Ò' => 'o',
        'ū' | 'ú' | 'ǔ' | 'ù' | 'Ū' | 'Ú' | 'Ǔ' | 'Ù' => 'u',
        'ü' | 'ǖ' | 'ǘ' | 'ǚ' | 'ǜ' | 'Ü' | 'Ǖ' | 'Ǘ' | 'Ǚ' | 'Ǜ' => 'v',
        'ń' | 'ň' | 'ǹ' | 'Ń' | 'Ň' | 'Ǹ' => 'n',
        'ḿ' | 'Ḿ' => 'm',
        _ => normalize_code_char(ch),
    }
}

fn parse_weight(value: &str) -> Option<i32> {
    let number = value.parse::<f64>().ok()?;
    if !number.is_finite() || number < 0.0 || number > f64::from(i32::MAX) {
        return None;
    }
    Some(number.round() as i32)
}

#[cfg(test)]
mod tests;
