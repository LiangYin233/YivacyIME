//! Build-time compiler for the supported Rime dictionary YAML subset.
//!
//! Every top-level `*.dict.yaml` under a source directory is parsed and merged
//! into one dictionary image plus a manifest. Row-level problems become
//! diagnostics; any error diagnostic invalidates the whole build.

use super::source::{
    BuildManifest, DICTIONARY_SOURCE_SUFFIX, DiagnosticSeverity, DictionarySourceInput,
    ImportDiagnostic, SourceFile,
};
use crate::{DictionaryBuilder, DictionaryEntry, DictionaryInsertOutcome, MemoryDictionary};
use ferrous_opencc::{OpenCC, config::BuiltinConfig};
use pinyin::{Pinyin, ToPinyinMulti};
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::collections::BTreeSet;
use std::fmt;
use yivacy_pinyin::{
    MAX_CODE_LENGTH, canonicalize_syllable, flatten_code, is_erased_spelling, is_pinyin_syllable,
    normalize_code_char, split_pinyin_paths,
};
use yivacy_types::{ErrorCode, YivacyError, is_valid_entry_text};

const MAX_AUTO_PINYIN_VARIANTS: usize = 8;

/// Result of compiling one source file or a whole source directory.
pub struct BuildReport<T = MemoryDictionary> {
    pub dictionary: T,
    pub manifest: BuildManifest,
    pub diagnostics: Vec<ImportDiagnostic>,
    pub warning_count: usize,
    pub error_count: usize,
}

/// Maximum number of row diagnostics retained in the report per severity.
#[derive(Clone, Copy, Debug)]
pub struct BuildOptions {
    pub max_warnings: usize,
    pub max_errors: usize,
}

impl Default for BuildOptions {
    fn default() -> Self {
        Self {
            max_warnings: 128,
            max_errors: 128,
        }
    }
}

/// Compiles a set of in-memory `*.dict.yaml` sources into one dictionary.
///
/// Sources are sorted by file name before merging so output and digests are deterministic.
pub fn build_sources<'a>(
    sources: impl IntoIterator<Item = DictionarySourceInput<'a>>,
    options: BuildOptions,
) -> Result<BuildReport, YivacyError> {
    parse_sources(sources, options)?.finish(|builder| {
        let dictionary = builder.build()?;
        let rows = dictionary.candidate_count();
        Ok((dictionary, rows))
    })
}

/// Compiles in-memory `*.dict.yaml` sources directly into compiled image bytes.
pub fn build_sources_to_bytes<'a>(
    sources: impl IntoIterator<Item = DictionarySourceInput<'a>>,
    options: BuildOptions,
) -> Result<BuildReport<Vec<u8>>, YivacyError> {
    parse_sources(sources, options)?.finish(|builder| {
        let mut bytes = Vec::new();
        let rows = builder.write_image(&mut bytes)?;
        Ok((bytes, rows))
    })
}

/// Compiles a single in-memory dictionary source.
pub fn build_source(file: &str, bytes: &[u8]) -> Result<BuildReport, YivacyError> {
    build_sources(
        [DictionarySourceInput {
            file,
            bytes,
            modified_unix_nanos: 0,
        }],
        BuildOptions::default(),
    )
}

fn encode_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

enum YamlHeaderValue {
    String(String),
    Sequence(Vec<YamlHeaderValue>),
    Mapping(Vec<(Option<String>, YamlHeaderValue)>),
    Other,
}

impl YamlHeaderValue {
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(text) => Some(text.as_str()),
            _ => None,
        }
    }

    fn as_sequence(&self) -> Option<&[Self]> {
        match self {
            Self::Sequence(items) => Some(items.as_slice()),
            _ => None,
        }
    }

    fn as_mapping(&self) -> Option<&[(Option<String>, Self)]> {
        match self {
            Self::Mapping(entries) => Some(entries.as_slice()),
            _ => None,
        }
    }
}

impl<'de> Deserialize<'de> for YamlHeaderValue {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct HeaderVisitor;

