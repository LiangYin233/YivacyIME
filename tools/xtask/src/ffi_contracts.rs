use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::path::Path;

const FFI_HEADER: &str = "engine/ffi/include/yivacy_ffi.h";
const FFI_SRC_DIR: &str = "engine/ffi/src";
const FFI_LIB_RS: &str = "engine/ffi/src/lib.rs";
const ERROR_CODE_RS: &str = "engine/crates/rules/src/error.rs";

/// Verifies that `engine/ffi/include/yivacy_ffi.h` stays in sync with the Rust C ABI surface.
pub(super) fn check(root: &Path) -> Result<(), String> {
    let header = read_text(&root.join(FFI_HEADER))?;
    let error_code_rs = strip_comments(&read_text(&root.join(ERROR_CODE_RS))?);
    let ffi_sources = read_ffi_sources(&root.join(FFI_SRC_DIR))?;
    let stripped_sources: Vec<(&str, String)> = ffi_sources
        .iter()
        .map(|(name, text)| (name.as_str(), strip_comments(text)))
        .collect();
    let lib_rs = stripped_sources
        .iter()
        .find(|(name, _)| *name == "lib.rs")
        .map(|(_, text)| text.as_str())
        .ok_or_else(|| format!("missing {FFI_LIB_RS} in {FFI_SRC_DIR}"))?;
    let source_refs: Vec<(&str, &str)> = stripped_sources
        .iter()
        .map(|(name, text)| (*name, text.as_str()))
        .collect();

    let c_header = parse_c_header(&header)?;
    compare_maps(
        "FFI constant",
        &parse_rust_constants_clean(lib_rs, &error_code_rs)?,
        &c_header.constants,
    )?;
    compare_maps(
        "FFI function (arity)",
        &parse_rust_functions_clean(&source_refs)?,
        &c_header.functions,
    )?;
    let (rust_opaque, rust_structs) = parse_rust_types_clean(&source_refs)?;
    compare_sets("FFI opaque handle", &rust_opaque, &c_header.opaque)?;
    compare_maps(
        "FFI #[repr(C)] struct fields",
        &rust_structs,
        &c_header.structs,
    )
}

fn read_text(path: &Path) -> Result<String, String> {
    std::fs::read_to_string(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))
}

