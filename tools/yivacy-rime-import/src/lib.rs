//! Build-time compiler for the supported Rime dictionary YAML subset.
//!
//! Every top-level `*.dict.yaml` under a source directory is parsed and merged
//! into one dictionary image plus a manifest. Row-level problems become
//! diagnostics; any error diagnostic invalidates the whole build.

use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::path::Path;
use yivacy_dict::{DictionaryBuilder, DictionaryEntry, DictionaryInsertOutcome, MemoryDictionary};
use yivacy_host::files::{
    discover_dictionary_sources, modified_unix_nanos, sha256_hex, DictionarySourceFile,
};
pub use yivacy_host::{BuildManifest, DiagnosticSeverity, ImportDiagnostic, SourceFile};
use yivacy_pinyin::{
    canonicalize_syllable, flatten_code, infer_reading, is_pinyin_syllable, normalize_code_char,
    MAX_CODE_LENGTH,
};
use yivacy_types::{is_valid_entry_text, ErrorCode, YivacyError};

/// Result of compiling one source file or a whole source directory.
pub struct BuildReport {
    pub dictionary: MemoryDictionary,
    pub manifest: BuildManifest,
    pub diagnostics: Vec<ImportDiagnostic>,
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
    for source in &sources {
        let bytes = std::fs::read(&source.path).map_err(|_| YivacyError::new(ErrorCode::Io))?;
        hash_source(&source.file, &bytes, &mut digest);
        let contents =
            std::str::from_utf8(&bytes).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
        files.push(state.parse_file(
            &source.file,
            contents,
            bytes.len() as u64,
            source.modified_unix_nanos,
        ));
    }
    Ok(state.finish(sha256_hex(digest), files))
}

/// Compiles a single dictionary source file.
pub fn build_file(path: &Path) -> Result<BuildReport, YivacyError> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| YivacyError::new(ErrorCode::Parse))?;
    let bytes = std::fs::read(path).map_err(|_| YivacyError::new(ErrorCode::Io))?;
    let modified = std::fs::metadata(path)
        .ok()
        .map_or(0, |metadata| modified_unix_nanos(&metadata));
    build_source(name, &bytes, bytes.len() as u64, modified)
}

/// Computes the digest of the current source set so callers can detect staleness.
pub fn source_digest(dir: &Path) -> Result<String, YivacyError> {
    let mut digest = Sha256::new();
    for source in discover_sources(dir)? {
        let bytes = std::fs::read(&source.path).map_err(|_| YivacyError::new(ErrorCode::Io))?;
        hash_source(&source.file, &bytes, &mut digest);
    }
    Ok(sha256_hex(digest))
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
    Ok(state.finish(sha256_hex(digest), vec![source]))
}

/// Lists the accepted source files sorted by file name.
fn discover_sources(dir: &Path) -> Result<Vec<DictionarySourceFile>, YivacyError> {
    discover_dictionary_sources(dir).map_err(|_| {
        if dir.is_dir() {
            YivacyError::new(ErrorCode::Io)
        } else {
            YivacyError::new(ErrorCode::Parse)
        }
    })
}

/// Feeds one source file into the digest in the order the manifest records it.
fn hash_source(file: &str, bytes: &[u8], digest: &mut Sha256) {
    digest.update(file.as_bytes());
    digest.update([0u8]);
    digest.update((bytes.len() as u64).to_le_bytes());
    digest.update(bytes);
}

/// Column layout and code kind of one source file header.
struct RimeHeader {
    columns: Vec<String>,
    literal_codes: bool,
}

#[derive(Default)]
struct BuildState {
    builder: DictionaryBuilder,
    diagnostics: Vec<ImportDiagnostic>,
}

impl BuildState {
    fn push_diagnostic(
        &mut self,
        severity: DiagnosticSeverity,
        file: &str,
        line: u32,
        message: impl Into<String>,
    ) {
        self.diagnostics.push(ImportDiagnostic {
            file: file.to_owned(),
            line,
            severity,
            message: message.into(),
        });
    }