        impl<'de> Visitor<'de> for HeaderVisitor {
            type Value = YamlHeaderValue;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a YAML header value")
            }

            fn visit_bool<E: de::Error>(self, value: bool) -> Result<Self::Value, E> {
                Ok(YamlHeaderValue::String(value.to_string()))
            }

            fn visit_i64<E: de::Error>(self, value: i64) -> Result<Self::Value, E> {
                Ok(YamlHeaderValue::String(value.to_string()))
            }

            fn visit_i128<E: de::Error>(self, value: i128) -> Result<Self::Value, E> {
                Ok(YamlHeaderValue::String(value.to_string()))
            }

            fn visit_u64<E: de::Error>(self, value: u64) -> Result<Self::Value, E> {
                Ok(YamlHeaderValue::String(value.to_string()))
            }

            fn visit_u128<E: de::Error>(self, value: u128) -> Result<Self::Value, E> {
                Ok(YamlHeaderValue::String(value.to_string()))
            }

            fn visit_f64<E: de::Error>(self, value: f64) -> Result<Self::Value, E> {
                Ok(YamlHeaderValue::String(value.to_string()))
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<Self::Value, E> {
                Ok(YamlHeaderValue::String(value.to_owned()))
            }

            fn visit_string<E: de::Error>(self, value: String) -> Result<Self::Value, E> {
                Ok(YamlHeaderValue::String(value))
            }

            fn visit_bytes<E: de::Error>(self, _: &[u8]) -> Result<Self::Value, E> {
                Ok(YamlHeaderValue::Other)
            }

            fn visit_byte_buf<E: de::Error>(self, _: Vec<u8>) -> Result<Self::Value, E> {
                Ok(YamlHeaderValue::Other)
            }

            fn visit_none<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(YamlHeaderValue::Other)
            }

            fn visit_unit<E: de::Error>(self) -> Result<Self::Value, E> {
                Ok(YamlHeaderValue::Other)
            }

            fn visit_some<D: Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                deserializer.deserialize_any(self)
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut items = Vec::new();
                while let Some(item) = seq.next_element()? {
                    items.push(item);
                }
                Ok(YamlHeaderValue::Sequence(items))
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut entries = Vec::new();
                while let Some((key, value)) =
                    map.next_entry::<YamlHeaderValue, YamlHeaderValue>()?
                {
                    let key = match key {
                        YamlHeaderValue::String(text) => Some(text),
                        _ => None,
                    };
                    entries.push((key, value));
                }
                Ok(YamlHeaderValue::Mapping(entries))
            }
        }

        deserializer.deserialize_any(HeaderVisitor)
    }
}

/// Computes the digest of an in-memory source set so callers can detect staleness.
pub fn sources_digest<'a>(sources: impl IntoIterator<Item = DictionarySourceInput<'a>>) -> String {
    let mut sorted: Vec<_> = sources.into_iter().collect();
    sorted.sort_by(|left, right| left.file.cmp(right.file));
    let mut digest = Sha256::new();
    for source in sorted {
        hash_source_prefix(source.file, source.bytes.len() as u64, &mut digest);
        digest.update(source.bytes);
    }
    encode_hex(&digest.finalize())
}

fn parse_sources<'a>(
    sources: impl IntoIterator<Item = DictionarySourceInput<'a>>,
    options: BuildOptions,
) -> Result<BuildState, YivacyError> {
    let mut sorted: Vec<_> = sources.into_iter().collect();
    sorted.sort_by(|left, right| left.file.cmp(right.file));
    let mut state = BuildState {
        options,
        opencc: OpenCC::from_config(BuiltinConfig::T2s)
            .map_err(|_| YivacyError::new(ErrorCode::Internal))?,
        builder: DictionaryBuilder::default(),
        diagnostics: Vec::new(),
        warning_count: 0,
        error_count: 0,
        digest: Sha256::new(),
        files: Vec::new(),
    };
    for source in sorted {
        state.add_bytes(source.file, source.bytes, source.modified_unix_nanos)?;
    }
    Ok(state)
}