fn read_ffi_sources(dir: &Path) -> Result<Vec<(String, String)>, String> {
    let mut entries = Vec::new();
    for entry in std::fs::read_dir(dir)
        .map_err(|error| format!("could not read {}: {error}", dir.display()))?
    {
        let path = entry
            .map_err(|error| format!("could not read FFI source entry: {error}"))?
            .path();
        if path.extension().is_none_or(|ext| ext != "rs") {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if name == "tests.rs" {
            continue;
        }
        entries.push((name.to_owned(), read_text(&path)?));
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(entries)
}

#[cfg(test)]
fn check_constants(lib_rs: &str, error_codes_rs: &str, header: &str) -> Result<(), String> {
    let rust =
        parse_rust_constants_clean(&strip_comments(lib_rs), &strip_comments(error_codes_rs))?;
    let c = parse_c_header(header)?;
    compare_maps("FFI constant", &rust, &c.constants)
}

#[cfg(test)]
fn check_functions(sources: &[(&str, &str)], header: &str) -> Result<(), String> {
    let stripped: Vec<(&str, String)> = sources
        .iter()
        .map(|&(name, text)| (name, strip_comments(text)))
        .collect();
    let refs: Vec<(&str, &str)> = stripped.iter().map(|(n, s)| (*n, s.as_str())).collect();
    let rust = parse_rust_functions_clean(&refs)?;
    let c = parse_c_header(header)?;
    compare_maps("FFI function (arity)", &rust, &c.functions)
}

#[cfg(test)]
fn check_types(sources: &[(&str, &str)], header: &str) -> Result<(), String> {
    let stripped: Vec<(&str, String)> = sources
        .iter()
        .map(|&(name, text)| (name, strip_comments(text)))
        .collect();
    let refs: Vec<(&str, &str)> = stripped.iter().map(|(n, s)| (*n, s.as_str())).collect();
    let (rust_opaque, rust_structs) = parse_rust_types_clean(&refs)?;
    let c = parse_c_header(header)?;
    compare_sets("FFI opaque handle", &rust_opaque, &c.opaque)?;
    compare_maps("FFI #[repr(C)] struct fields", &rust_structs, &c.structs)
}

fn compare_sets(label: &str, rust: &BTreeSet<String>, c: &BTreeSet<String>) -> Result<(), String> {
    let mut diffs = Vec::new();
    for missing in rust.difference(c) {
        diffs.push(format!("missing in {FFI_HEADER}: {missing}"));
    }
    for extra in c.difference(rust) {
        diffs.push(format!("extra in {FFI_HEADER}: {extra}"));
    }
    if diffs.is_empty() {
        Ok(())
    } else {
        Err(format!("{label} drift:\n  {}", diffs.join("\n  ")))
    }
}

fn compare_maps<V: Eq + Debug>(
    label: &str,
    rust: &BTreeMap<String, V>,
    c: &BTreeMap<String, V>,
) -> Result<(), String> {
    let mut diffs = Vec::new();
    for (name, rust_val) in rust {
        match c.get(name) {
            None => diffs.push(format!(
                "missing in {FFI_HEADER}: {name} (Rust: {rust_val:?})"
            )),
            Some(c_val) if c_val != rust_val => diffs.push(format!(
                "mismatch for {name}: Rust={rust_val:?}, {FFI_HEADER}={c_val:?}"
            )),
            Some(_) => {}
        }
    }
    for (name, c_val) in c {
        if !rust.contains_key(name) {
            diffs.push(format!("extra in {FFI_HEADER}: {name} (C: {c_val:?})"));
        }
    }
    if diffs.is_empty() {
        Ok(())
    } else {
        Err(format!("{label} drift:\n  {}", diffs.join("\n  ")))
    }
}

/// Returns the byte index immediately past the closing quote of a string literal starting at `start`.
fn skip_string_literal(source: &str, start: usize) -> usize {
    let bytes = source.as_bytes();
    let mut i = start + 1;
    while i < bytes.len() {
        let ch = source[i..].chars().next().expect("valid UTF-8");
        i += ch.len_utf8();
        if ch == '\\' && i < bytes.len() {
            let escaped = source[i..].chars().next().expect("valid UTF-8");
            i += escaped.len_utf8();
        } else if ch == '"' {
            break;
        }
    }
    i
}

/// Returns the byte index immediately past a raw string literal (`r"..."`, `r#"..."#`, `br#"..."#`, `cr#"..."#`).
fn skip_raw_string_literal(source: &str, start: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    if start > 0 && (bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_') {
        return None;
    }
    let mut i = start;
    if matches!(bytes[i], b'b' | b'c') && i + 1 < bytes.len() && bytes[i + 1] == b'r' {
        i += 2;
    } else if bytes[i] == b'r' {
        i += 1;
    } else {
        return None;
    }
    let mut hashes = 0usize;
    while i < bytes.len() && bytes[i] == b'#' {
        hashes += 1;
        i += 1;
    }
    if i >= bytes.len() || bytes[i] != b'"' {
        return None;
    }
    i += 1;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let mut matched = 0usize;
            while matched < hashes
                && i + 1 + matched < bytes.len()
                && bytes[i + 1 + matched] == b'#'
            {
                matched += 1;
            }
            if matched == hashes {
                return Some(i + 1 + hashes);
            }
        }
        i += 1;
    }
    Some(bytes.len())
}

/// Returns the byte index immediately past a Rust character or byte literal (ignoring lifetimes).
fn skip_char_literal(source: &str, start: usize) -> Option<usize> {
    let bytes = source.as_bytes();
    let quote = if bytes[start] == b'b'
        && start + 1 < bytes.len()
        && bytes[start + 1] == b'\''
        && (start == 0 || !(bytes[start - 1].is_ascii_alphanumeric() || bytes[start - 1] == b'_'))
    {
        start + 1
    } else if bytes[start] == b'\'' {
        start
    } else {
        return None;
    };
    let mut i = quote + 1;
    if i >= bytes.len() || bytes[i] == b'\n' {
        return None;
    }
    if bytes[i] == b'\\' {
        i += 1;
        if i >= bytes.len() {
            return None;
        }
        let escaped = source[i..].chars().next()?;
        i += escaped.len_utf8();
        while i < bytes.len() && bytes[i] != b'\'' && bytes[i] != b'\n' {
            let ch = source[i..].chars().next()?;
            i += ch.len_utf8();
        }
    } else {
        let ch = source[i..].chars().next()?;
        if ch == '\'' {
            return None;
        }
        i += ch.len_utf8();
    }
    (i < bytes.len() && bytes[i] == b'\'').then_some(i + 1)
}

