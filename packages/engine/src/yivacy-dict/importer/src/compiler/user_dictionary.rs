//! Source-file conversion for permanent user dictionary rows.

use super::{
    explicit_entry, parse_rime_row, parse_weight, scan_yaml_header, BuildState, ColumnLayout,
    DictionaryEntry, MAX_CODE_LENGTH,
};
use std::borrow::Cow;
use std::fmt::Write;
use yivacy_rules::{UserDictionaryImportBatch, UserDictionaryTransferRow};
use yivacy_types::{is_valid_entry_text, ErrorCode, YivacyError};

/// Parses a Rime dictionary and counts unsupported rows without discarding valid entries.
pub fn parse_user_dictionary(bytes: &[u8]) -> Result<UserDictionaryImportBatch, YivacyError> {
    let contents = std::str::from_utf8(bytes).map_err(|_| parse_error())?;
    let contents = contents.strip_prefix('\u{feff}').unwrap_or(contents);
    let (header, _, rows) = scan_yaml_header(contents);
    if header
        .lines()
        .last()
        .is_none_or(|line| line.trim() != "...")
    {
        return Err(parse_error());
    }
    let value = serde_yaml::from_str(header).map_err(|_| parse_error())?;
    let mut parser = BuildState::default();
    let header = parser
        .parse_header(&value, "", &mut None)
        .ok_or_else(parse_error)?;
    if parser.error_count != 0 {
        return Err(parse_error());
    }

    let mut layout = ColumnLayout::from_header(&header);
    layout.allow_omitted_code = true;
    let mut tab_parts = Vec::new();
    let mut ws_tokens = Vec::new();
    let mut batch = UserDictionaryImportBatch {
        entries: Vec::new(),
        unsupported: 0,
    };
    for line in rows
        .lines()
        .filter(|line| !line.trim().is_empty() && !line.trim_start().starts_with('#'))
    {
        let parsed = parse_rime_row(line, &layout, &mut tab_parts, &mut ws_tokens);
        let entries = parsed.and_then(|fields| {
            let text = fields.text.as_ref();
            if header.literal_codes || !representable_text(text) {
                return None;
            }
            let weight = match fields.weight {
                None | Some("") => 1,
                Some(weight) => parse_weight(weight)?,
            };
            match fields.code.as_deref().filter(|code| !code.is_empty()) {
                Some(code) => Some(vec![explicit_entry(false, text, code, weight).ok()?]),
                None => parser.plan_auto_pinyin(text).ok()?.entries(text, weight),
            }
        });
        let start = batch.entries.len();
        if let Some(entries) = entries {
            batch
                .entries
                .extend(entries.into_iter().filter_map(transfer_row));
        }
        if batch.entries.len() == start {
            batch.unsupported += 1;
        }
    }
    Ok(batch)
}

fn parse_error() -> YivacyError {
    YivacyError::new(ErrorCode::Parse)
}

fn representable_text(text: &str) -> bool {
    is_valid_entry_text(text)
        && text == text.trim()
        && !text.starts_with('#')
        && !text.chars().any(char::is_control)
}

fn transfer_row(entry: DictionaryEntry) -> Option<UserDictionaryTransferRow> {
    // The learned overlay indexes readings. A literal dictionary shortcut has no reading.
    (!entry.syllables.is_empty()).then_some(UserDictionaryTransferRow {
        code: entry.code,
        text: entry.text,
        reading: entry.syllables,
        weight: i64::from(entry.weight),
    })
}

/// Renders the permanent dictionary with its stored frequencies and reports skipped entries.
pub fn render_user_dictionary(mut entries: Vec<UserDictionaryTransferRow>) -> (String, u64) {
    let mut document = String::from(
        "---\nname: yivacy_user\nversion: \"1.0\"\nsort: original\ncolumns: [text, code, weight]\n...\n",
    );
    entries.sort_by(|left, right| (&left.code, &left.text).cmp(&(&right.code, &right.text)));
    let mut skipped = 0;
    for row in entries {
        if !representable_text(&row.text) || row.code.is_empty() || row.code.len() > MAX_CODE_LENGTH
        {
            skipped += 1;
            continue;
        }
        let code: Cow<'_, str> = if row
            .reading
            .iter()
            .flat_map(|part| part.bytes())
            .eq(row.code.bytes())
        {
            Cow::Owned(row.reading.join(" "))
        } else {
            Cow::Borrowed(&row.code)
        };
        // A standalone dictionary row must restore the same key through the importer.
        let Ok(entry) = explicit_entry(false, &row.text, &code, 0) else {
            skipped += 1;
            continue;
        };
        if entry.code != row.code || entry.syllables.is_empty() {
            skipped += 1;
            continue;
        }
        writeln!(document, "{}\t{code}\t{}", row.text, row.weight)
            .expect("writing to a string is infallible");
    }
    (document, skipped)
}

#[cfg(test)]
mod tests {
    crate::compiler::tests::yivacy_tests!(user_dictionary);
}