/// Feeds one source file into the digest in the order the manifest records it.
fn hash_source_prefix(file: &str, bytes: u64, digest: &mut Sha256) {
    digest.update(file.as_bytes());
    digest.update([0u8]);
    digest.update(bytes.to_le_bytes());
}

/// Splits a Rime source into its YAML header (through the `...` line), body,
/// and header line count without allocating temporary line buffers.
fn split_yaml_header(text: &str) -> (&str, &str, u32) {
    let mut header_lines = 0u32;
    let mut offset = 0usize;
    for chunk in text.split_inclusive('\n') {
        header_lines += 1;
        offset += chunk.len();
        if chunk.trim() == "..." {
            return (&text[..offset], &text[offset..], header_lines);
        }
    }
    (text, "", header_lines)
}

/// Column layout and code kind of one source file header.
struct RimeHeader {
    columns: Vec<String>,
    columns_explicit: bool,
    literal_codes: bool,
}

struct BuildState {
    builder: DictionaryBuilder,
    diagnostics: Vec<ImportDiagnostic>,
    options: BuildOptions,
    warning_count: usize,
    error_count: usize,
    digest: Sha256,
    files: Vec<SourceFile>,
    opencc: OpenCC,
}

impl BuildState {
    fn to_simplified<'a>(&self, text: &'a str) -> Cow<'a, str> {
        if text.is_ascii() {
            return Cow::Borrowed(text);
        }
        Cow::Owned(self.opencc.convert(text))
    }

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
        self.error_count += 1;
        if self.error_count <= self.options.max_errors {
            self.push_diagnostic(DiagnosticSeverity::Error, file, line, message);
        }
    }

    fn warn(&mut self, file: &str, line: u32, message: impl Into<String>) {
        self.warning_count += 1;
        if self.warning_count <= self.options.max_warnings {
            self.push_diagnostic(DiagnosticSeverity::Warning, file, line, message);
        }
    }

    /// Parses one in-memory source, appending its rows and diagnostics.
    fn add_bytes(
        &mut self,
        file: &str,
        raw_bytes: &[u8],
        modified_unix_nanos: u64,
    ) -> Result<(), YivacyError> {
        let total_len = raw_bytes.len() as u64;
        hash_source_prefix(file, total_len, &mut self.digest);
        self.digest.update(raw_bytes);
        let text =
            std::str::from_utf8(raw_bytes).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
        let (header, body, header_lines) = split_yaml_header(text);
        let mut name = None;
        let mut yaml_options = serde_saphyr::Options::default();
        yaml_options.strict_booleans = true;
        // Dictionary names are identifiers, so 0012 must remain distinct from 12.
        yaml_options.leading_zero_numbers_as_strings = true;
        yaml_options.non_finite_float_policy = serde_saphyr::NonFiniteFloatPolicy::PassThrough;
        let parsed =
            match serde_saphyr::from_str_with_options::<YamlHeaderValue>(header, yaml_options) {
                Ok(value) => self.parse_header(&value, file, &mut name),
                Err(error) => {
                    let line = error
                        .location()
                        .and_then(|loc| u32::try_from(loc.line()).ok())
                        .unwrap_or(1);
                    self.error(file, line, "invalid_yaml_header");
                    None
                }
            };
        let columns =
            parsed.map(|header| (ColumnLayout::from_header(&header), header.literal_codes));
        let mut rows = 0;
        if let Some((layout, literal_codes)) = &columns {
            let mut line_number = header_lines;
            let mut scratch = (Vec::new(), Vec::new());
            for line in body.lines() {
                line_number += 1;
                rows += usize::from(self.parse_row(
                    file,
                    line_number,
                    line,
                    layout,
                    *literal_codes,
                    &mut scratch,
                ));
            }
        }
        self.files.push(SourceFile {
            file: file.to_owned(),
            name: name.unwrap_or_else(|| default_name(file)),
            rows,
            bytes: total_len,
            modified_unix_nanos,
        });
        Ok(())
    }

    fn parse_header(
        &mut self,
        value: &YamlHeaderValue,
        file: &str,
        name: &mut Option<String>,
    ) -> Option<RimeHeader> {
        let Some(mapping) = value.as_mapping() else {
            self.error(file, 1, "yaml_header_must_be_mapping");
            return None;
        };
        let mut columns_value = None;
        let mut code_kind_value = None;
        for (key, value) in mapping {
            let Some(key) = key.as_deref() else {
                continue;
            };
            match key {
                "name" => match value {
                    YamlHeaderValue::String(text) => *name = Some(text.clone()),
                    _ => self.error(file, 1, "name_must_be_string"),
                },
                "columns" => columns_value = Some(value),
                "yivacy_code_kind" => code_kind_value = Some(value),
                "sort" => match value.as_str() {
                    Some("by_weight") => {}
                    Some("original") => self.warn(file, 1, "sort_original_ignored"),
                    _ => self.warn(file, 1, "unsupported_metadata_sort"),
                },
                _ => self.warn(file, 1, format!("unsupported_metadata_{key}")),
            }
        }

        let (columns_explicit, columns) = match columns_value {
            None => (false, default_columns()),
            Some(value) => {
                let Some(values) = value.as_sequence() else {
                    self.error(file, 1, "columns_must_be_sequence");
                    return None;
                };
                let Some(columns) = values
                    .iter()
                    .map(|value| {
                        value.as_str().map(|column| match column {
                            "comment" => "annotation".to_owned(),
                            other => other.to_owned(),
                        })
                    })
                    .collect::<Option<Vec<_>>>()
                else {
                    self.error(file, 1, "columns_must_be_strings");
                    return None;
                };
                (true, columns)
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
        if !columns.iter().any(|column| column == "text") {
            self.error(file, 1, "columns_require_text");
            return None;
        }
        let literal_codes = match code_kind_value {
            None => false,
            Some(value) if value.as_str() == Some("literal") => true,
            Some(_) => {
                self.error(file, 1, "yivacy_code_kind_must_be_literal");
                return None;
            }
        };
        if literal_codes && !columns.iter().any(|column| column == "code") {
            self.error(file, 1, "yivacy_code_kind_literal_requires_code");
            return None;
        }
        Some(RimeHeader {
            columns,
            columns_explicit,
            literal_codes,
        })
    }

    fn parse_row<'a>(
        &mut self,
        file: &str,
        line_number: u32,
        line: &'a str,
        layout: &ColumnLayout,
        literal_codes: bool,
        (tab_parts, ws_tokens): &mut (Vec<&'a str>, Vec<&'a str>),
    ) -> bool {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            return false;
        }
        let Some(fields) = parse_rime_row(trimmed, layout, tab_parts, ws_tokens) else {
            self.error(file, line_number, "row_has_too_few_columns");
            return false;
        };
        let raw_text = fields.text;
        let text = self.to_simplified(raw_text.as_ref()).into_owned();
        if text.is_empty() {
            self.error(file, line_number, "text_is_empty");
            return false;
        }
        if !is_valid_entry_text(&text) {
            self.warn(file, line_number, "text_too_long");
            return false;
        }
        let weight = match fields.weight {
            Some("") | None => 0,
            Some(value) => match parse_weight(value) {
                Some(weight) => weight,
                None => {
                    self.warn(file, line_number, "weight_is_invalid");
                    return false;
                }
            },
        };
        let annotation = fields
            .annotation
            .map(|value| self.to_simplified(value).into_owned());
        if annotation
            .as_deref()
            .is_some_and(|value| !is_valid_entry_text(value))
        {
            self.warn(file, line_number, "annotation_too_long");
            return false;
        }

        let target = RowTarget {
            file,
            line_number,
            weight,
            annotation: annotation.as_deref(),
        };
        match fields.code {
            Some(raw_code) => self.push_explicit_code_row(
                target,
                literal_codes,
                raw_text.as_ref(),
                &text,
                raw_code.as_ref(),
            ),
            None => self.push_auto_pinyin_row(target, raw_text.as_ref(), &text),
        }
    }

    fn push_explicit_code_row(
        &mut self,
        target: RowTarget<'_>,
        literal_codes: bool,
        raw_text: &str,
        text: &str,
        raw_code: &str,
    ) -> bool {
        match explicit_entry(literal_codes, text, raw_code, target.weight) {
            Ok(entry) => {
                self.push_entry(target, entry);
                true
            }
            Err(RowIssue::Empty) if !literal_codes => {
                self.push_auto_pinyin_row(target, raw_text, text)
            }
            Err(RowIssue::Empty) => {
                self.warn(target.file, target.line_number, "code_is_empty");
                false
            }
            Err(RowIssue::TooLong) => {
                self.warn(target.file, target.line_number, "code_too_long");
                false
            }
            Err(RowIssue::UnsupportedCode) => {
                self.warn(
                    target.file,
                    target.line_number,
                    "code_contains_unsupported_chars",
                );
                false
            }
        }
    }

    fn push_auto_pinyin_row(&mut self, target: RowTarget<'_>, raw_text: &str, text: &str) -> bool {
        let plan = match self.plan_auto_pinyin(raw_text) {
            Ok(plan) => plan,
            Err(diagnostic) => {
                self.warn(target.file, target.line_number, diagnostic);
                return false;
            }
        };
        let Some(entries) = plan.entries(text, target.weight) else {
            self.warn(target.file, target.line_number, "code_too_long");
            return false;
        };
        for entry in entries {
            self.push_entry(target, entry);
        }
        true
    }

    fn push_entry(&mut self, target: RowTarget<'_>, mut entry: DictionaryEntry) {
        if let Some(annotation) = target.annotation {
            entry = entry.with_annotation(annotation);
        }
        match self.builder.push_normalized(entry) {
            Ok(DictionaryInsertOutcome::DuplicateMerged) => {
                self.warn(target.file, target.line_number, "duplicate_merged_max");
            }
            Ok(DictionaryInsertOutcome::Inserted | DictionaryInsertOutcome::Skipped) => {}
            Err(error) => {
                self.error(
                    target.file,
                    target.line_number,
                    format!("dictionary_entry_rejected_{}", error.code().as_u32()),
                );
            }
        }
    }
}

