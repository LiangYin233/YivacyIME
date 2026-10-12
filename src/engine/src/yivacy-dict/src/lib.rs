//! Deterministic in-memory dictionary values used by fixtures and the future pack loader.

use serde::Serialize;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, BinaryHeap};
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
    spelling_index: Vec<SpellingNode>,
    single_syllable_codes_by_initial: BTreeMap<char, Vec<String>>,
    candidate_count: usize,
}

/// One complete dictionary code matched by a full/abbreviated spelling path.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SpellingCodeMatch {
    pub code: String,
    pub omitted_letters: usize,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
struct SpellingNode {
    children: BTreeMap<String, usize>,
    code: Option<String>,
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
        let mut spelling_index = vec![SpellingNode::default()];
        let mut single_syllable_codes_by_initial = BTreeMap::<char, Vec<String>>::new();
        let profile = InputProfile::pinyin();
        for code in entries.keys() {
            let Some(syllables) = profile.split_pinyin(code) else {
                continue;
            };
            if syllables.len() == 1 {
                if let Some(initial) = syllables[0].chars().next() {
                    single_syllable_codes_by_initial
                        .entry(initial)
                        .or_default()
                        .push(code.clone());
                }
                continue;
            }
            if syllables.len() < 2 {
                continue;
            }
            let mut node_index = 0;
            for syllable in syllables {
                let next_index = if let Some(next_index) =
                    spelling_index[node_index].children.get(&syllable).copied()
                {
                    next_index
                } else {
                    let next_index = spelling_index.len();
                    spelling_index.push(SpellingNode::default());
                    spelling_index[node_index]
                        .children
                        .insert(syllable, next_index);
                    next_index
                };
                node_index = next_index;
            }
            spelling_index[node_index].code = Some(code.clone());
        }
        Self {
            entries,
            spelling_index,
            single_syllable_codes_by_initial,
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

    /// Returns complete multi-syllable codes matched by full or abbreviated input.
    ///
    /// Every syllable may use its full spelling, first letter, or the two-letter
    /// initials `zh`, `ch`, and `sh`. The query walk is bounded by `max_states`.
    pub fn codes_matching_spelling(
        &self,
        spelling: &str,
        max_states: usize,
        limit: usize,
    ) -> Vec<SpellingCodeMatch> {
        if spelling.is_empty()
            || max_states == 0
            || limit == 0
            || self.spelling_index.is_empty()
            || !spelling
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte == b'\'')
        {
            return Vec::new();
        }

        let bytes = spelling.as_bytes();
        let mut pending = BinaryHeap::new();
        pending.push(Reverse((0usize, 0usize, 0usize)));
        let mut best_seen = BTreeMap::from([((0usize, 0usize), 0usize)]);
        let mut matches = BTreeMap::<String, usize>::new();
        let mut visited_states = 0usize;
        let mut scheduled_states = 1usize;

        while let Some(Reverse((omitted_letters, node_index, input_offset))) = pending.pop() {
            if best_seen
                .get(&(node_index, input_offset))
                .is_some_and(|best| *best < omitted_letters)
            {
                continue;
            }
            if visited_states >= max_states {
                break;
            }
            visited_states += 1;

            let mut syllable_offset = input_offset;
            if syllable_offset > 0 && bytes.get(syllable_offset) == Some(&b'\'') {
                syllable_offset += 1;
            }
            if syllable_offset == bytes.len() {
                if let Some(code) = self.spelling_index[node_index].code.as_ref() {
                    if omitted_letters > 0 {
                        matches
                            .entry(code.clone())
                            .and_modify(|best| *best = (*best).min(omitted_letters))
                            .or_insert(omitted_letters);
                    }
                }
                continue;
            }

            for (syllable, child_index) in &self.spelling_index[node_index].children {
                let syllable_bytes = syllable.as_bytes();
                let first_letter = syllable_bytes[0];
                let mut queue_match = |consumed: usize| {
                    let next_offset = syllable_offset + consumed;
                    let next_omitted = omitted_letters
                        .saturating_add(syllable_bytes.len().saturating_sub(consumed));
                    let state_key = (*child_index, next_offset);
                    if best_seen
                        .get(&state_key)
                        .is_some_and(|best| *best <= next_omitted)
                    {
                        return;
                    }
                    if scheduled_states >= max_states {
                        return;
                    }
                    best_seen.insert(state_key, next_omitted);
                    pending.push(Reverse((next_omitted, *child_index, next_offset)));
                    scheduled_states += 1;
                };

                if bytes[syllable_offset..].starts_with(syllable_bytes) {
                    queue_match(syllable_bytes.len());
                }
                if bytes[syllable_offset] == first_letter {
                    queue_match(1);
                }
                let has_two_letter_initial = syllable_bytes.starts_with(b"zh")
                    || syllable_bytes.starts_with(b"ch")
                    || syllable_bytes.starts_with(b"sh");
                if has_two_letter_initial
                    && bytes[syllable_offset..].starts_with(&syllable_bytes[..2])
                {
                    queue_match(2);
                }
            }
        }

        let mut result: Vec<_> = matches
            .into_iter()
            .map(|(code, omitted_letters)| SpellingCodeMatch {
                code,
                omitted_letters,
            })
            .collect();
        result.sort_by(|left, right| {
            left.omitted_letters
                .cmp(&right.omitted_letters)
                .then_with(|| left.code.cmp(&right.code))
        });
        result.truncate(limit);
        result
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

    /// Returns complete one-syllable codes that begin with one initial letter.
    pub fn single_syllable_codes_for_initial<'a>(
        &'a self,
        initial: char,
    ) -> impl Iterator<Item = &'a str> {
        self.single_syllable_codes_by_initial
            .get(&initial)
            .into_iter()
            .flatten()
            .map(String::as_str)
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
mod tests;