    fn error(&mut self, file: &str, line: u32, message: impl Into<String>) {
        self.push_diagnostic(DiagnosticSeverity::Error, file, line, message);
    }

    fn warn(&mut self, file: &str, line: u32, message: impl Into<String>) {
        self.push_diagnostic(DiagnosticSeverity::Warning, file, line, message);
    }

    /// Parses one source file, appending its rows and diagnostics.
    fn parse_file(
        &mut self,
        file: &str,
        contents: &str,
        source_bytes: u64,
        modified: u64,
    ) -> SourceFile {
        let (header, row_start, rows) = scan_yaml_header(contents);
        let mut name = None;
        let parsed = match serde_yaml::from_str::<serde_yaml::Value>(header) {
            Ok(value) => self.parse_header(&value, file, &mut name),
            Err(_) => {
                self.error(file, 1, "invalid_yaml_header");
                Some(RimeHeader {
                    columns: default_columns(),
                    literal_codes: false,
                })
            }
        };
        let accepted_rows = if let Some(header) = parsed {
            self.parse_rows(file, rows, row_start, &header)
        } else {
            0
        };
        SourceFile {
            file: file.to_owned(),
            name: name.unwrap_or_else(|| default_name(file)),
            rows: accepted_rows,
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
            self.error(file, 1, "yaml_header_must_be_mapping");
            return None;
        };
        for (key, value) in mapping {
            let Some(key) = key.as_str() else {
                continue;
            };
            match key {
                "name" => match value.as_str() {
                    Some(text) => *name = Some(text.to_owned()),
                    None => self.error(file, 1, "name_must_be_string"),
                },
                "version" | "columns" | "yivacy_code_kind" => {}
                "sort" => match value.as_str() {
                    Some("by_weight") => {}
                    Some("original") => self.warn(file, 1, "sort_original_ignored"),
                    _ => self.warn(file, 1, "unsupported_metadata_sort"),
                },
                "use_preset_vocabulary" => {
                    if value.as_bool() != Some(false) {
                        self.error(file, 1, "use_preset_vocabulary_unsupported");
                    }
                }
                "vocabulary" => self.error(file, 1, "vocabulary_unsupported"),
                "import_tables" => self.warn(file, 1, "import_tables_merged"),
                "__include" | "patch" | "schema" | "speller" | "translator" => {
                    self.error(file, 1, format!("unsupported_metadata_{key}"));
                }
                _ => self.warn(file, 1, format!("unsupported_metadata_{key}")),
            }
        }

        let columns = match mapping.get(serde_yaml::Value::String("columns".to_owned())) {
            None => default_columns(),
            Some(value) => {
                let Some(values) = value.as_sequence() else {
                    self.error(file, 1, "columns_must_be_sequence");
                    return None;
                };
                let Some(columns) = values
                    .iter()
                    .map(|value| value.as_str().map(str::to_owned))
                    .collect::<Option<Vec<_>>>()
                else {
                    self.error(file, 1, "columns_must_be_strings");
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
            self.error(file, 1, "columns_contain_unknown_field");
            return None;
        }
        if columns.iter().collect::<BTreeSet<_>>().len() != columns.len() {
            self.error(file, 1, "columns_contain_duplicate_field");
            return None;
        }
        if !columns.iter().any(|column| column == "text")
            || !columns.iter().any(|column| column == "code")
        {
            self.error(file, 1, "columns_require_text_and_code");
            return None;
        }
        let literal_codes =
            match mapping.get(serde_yaml::Value::String("yivacy_code_kind".to_owned())) {
                None => false,
                Some(value) if value.as_str() == Some("literal") => true,
                Some(_) => {
                    self.error(file, 1, "yivacy_code_kind_must_be_literal");
                    return None;
                }
            };
        Some(RimeHeader {
            columns,
            literal_codes,
        })
    }

    fn parse_rows(
        &mut self,
        file: &str,
        rows: &str,
        row_start: usize,
        header: &RimeHeader,
    ) -> usize {
        let mut accepted_rows = 0usize;
        let layout = ColumnLayout::from_columns(&header.columns);
        let mut tab_parts = Vec::new();
        let mut ws_tokens = Vec::new();
        for (offset, line) in rows.lines().enumerate() {
            let line_number = (row_start + offset) as u32;
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with('#') {
                continue;
            }
            let Some(fields) = parse_rime_row(trimmed, &layout, &mut tab_parts, &mut ws_tokens)
            else {
                self.error(file, line_number, "row_has_too_few_columns");
                continue;
            };
            let text = fields.text;
            let raw_code = fields.code;
            let normalized_raw_code = if header.literal_codes {
                raw_code.chars().map(normalize_code_char).collect()
            } else {
                normalize_pinyin_source_code(raw_code.as_ref())
            };
            let has_explicit_boundaries = normalized_raw_code
                .chars()
                .any(|ch| ch.is_whitespace() || ch == '\'');
            let (raw_tokens, raw_joined) = if has_explicit_boundaries {
                let mut joined = String::with_capacity(normalized_raw_code.len());
                let tokens: Vec<&str> = normalized_raw_code
                    .split(|ch: char| ch.is_whitespace() || ch == '\'')
                    .filter(|token| !token.is_empty())
                    .inspect(|token| joined.push_str(token))
                    .collect();
                (tokens, std::borrow::Cow::Owned(joined))
            } else {
                (
                    Vec::new(),
                    std::borrow::Cow::Borrowed(normalized_raw_code.as_str()),
                )
            };
            if !is_valid_entry_text(text) {
                self.error(file, line_number, "text_is_empty_or_too_long");
                continue;
            }
            if raw_joined.is_empty() || raw_joined.chars().count() > MAX_CODE_LENGTH {
                self.error(file, line_number, "code_is_empty_or_too_long");
                continue;
            }
            if !raw_joined.bytes().all(|byte| byte.is_ascii_lowercase()) {
                self.warn(file, line_number, "code_contains_unsupported_chars");
                continue;
            }
            let weight = match fields.weight {
                Some("") | None => 0,
                Some(value) => match parse_weight(value) {
                    Some(weight) => weight,
                    None => {
                        self.warn(file, line_number, "weight_is_invalid");
                        continue;
                    }
                },
            };
            if fields
                .annotation
                .is_some_and(|annotation| !is_valid_entry_text(annotation))
            {
                self.error(file, line_number, "annotation_is_too_long");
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
                None => DictionaryEntry::from_literal_code(text, raw_joined.into_owned(), weight),
            };
            if let Some(annotation) = fields.annotation {
                entry = entry.with_annotation(annotation);
            }
            accepted_rows += 1;
            match self.builder.push(entry) {
                Ok(DictionaryInsertOutcome::DuplicateMerged) => {
                    self.warn(file, line_number, "duplicate_merged_max");
                }
                Ok(DictionaryInsertOutcome::Inserted | DictionaryInsertOutcome::Skipped) => {}
                Err(error) => {
                    self.error(
                        file,
                        line_number,
                        format!("dictionary_entry_rejected_{}", error.code().as_u32()),
                    );
                }
            }
        }
        accepted_rows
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
            self.builder
                .build()
                .expect("validated entries compile into dictionary image")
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

fn scan_yaml_header(contents: &str) -> (&str, usize, &str) {
    let mut offset = 0;
    let mut line_no = 0;
    for chunk in contents.split_inclusive('\n') {
        line_no += 1;
        let line_end = offset + chunk.len();
        if chunk.trim() == "..." {
            return (&contents[..line_end], line_no + 1, &contents[line_end..]);
        }
        offset = line_end;
    }
    (contents, 1, "")
}

struct ColumnLayout {
    len: usize,
    text: usize,
    code: usize,
    weight: Option<usize>,
    annotation: Option<usize>,
    trailing_annotation: bool,
    non_annotation_after_weight: usize,
}

impl ColumnLayout {
    fn from_columns(columns: &[String]) -> Self {
        let text = columns
            .iter()
            .position(|column| column == "text")
            .expect("header validation requires a text column");
        let code = columns
            .iter()
            .position(|column| column == "code")
            .expect("header validation requires a code column");
        let weight = columns.iter().position(|column| column == "weight");
        let annotation = columns.iter().position(|column| column == "annotation");
        let trailing_annotation = columns.last().is_some_and(|column| column == "annotation");
        let non_annotation_after_weight = weight.map_or(0, |index| {
            columns[index + 1..]
                .iter()
                .filter(|column| column.as_str() != "annotation")
                .count()
        });
        Self {
            len: columns.len(),
            text,
            code,
            weight,
            annotation,
            trailing_annotation,
            non_annotation_after_weight,
        }
    }
}

struct ParsedRow<'a> {
    text: &'a str,
    code: Cow<'a, str>,
    weight: Option<&'a str>,
    annotation: Option<&'a str>,
}

fn default_columns() -> Vec<String> {
    vec!["text".to_owned(), "code".to_owned(), "weight".to_owned()]
}

fn default_name(file: &str) -> String {
    file.strip_suffix(yivacy_host::DataRoot::DICTIONARY_SOURCE_SUFFIX)
        .unwrap_or(file)
        .to_owned()
}

fn parse_rime_row<'a>(
    line: &'a str,
    layout: &ColumnLayout,
    tab_parts: &mut Vec<&'a str>,
    ws_tokens: &mut Vec<&'a str>,
) -> Option<ParsedRow<'a>> {
    if line.contains('\t') {
        tab_parts.clear();
        tab_parts.extend(line.split('\t').map(str::trim));
        let missing = layout.len.saturating_sub(tab_parts.len());
        match (missing, layout.weight, layout.trailing_annotation) {
            (1, _, true) => tab_parts.push(""),
            (1, Some(weight_index), false) => tab_parts.insert(weight_index, ""),
            (2, Some(weight_index), true) => {
                tab_parts.insert(weight_index, "");
                tab_parts.push("");
            }
            _ => {}
        }
        if tab_parts.len() < layout.len {
            return None;
        }
        return Some(ParsedRow {
            text: tab_parts[layout.text],
            code: Cow::Borrowed(tab_parts[layout.code]),
            weight: layout.weight.and_then(|i| tab_parts.get(i).copied()),
            annotation: layout
                .annotation
                .or_else(|| (layout.len < tab_parts.len()).then_some(layout.len))
                .and_then(|i| tab_parts.get(i).copied())
                .filter(|value| !value.is_empty()),
        });
    }

    ws_tokens.clear();
    ws_tokens.extend(line.split_whitespace());
    let weight_token_index = layout.weight.and_then(|index| {
        let token_index = if index < layout.code {
            Some(index)
        } else {
            ws_tokens
                .len()
                .checked_sub(1 + layout.non_annotation_after_weight)
        }?;
        token_looks_like_weight(ws_tokens.get(token_index)?).then_some(token_index)
    });
    let value_count = ws_tokens.len() - usize::from(weight_token_index.is_some());
    if value_count < 2 {
        return None;
    }

    let mut values = ws_tokens
        .iter()
        .enumerate()
        .filter(|(index, _)| Some(*index) != weight_token_index)
        .map(|(_, token)| *token);
    let (text, code) = if layout.text < layout.code {
        let text = values.next()?;
        let code = join_tokens(values, value_count - 1);
        (text, code)
    } else {
        let code = join_tokens(values.by_ref().take(value_count - 1), value_count - 1);
        let text = values.next()?;
        (text, code)
    };
    Some(ParsedRow {
        text,
        code,
        weight: weight_token_index.map(|index| ws_tokens[index]),
        annotation: None,
    })
}

fn join_tokens<'a>(mut tokens: impl Iterator<Item = &'a str>, count: usize) -> Cow<'a, str> {
    if count == 1 {
        return Cow::Borrowed(tokens.next().unwrap_or(""));
    }
    let mut joined = String::new();
    for (index, token) in tokens.enumerate() {
        if index > 0 {
            joined.push(' ');
        }
        joined.push_str(token);
    }
    Cow::Owned(joined)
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