enum RowIssue {
    Empty,
    TooLong,
    UnsupportedCode,
}

fn explicit_entry(
    literal_codes: bool,
    text: &str,
    raw_code: &str,
    weight: i32,
) -> Result<DictionaryEntry, RowIssue> {
    let normalized_raw_code: String = if literal_codes {
        raw_code.chars().map(normalize_code_char).collect()
    } else {
        normalize_pinyin_source_code(raw_code)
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
        (tokens, Cow::Owned(joined))
    } else {
        (Vec::new(), Cow::Borrowed(normalized_raw_code.as_str()))
    };
    if raw_joined.is_empty() {
        return Err(RowIssue::Empty);
    }
    if raw_joined.chars().count() > MAX_CODE_LENGTH {
        return Err(RowIssue::TooLong);
    }
    if !raw_joined.bytes().all(|byte| byte.is_ascii_lowercase()) {
        return Err(RowIssue::UnsupportedCode);
    }
    let syllables = if literal_codes {
        None
    } else if has_explicit_boundaries {
        let canonical: Vec<String> = raw_tokens
            .iter()
            .map(|token| canonicalize_syllable(token))
            .collect();
        if canonical.iter().any(|token| is_pinyin_syllable(token)) {
            return Ok(DictionaryEntry::from_canonical_syllables(
                text, canonical, weight,
            ));
        }
        None
    } else if !text.is_ascii() {
        infer_reading(text, &flatten_code(&raw_joined))
    } else {
        None
    };
    Ok(match syllables {
        Some(syllables) => DictionaryEntry::from_canonical_syllables(text, syllables, weight),
        None => DictionaryEntry::from_literal_code(text, raw_joined.into_owned(), weight),
    })
}