/// Returns the byte index immediately past a Rust string, raw string, or char/byte literal at `start`.
fn skip_rust_literal(source: &str, start: usize) -> Option<usize> {
    if let Some(end) = skip_raw_string_literal(source, start) {
        return Some(end);
    }
    if source.as_bytes()[start] == b'"' {
        return Some(skip_string_literal(source, start));
    }
    skip_char_literal(source, start)
}

/// Strips `// ...` and `/* ... */` comments while preserving newlines and string literals.
pub(super) fn strip_comments(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    while i < bytes.len() {
        if let Some(end) = skip_rust_literal(source, i) {
            out.push_str(&source[i..end]);
            i = end;
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            i = (i + 2).min(bytes.len());
            continue;
        }
        let ch = source[i..].chars().next().expect("valid UTF-8");
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn strip_preprocessor_lines(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    for line in source.lines() {
        if !line.trim_start().starts_with('#') {
            out.push_str(line);
        }
        out.push('\n');
    }
    out
}

fn find_matching_delim(s: &str, open_idx: usize, open: char, close: char) -> Result<usize, String> {
    let mut depth = 0usize;
    for (offset, ch) in s[open_idx..].char_indices() {
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth -= 1;
            if depth == 0 {
                return Ok(open_idx + offset);
            }
        }
    }
    Err(format!("unclosed '{open}' in FFI contract source"))
}

fn is_ident_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_'
}

fn is_word_boundary(bytes: &[u8], idx: usize) -> bool {
    idx == 0 || !is_ident_char(bytes[idx - 1])
}

fn parse_u32_atom(atom: &str) -> Result<u32, String> {
    let cleaned = atom.trim().trim_end_matches(['u', 'U']).replace('_', "");
    cleaned
        .parse::<u32>()
        .map_err(|error| format!("invalid u32 constant expression '{atom}': {error}"))
}

fn eval_u32_expr(expr: &str) -> Result<u32, String> {
    let expr = expr.trim();
    if let Some((lhs, rhs)) = expr.split_once("<<") {
        let lhs = parse_u32_atom(lhs)?;
        let rhs = parse_u32_atom(rhs)?;
        lhs.checked_shl(rhs)
            .ok_or_else(|| format!("shift overflow in constant expression '{expr}'"))
    } else {
        parse_u32_atom(expr)
    }
}

fn pascal_to_screaming_snake(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    let chars: Vec<char> = name.chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        if ch.is_ascii_uppercase() && i > 0 {
            let prev = chars[i - 1];
            let next_lower = chars.get(i + 1).is_some_and(char::is_ascii_lowercase);
            if prev.is_ascii_lowercase() || prev.is_ascii_digit() || next_lower {
                out.push('_');
            }
        }
        out.push(ch.to_ascii_uppercase());
    }
    out
}

type ParsedTypes = (BTreeSet<String>, BTreeMap<String, Vec<String>>);

fn insert_unique<V: Eq + Debug>(
    map: &mut BTreeMap<String, V>,
    key: String,
    value: V,
    kind: &str,
) -> Result<(), String> {
    if let Some(existing) = map.insert(key.clone(), value)
        && existing != map[&key]
    {
        return Err(format!(
            "conflicting duplicate {kind} '{key}': {existing:?} vs {:?}",
            map[&key]
        ));
    }
    Ok(())
}

