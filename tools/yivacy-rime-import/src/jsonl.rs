//! JSONL dictionary rows used by CLI fixtures and legacy imports.

use yivacy_dict::{DictionaryEntry, MemoryDictionary};
use yivacy_pinyin::{flatten_code, infer_reading, is_pinyin_syllable, strip_code_separators};
use yivacy_types::{ErrorCode, YivacyError, MAX_COMMIT_UTF16};

/// Decodes the JSONL dictionary row format without constructing lookup indexes.
///
/// Rows may omit `syllables`; syllable boundaries then use the same deterministic
/// inference as the Rime importer.
pub fn decode_jsonl_entries(contents: &str) -> Result<Vec<DictionaryEntry>, YivacyError> {
    let mut entries = Vec::new();
    for line in contents.lines().filter(|line| !line.trim().is_empty()) {
        let value: serde_json::Value =
            serde_json::from_str(line).map_err(|_| YivacyError::new(ErrorCode::Parse))?;
        let text = value
            .get("text")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| YivacyError::new(ErrorCode::Parse))?;
        if text.encode_utf16().count() > MAX_COMMIT_UTF16 {
            return Err(YivacyError::new(ErrorCode::Parse));
        }
        let code = value
            .get("code")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| YivacyError::new(ErrorCode::Parse))?;
        let weight = value
            .get("weight")
            .and_then(serde_json::Value::as_i64)
            .filter(|weight| (0..=i64::from(i32::MAX)).contains(weight))
            .ok_or_else(|| YivacyError::new(ErrorCode::Parse))? as i32;
        let entry = match value.get("syllables") {
            Some(serde_json::Value::Null) => DictionaryEntry::from_literal_code(text, code, weight),
            Some(syllables) => {
                let syllables = syllables
                    .as_array()
                    .and_then(|values| {
                        values
                            .iter()
                            .map(serde_json::Value::as_str)
                            .collect::<Option<Vec<_>>>()
                    })
                    .ok_or_else(|| YivacyError::new(ErrorCode::Parse))?;
                if syllables.is_empty()
                    || syllables
                        .iter()
                        .any(|syllable| !is_pinyin_syllable(&flatten_code(syllable)))
                {
                    return Err(YivacyError::new(ErrorCode::Parse));
                }
                let entry = DictionaryEntry::from_syllables(text, syllables, weight);
                if !code_matches_authoritative_reading(code, &entry.syllables) {
                    return Err(YivacyError::new(ErrorCode::Parse));
                }
                entry
            }
            None => {
                let code = flatten_code(code);
                match infer_reading(text, &code) {
                    Some(syllables) => DictionaryEntry::from_syllables(text, syllables, weight),
                    None => DictionaryEntry::from_literal_code(text, code, weight),
                }
            }
        };
        entries.push(entry);
    }
    Ok(entries)
}

/// Serializes every dictionary row to the JSONL import format.
pub fn dictionary_to_jsonl(dictionary: &MemoryDictionary) -> String {
    use std::fmt::Write;

    let mut output = String::new();
    for entry in dictionary.entries() {
        let text = serde_json::to_string(entry.text()).expect("a Rust string is valid JSON");
        let code = serde_json::to_string(entry.code()).expect("a Rust string is valid JSON");
        if entry.reading_is_authoritative() {
            let syllables: Vec<String> = entry.syllables().map(str::to_owned).collect();
            let syllables = serde_json::to_string(&syllables).expect("syllables are valid JSON");
            writeln!(
                output,
                "{{\"text\":{text},\"code\":{code},\"syllables\":{syllables},\"weight\":{}}}",
                entry.weight()
            )
            .expect("writing to a String cannot fail");
        } else {
            writeln!(
                output,
                "{{\"text\":{text},\"code\":{code},\"syllables\":null,\"weight\":{}}}",
                entry.weight()
            )
            .expect("writing to a String cannot fail");
        }
    }
    output
}

/// Builds a dictionary from JSONL rows.
pub fn dictionary_from_jsonl(contents: &str) -> Result<MemoryDictionary, YivacyError> {
    MemoryDictionary::try_new(decode_jsonl_entries(contents)?)
}

fn code_matches_authoritative_reading(code: &str, syllables: &[String]) -> bool {
    if code.chars().any(|ch| ch.is_whitespace() || ch == '\'') {
        let source_syllables: Vec<_> = code
            .split(|ch: char| ch.is_whitespace() || ch == '\'')
            .map(str::trim)
            .collect();
        !source_syllables.iter().any(|syllable| syllable.is_empty())
            && source_syllables.len() == syllables.len()
            && source_syllables
                .iter()
                .zip(syllables)
                .all(|(source, expected)| flatten_code(source) == *expected)
    } else {
        strip_code_separators(code) == syllables.concat()
    }
}