/// Infers one deterministic reading for an unseparated source code.
///
/// A path whose syllable count matches the text length and whose syllables
/// match the per-character polyphone table is preferred. This distinguishes
/// `西安` (`xi` + `an`) from the single syllable `xian`.
fn infer_reading(text: &str, code: &str) -> Option<Vec<String>> {
    let char_count = text.chars().count();
    let paths = split_pinyin_paths(code);
    if char_count > 1
        && let Some(path) = paths
            .iter()
            .find(|path| path.len() == char_count && matches_char_readings(text, path))
            .or_else(|| paths.iter().find(|path| path.len() == char_count))
    {
        return Some(path.clone());
    }
    paths.into_iter().next()
}

fn matches_char_readings(text: &str, path: &[String]) -> bool {
    let chars: Vec<char> = text.chars().collect();
    chars.len() == path.len()
        && chars.iter().zip(path).all(|(&ch, syllable)| {
            ch.to_pinyin_multi().is_some_and(|multi| {
                multi.into_iter().any(|reading| {
                    let plain = reading.plain().replace('ü', "v");
                    plain == *syllable
                })
            })
        })
}

impl BuildState {
    fn plan_auto_pinyin(&self, raw_text: &str) -> Result<AutoPinyinPlan, &'static str> {
        let mut ascii_run = String::new();
        let mut has_hanzi = false;
        let mut erased_only = false;
        let mut choices: Vec<Vec<String>> = Vec::new();