fn parse_rust_constants_clean(
    clean_lib: &str,
    clean_error_codes: &str,
) -> Result<BTreeMap<String, u32>, String> {
    let mut constants = BTreeMap::new();
    let mut rest = clean_lib;
    while let Some(pos) = rest.find("pub const ") {
        let after_kw = &rest[pos + "pub const ".len()..];
        let Some(semi) = after_kw.find(';') else {
            return Err(format!("unterminated `pub const` in {FFI_LIB_RS}"));
        };
        let decl = &after_kw[..semi];
        if let Some((lhs, rhs)) = decl.split_once('=')
            && let Some((name, ty)) = lhs.split_once(':')
        {
            let name = name.trim();
            if name.starts_with("YIVACY_") && ty.trim() == "u32" {
                insert_unique(
                    &mut constants,
                    name.to_owned(),
                    eval_u32_expr(rhs)?,
                    "constant",
                )?;
            }
        }
        rest = &after_kw[semi + 1..];
    }

    let enum_pos = clean_error_codes
        .find("pub enum ErrorCode")
        .ok_or_else(|| format!("could not find `pub enum ErrorCode` in {ERROR_CODE_RS}"))?;
    let brace_rel = clean_error_codes[enum_pos..]
        .find('{')
        .ok_or_else(|| format!("could not find `ErrorCode` body in {ERROR_CODE_RS}"))?;
    let open = enum_pos + brace_rel;
    let close = find_matching_delim(clean_error_codes, open, '{', '}')?;
    let body = &clean_error_codes[open + 1..close];
    for entry in body.split(',') {
        let entry = strip_leading_attrs(entry).trim();
        if entry.is_empty() {
            continue;
        }
        let Some((variant, value)) = entry.split_once('=') else {
            return Err(format!(
                "ErrorCode variant '{entry}' in {ERROR_CODE_RS} lacks explicit discriminant"
            ));
        };
        let variant = variant.trim();
        let name = format!("YIVACY_ERR_{}", pascal_to_screaming_snake(variant));
        insert_unique(&mut constants, name, eval_u32_expr(value)?, "constant")?;
    }

    Ok(constants)
}

#[derive(Default)]
struct CHeader {
    constants: BTreeMap<String, u32>,
    functions: BTreeMap<String, usize>,
    opaque: BTreeSet<String>,
    structs: BTreeMap<String, Vec<String>>,
}

fn parse_c_header(header: &str) -> Result<CHeader, String> {
    let clean = strip_preprocessor_lines(&strip_comments(header));
    let bytes = clean.as_bytes();
    let mut parsed = CHeader::default();
    let mut i = 0;

    while i < bytes.len() {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        if bytes[i] == b'}' {
            i += 1;
            continue;
        }
        let rest = &clean[i..];
        if let Some(after_extern) = rest.strip_prefix("extern \"C\"") {
            let trimmed = after_extern.trim_start();
            if trimmed.starts_with('{') {
                i += rest.len() - trimmed.len() + 1;
                continue;
            }
        }
        let stmt_end = skip_c_statement(&clean, i)?;
        let stmt = clean[i..stmt_end].trim();
        let stmt_body = stmt.strip_suffix(';').unwrap_or(stmt);

        if let Some(after_enum) = stmt_body.strip_prefix("enum")
            && after_enum
                .as_bytes()
                .first()
                .is_none_or(|b| !is_ident_char(*b))
        {
            if let Some(open_rel) = after_enum.find('{') {
                let close_rel = find_matching_delim(after_enum, open_rel, '{', '}')?;
                for entry in after_enum[open_rel + 1..close_rel].split(',') {
                    let entry = entry.trim();
                    if entry.is_empty() {
                        continue;
                    }
                    let Some((name, value)) = entry.split_once('=') else {
                        return Err(format!(
                            "enum entry '{entry}' in {FFI_HEADER} lacks explicit value"
                        ));
                    };
                    insert_unique(
                        &mut parsed.constants,
                        name.trim().to_owned(),
                        eval_u32_expr(value)?,
                        "constant",
                    )?;
                }
            }
        } else if let Some(after_typedef) = stmt_body.strip_prefix("typedef struct ") {
            let trimmed = after_typedef.trim_start();
            let tag = read_ident(trimmed);
            let after_tag = trimmed[tag.len()..].trim_start();
            if after_tag.starts_with('{') {
                let close_rel = find_matching_delim(after_tag, 0, '{', '}')?;
                let alias = after_tag[close_rel + 1..].trim();
                if alias.starts_with("Yivacy") {
                    let fields = parse_c_struct_fields(&after_tag[1..close_rel]);
                    insert_unique(&mut parsed.structs, alias.to_owned(), fields, "struct")?;
                }
            } else {
                let alias = after_tag.trim();
                if alias.starts_with("Yivacy") {
                    parsed.opaque.insert(alias.to_owned());
                }
            }
        } else if !stmt_body.starts_with("typedef")
            && let Some(open_rel) = stmt_body.find('(')
        {
            let name = trailing_ident(&stmt_body[..open_rel]);
            if name.starts_with("yivacy_") {
                let close_rel = find_matching_delim(stmt_body, open_rel, '(', ')')?;
                let arity = count_params(&stmt_body[open_rel + 1..close_rel], true);
                insert_unique(&mut parsed.functions, name.to_owned(), arity, "function")?;
            }
        }
        i = stmt_end;
    }

    Ok(parsed)
}