        for ch in raw_text.chars() {
            if ch.is_ascii_alphabetic() {
                ascii_run.push(ch.to_ascii_lowercase());
                continue;
            }
            if !ascii_run.is_empty() {
                choices.push(vec![std::mem::take(&mut ascii_run)]);
            }
            if ch.is_ascii() {
                return Err("code_contains_unsupported_chars");
            }
            match self.lookup_char_syllables(ch) {
                CharPinyin::Syllables(syllables) => {
                    has_hanzi = true;
                    choices.push(syllables);
                }
                CharPinyin::ErasedOnly => {
                    has_hanzi = true;
                    erased_only = true;
                }
                CharPinyin::Unsupported => return Err("code_contains_unsupported_chars"),
            }
        }
        if !ascii_run.is_empty() {
            choices.push(vec![ascii_run]);
        }
        if erased_only {
            return Ok(AutoPinyinPlan::ErasedOnly);
        }
        if !has_hanzi {
            let literal: String = choices.into_iter().flatten().collect();
            return Ok(AutoPinyinPlan::LiteralAscii(literal));
        }
        Ok(AutoPinyinPlan::SyllableChoices(choices))
    }

    fn lookup_char_syllables(&self, ch: char) -> CharPinyin {
        if let Some(result) = lookup_multi_pinyin(ch) {
            return result;
        }
        // Traditional-form lookups reduce simplification homographs, while a T2s
        // fallback recovers rare Traditional variants missing from pinyin-data.
        let mut utf8 = [0u8; 4];
        let single = ch.encode_utf8(&mut utf8);
        let simplified = self.opencc.convert(single);
        let mut chars = simplified.chars();
        match (chars.next(), chars.next()) {
            (Some(simp_ch), None) if simp_ch != ch => {
                lookup_multi_pinyin(simp_ch).unwrap_or(CharPinyin::Unsupported)
            }
            _ => CharPinyin::Unsupported,
        }
    }

    fn finish<T: Default>(
        self,
        emit: impl FnOnce(DictionaryBuilder) -> Result<(T, usize), YivacyError>,
    ) -> Result<BuildReport<T>, YivacyError> {
        let (dictionary, total_rows) = if self.error_count == 0 {
            emit(self.builder)?
        } else {
            (T::default(), 0)
        };
        let warnings: Vec<ImportDiagnostic> = self
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.severity == DiagnosticSeverity::Warning)
            .cloned()
            .collect();
        let manifest = BuildManifest {
            source_digest: encode_hex(&self.digest.finalize()),
            total_rows,
            files: self.files,
            warnings,
        };
        Ok(BuildReport {
            dictionary,
            manifest,
            diagnostics: self.diagnostics,
            warning_count: self.warning_count,
            error_count: self.error_count,
        })
    }
}

#[derive(Clone, Copy)]
struct RowTarget<'a> {
    file: &'a str,
    line_number: u32,
    weight: i32,
    annotation: Option<&'a str>,
}

enum AutoPinyinPlan {
    LiteralAscii(String),
    SyllableChoices(Vec<Vec<String>>),
    ErasedOnly,
}

impl AutoPinyinPlan {
    fn entries(self, text: &str, weight: i32) -> Option<Vec<DictionaryEntry>> {
        match self {
            Self::ErasedOnly => Some(Vec::new()),
            Self::LiteralAscii(code) => (!code.is_empty() && code.len() <= MAX_CODE_LENGTH)
                .then(|| vec![DictionaryEntry::from_literal_code(text, code, weight)]),
            Self::SyllableChoices(choices) => {
                let variants = expand_syllable_choices(&choices);
                if variants.iter().any(|syllables| {
                    let code_len: usize = syllables.iter().map(String::len).sum();
                    code_len == 0 || code_len > MAX_CODE_LENGTH
                }) {
                    return None;
                }
                Some(
                    variants
                        .into_iter()
                        .map(|syllables| {
                            DictionaryEntry::from_canonical_syllables(text, syllables, weight)
                        })
                        .collect(),
                )
            }
        }
    }
}

enum CharPinyin {
    Syllables(Vec<String>),
    ErasedOnly,
    Unsupported,
}

fn lookup_multi_pinyin(ch: char) -> Option<CharPinyin> {
    let multi = ch.to_pinyin_multi()?;
    let mut syllables = Vec::with_capacity(multi.count());
    let mut saw_erased = false;
    for reading in multi.into_iter().map(Pinyin::with_tone) {
        let normalized = normalize_pinyin_source_code(reading);
        let canonical = canonicalize_syllable(&normalized);
        if is_pinyin_syllable(&canonical) {
            if !syllables.iter().any(|existing| existing == &canonical) {
                syllables.push(canonical);
            }
        } else if is_erased_spelling(&canonical) {
            saw_erased = true;
        }
    }
    if !syllables.is_empty() {
        Some(CharPinyin::Syllables(syllables))
    } else if saw_erased {
        Some(CharPinyin::ErasedOnly)
    } else {
        Some(CharPinyin::Unsupported)
    }
}

fn expand_syllable_choices(choices: &[Vec<String>]) -> Vec<Vec<String>> {
    if choices.is_empty() {
        return vec![Vec::new()];
    }

    // Each character's options are ordered by descending reading frequency.
    // Keeping the earliest prefixes retains the most likely combinations.
    let mut variants = vec![Vec::with_capacity(choices.len())];
    for options in choices {
        let mut next = Vec::with_capacity(
            variants
                .len()
                .saturating_mul(options.len())
                .min(MAX_AUTO_PINYIN_VARIANTS),
        );
        for prefix in &variants {
            for option in options {
                if next.len() == MAX_AUTO_PINYIN_VARIANTS {
                    break;
                }
                let mut row = Vec::with_capacity(choices.len());
                row.extend(prefix.iter().cloned());
                row.push(option.clone());
                next.push(row);
            }
            if next.len() == MAX_AUTO_PINYIN_VARIANTS {
                break;
            }
        }
        variants = next;
    }
    variants
}

struct ColumnLayout {
    len: usize,
    text: usize,
    code: Option<usize>,
    weight: Option<usize>,
    annotation: Option<usize>,
    trailing_annotation: bool,
    non_annotation_after_weight: usize,
    allow_omitted_code: bool,
}

impl ColumnLayout {
    fn from_header(header: &RimeHeader) -> Self {
        let columns = &header.columns;
        let text = columns
            .iter()
            .position(|column| column == "text")
            .expect("header validation requires a text column");
        let code = columns.iter().position(|column| column == "code");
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
            allow_omitted_code: !header.columns_explicit || code.is_none(),
        }
    }
}

struct ParsedRow<'a> {
    text: Cow<'a, str>,
    code: Option<Cow<'a, str>>,
    weight: Option<&'a str>,
    annotation: Option<&'a str>,
}

fn default_columns() -> Vec<String> {
    vec!["text".to_owned(), "code".to_owned(), "weight".to_owned()]
}