fn strip_leading_attrs(mut text: &str) -> &str {
    loop {
        text = text.trim_start();
        if !text.starts_with("#[") {
            return text;
        }
        let Ok(close) = find_matching_delim(text, 1, '[', ']') else {
            return text;
        };
        text = &text[close + 1..];
    }
}

fn count_params(params: &str, c_mode: bool) -> usize {
    let trimmed = params.trim();
    if trimmed.is_empty() || (c_mode && trimmed == "void") {
        return 0;
    }
    let mut count = 0usize;
    let mut depth = 0usize;
    let mut start = 0usize;
    for (idx, ch) in trimmed.char_indices() {
        match ch {
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                if !trimmed[start..idx].trim().is_empty() {
                    count += 1;
                }
                start = idx + 1;
            }
            _ => {}
        }
    }
    if !trimmed[start..].trim().is_empty() {
        count += 1;
    }
    count
}

fn read_ident(text: &str) -> &str {
    let end = text
        .bytes()
        .position(|b| !is_ident_char(b))
        .unwrap_or(text.len());
    &text[..end]
}

fn parse_rust_functions_clean(sources: &[(&str, &str)]) -> Result<BTreeMap<String, usize>, String> {
    let mut functions = BTreeMap::new();
    for &(_file, clean) in sources {
        let bytes = clean.as_bytes();

        let mut cursor = 0;
        while let Some(rel) = clean[cursor..].find("extern \"C\" fn") {
            let start = cursor + rel;
            let after_kw = start + "extern \"C\" fn".len();
            cursor = after_kw;
            if !is_word_boundary(bytes, start) {
                continue;
            }
            let prefix = clean[..start].trim_end();
            let before_unsafe = prefix
                .strip_suffix("unsafe")
                .filter(|s| s.as_bytes().last().is_none_or(|b| !is_ident_char(*b)))
                .map_or(prefix, str::trim_end);
            let is_pub = before_unsafe
                .strip_suffix("pub")
                .is_some_and(|s| s.as_bytes().last().is_none_or(|b| !is_ident_char(*b)));
            if !is_pub {
                continue;
            }
            let after = clean[after_kw..].trim_start();
            let name = read_ident(after);
            if !name.starts_with("yivacy_") {
                continue;
            }
            let rest = after[name.len()..].trim_start();
            if !rest.starts_with('(') {
                continue;
            }
            let open_offset = after_kw
                + (clean[after_kw..].len() - after.len())
                + name.len()
                + (after[name.len()..].len() - rest.len());
            let close = find_matching_delim(clean, open_offset, '(', ')')?;
            let arity = count_params(&clean[open_offset + 1..close], false);
            insert_unique(&mut functions, name.to_owned(), arity, "function")?;
        }

        for macro_call in ["crate::ffi_view!", "crate::ffi_destroy!"] {
            let mut mcursor = 0;
            while let Some(rel) = clean[mcursor..].find(macro_call) {
                let after = mcursor + rel + macro_call.len();
                let trimmed = clean[after..].trim_start();
                let ws = clean[after..].len() - trimmed.len();
                if !trimmed.starts_with('(') {
                    mcursor = after;
                    continue;
                }
                let open = after + ws;
                let close = find_matching_delim(clean, open, '(', ')')?;
                let inner = strip_leading_attrs(&clean[open + 1..close]);
                let name = read_ident(inner);
                if name.starts_with("yivacy_") {
                    insert_unique(&mut functions, name.to_owned(), 1, "function")?;
                }
                mcursor = close + 1;
            }
        }
    }
    Ok(functions)
}

fn trailing_ident(text: &str) -> &str {
    let trimmed = text.trim_end();
    let start = trimmed
        .bytes()
        .rposition(|b| !is_ident_char(b))
        .map_or(0, |pos| pos + 1);
    &trimmed[start..]
}

fn skip_c_statement(source: &str, start: usize) -> Result<usize, String> {
    let bytes = source.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => {
                let close = find_matching_delim(source, i, '{', '}')?;
                i = close + 1;
            }
            b';' => return Ok(i + 1),
            _ => i += 1,
        }
    }
    Ok(bytes.len())
}

fn parse_rust_types_clean(sources: &[(&str, &str)]) -> Result<ParsedTypes, String> {
    let mut opaque = BTreeSet::new();
    let mut structs = BTreeMap::new();

    for &(_file, clean) in sources {
        let bytes = clean.as_bytes();
        let mut i = 0;
        let mut depth = 0usize;
        let mut repr_c = false;

        while i < bytes.len() {
            while i < bytes.len() && bytes[i].is_ascii_whitespace() {
                i += 1;
            }
            if i >= bytes.len() {
                break;
            }
            if let Some(end) = skip_rust_literal(clean, i) {
                i = end;
                continue;
            }
            if depth == 0 && clean[i..].starts_with("#[") {
                let close = find_matching_delim(clean, i + 1, '[', ']')?;
                let attr = &clean[i + 2..close];
                let compact: String = attr.chars().filter(|ch| !ch.is_whitespace()).collect();
                if compact == "repr(C)" {
                    repr_c = true;
                }
                i = close + 1;
                continue;
            }
            if depth == 0 && clean[i..].starts_with("pub struct ") && is_word_boundary(bytes, i) {
                let after = &clean[i + "pub struct ".len()..];
                let name = read_ident(after);
                let after_name = after[name.len()..].trim_start();
                if name.starts_with("Yivacy") && after_name.starts_with('{') {
                    let open = i
                        + "pub struct ".len()
                        + name.len()
                        + (after[name.len()..].len() - after_name.len());
                    let close = find_matching_delim(clean, open, '{', '}')?;
                    if repr_c {
                        let fields = parse_rust_struct_fields(&clean[open + 1..close]);
                        insert_unique(&mut structs, name.to_owned(), fields, "struct")?;
                    } else {
                        opaque.insert(name.to_owned());
                    }
                    i = close + 1;
                    repr_c = false;
                    continue;
                }
                repr_c = false;
            }

            match bytes[i] {
                b'{' => depth += 1,
                b'}' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        repr_c = false;
                    }
                }
                b';' if depth == 0 => repr_c = false,
                _ => {}
            }
            i += 1;
        }
    }

    Ok((opaque, structs))
}

fn parse_rust_struct_fields(body: &str) -> Vec<String> {
    let mut fields = Vec::new();
    for entry in body.split(',') {
        let entry = strip_leading_attrs(entry).trim();
        let Some(after_pub) = entry.strip_prefix("pub ") else {
            continue;
        };
        let Some((name, _ty)) = after_pub.split_once(':') else {
            continue;
        };
        let name = name.trim();
        if !name.is_empty() {
            fields.push(name.to_owned());
        }
    }
    fields
}

fn parse_c_struct_fields(body: &str) -> Vec<String> {
    let mut fields = Vec::new();
    for entry in body.split(';') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let decl = entry.split_once('[').map_or(entry, |(before, _)| before);
        let name = trailing_ident(decl);
        if !name.is_empty() {
            fields.push(name.to_owned());
        }
    }
    fields
}

#[cfg(test)]
mod tests {
    crate::tests::yivacy_tests!(ffi_contracts);
}