fn default_name(file: &str) -> String {
    file.strip_suffix(DICTIONARY_SOURCE_SUFFIX)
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
        parse_tab_row(line, layout, tab_parts)
    } else {
        parse_whitespace_row(line, layout, ws_tokens)
    }
}

fn parse_tab_row<'a>(
    line: &'a str,
    layout: &ColumnLayout,
    tab_parts: &mut Vec<&'a str>,
) -> Option<ParsedRow<'a>> {
    tab_parts.clear();
    tab_parts.extend(line.split('\t').map(str::trim));
    if layout.allow_omitted_code
        && layout.text == 0
        && layout.code == Some(1)
        && layout.weight == Some(2)
        && tab_parts.len() == 2
        && token_looks_like_weight(tab_parts[1])
    {
        return Some(ParsedRow {
            text: Cow::Borrowed(tab_parts[0]),
            code: None,
            weight: Some(tab_parts[1]),
            annotation: None,
        });
    }
    let missing = layout.len.saturating_sub(tab_parts.len());
    match (missing, layout.weight, layout.trailing_annotation) {
        (1, _, true) => tab_parts.push(""),
        (1, Some(weight_index), false)
            if layout.allow_omitted_code
                && layout.code == Some(layout.len - 1)
                && tab_parts
                    .get(weight_index)
                    .is_some_and(|weight| token_looks_like_weight(weight)) =>
        {
            tab_parts.push("");
        }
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
    Some(ParsedRow {
        text: Cow::Borrowed(tab_parts[layout.text]),
        code: layout
            .code
            .map(|code_index| Cow::Borrowed(tab_parts[code_index])),
        weight: layout.weight.and_then(|i| tab_parts.get(i).copied()),
        annotation: layout
            .annotation
            .or_else(|| (layout.len < tab_parts.len()).then_some(layout.len))
            .and_then(|i| tab_parts.get(i).copied())
            .filter(|value| !value.is_empty()),
    })
}

fn parse_whitespace_row<'a>(
    line: &'a str,
    layout: &ColumnLayout,
    ws_tokens: &mut Vec<&'a str>,
) -> Option<ParsedRow<'a>> {
    ws_tokens.clear();
    ws_tokens.extend(line.split_whitespace());
    let anchor_index = layout.code.unwrap_or(layout.text);
    let weight_token_index = layout.weight.and_then(|index| {
        if layout.code.is_none() && ws_tokens.len() < 2 {
            return None;
        }
        let token_index = if index < anchor_index {
            Some(index)
        } else {
            ws_tokens
                .len()
                .checked_sub(1 + layout.non_annotation_after_weight)
        }?;
        token_looks_like_weight(ws_tokens.get(token_index)?).then_some(token_index)
    });
    let value_count = ws_tokens.len() - usize::from(weight_token_index.is_some());

    let mut values = ws_tokens
        .iter()
        .enumerate()
        .filter(|(index, _)| Some(*index) != weight_token_index)
        .map(|(_, token)| *token);

    let Some(code_index) = layout.code else {
        if value_count == 0 {
            return None;
        }
        return Some(ParsedRow {
            text: join_tokens(values, value_count),
            code: None,
            weight: weight_token_index.map(|index| ws_tokens[index]),
            annotation: None,
        });
    };

    if value_count == 1 && layout.allow_omitted_code {
        return Some(ParsedRow {
            text: Cow::Borrowed(values.next()?),
            code: None,
            weight: weight_token_index.map(|index| ws_tokens[index]),
            annotation: None,
        });
    }
    if value_count < 2 {
        return None;
    }

    let (text, code) = if layout.text < code_index {
        let text = values.next()?;
        let code = join_tokens(values, value_count - 1);
        (text, code)
    } else {
        let code = join_tokens(values.by_ref().take(value_count - 1), value_count - 1);
        let text = values.next()?;
        (text, code)
    };
    Some(ParsedRow {
        text: Cow::Borrowed(text),
        code: Some(code),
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
mod tests {
    include!("tests.rs");
    yivacy_tests!(compiler);
}
