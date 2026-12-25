use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Debug;
use std::path::Path;

const FFI_HEADER: &str = "engine/ffi/include/yivacy_ffi.h";
const FFI_SRC_DIR: &str = "engine/ffi/src";
const FFI_LIB_RS: &str = "engine/ffi/src/lib.rs";
const TYPES_LIB_RS: &str = "engine/crates/types/src/lib.rs";

/// Verifies that `engine/ffi/include/yivacy_ffi.h` stays in sync with the Rust C ABI surface.
pub(super) fn check(root: &Path) -> Result<(), String> {
    let header = read_text(&root.join(FFI_HEADER))?;
    let lib_rs = read_text(&root.join(FFI_LIB_RS))?;
    let types_rs = read_text(&root.join(TYPES_LIB_RS))?;
    let ffi_sources = read_ffi_sources(&root.join(FFI_SRC_DIR))?;
    let source_refs: Vec<(&str, &str)> = ffi_sources
        .iter()
        .map(|(name, text)| (name.as_str(), text.as_str()))
        .collect();

    check_constants(&lib_rs, &types_rs, &header)?;
    check_functions(&source_refs, &header)?;
    check_types(&source_refs, &header)?;
    Ok(())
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

fn check_constants(lib_rs: &str, types_rs: &str, header: &str) -> Result<(), String> {
    let rust = parse_rust_constants(lib_rs, types_rs)?;
    let c = parse_c_constants(header)?;
    compare_maps("FFI constant", &rust, &c)
}

fn check_functions(sources: &[(&str, &str)], header: &str) -> Result<(), String> {
    let rust = parse_rust_functions(sources)?;
    let c = parse_c_functions(header)?;
    compare_maps("FFI function (arity)", &rust, &c)
}

fn check_types(sources: &[(&str, &str)], header: &str) -> Result<(), String> {
    let (rust_opaque, rust_structs) = parse_rust_types(sources)?;
    let (c_opaque, c_structs) = parse_c_types(header)?;
    compare_sets("FFI opaque handle", &rust_opaque, &c_opaque)?;
    compare_maps("FFI #[repr(C)] struct fields", &rust_structs, &c_structs)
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

/// Strips `// ...` and `/* ... */` comments while preserving newlines and string literals.
fn strip_comments(source: &str) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            out.push('"');
            i += 1;
            while i < bytes.len() {
                let ch = source[i..].chars().next().expect("valid UTF-8");
                out.push(ch);
                i += ch.len_utf8();
                if ch == '\\' && i < bytes.len() {
                    let escaped = source[i..].chars().next().expect("valid UTF-8");
                    out.push(escaped);
                    i += escaped.len_utf8();
                } else if ch == '"' {
                    break;
                }
            }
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

fn parse_rust_constants(lib_rs: &str, types_rs: &str) -> Result<BTreeMap<String, u32>, String> {
    let mut constants = BTreeMap::new();

    let clean_lib = strip_comments(lib_rs);
    let mut rest = clean_lib.as_str();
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

    let clean_types = strip_comments(types_rs);
    let enum_pos = clean_types
        .find("pub enum ErrorCode")
        .ok_or_else(|| format!("could not find `pub enum ErrorCode` in {TYPES_LIB_RS}"))?;
    let brace_rel = clean_types[enum_pos..]
        .find('{')
        .ok_or_else(|| format!("could not find `ErrorCode` body in {TYPES_LIB_RS}"))?;
    let open = enum_pos + brace_rel;
    let close = find_matching_delim(&clean_types, open, '{', '}')?;
    let body = &clean_types[open + 1..close];
    for entry in body.split(',') {
        let entry = strip_leading_attrs(entry).trim();
        if entry.is_empty() {
            continue;
        }
        let Some((variant, value)) = entry.split_once('=') else {
            return Err(format!(
                "ErrorCode variant '{entry}' in {TYPES_LIB_RS} lacks explicit discriminant"
            ));
        };
        let variant = variant.trim();
        let name = format!("YIVACY_ERR_{}", pascal_to_screaming_snake(variant));
        insert_unique(&mut constants, name, eval_u32_expr(value)?, "constant")?;
    }

    Ok(constants)
}

fn parse_c_constants(header: &str) -> Result<BTreeMap<String, u32>, String> {
    let clean = strip_preprocessor_lines(&strip_comments(header));
    let mut constants = BTreeMap::new();
    let bytes = clean.as_bytes();
    let mut cursor = 0;

    while let Some(rel) = clean[cursor..].find("enum") {
        let start = cursor + rel;
        let after_kw = start + "enum".len();
        if !is_word_boundary(bytes, start) || bytes.get(after_kw).is_some_and(|b| is_ident_char(*b))
        {
            cursor = after_kw;
            continue;
        }
        let trimmed_after = clean[after_kw..].trim_start();
        let ws = clean[after_kw..].len() - trimmed_after.len();
        if !trimmed_after.starts_with('{') {
            cursor = after_kw;
            continue;
        }
        let open = after_kw + ws;
        let close = find_matching_delim(&clean, open, '{', '}')?;
        let body = &clean[open + 1..close];
        for entry in body.split(',') {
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
                &mut constants,
                name.trim().to_owned(),
                eval_u32_expr(value)?,
                "constant",
            )?;
        }
        cursor = close + 1;
    }

    Ok(constants)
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

fn parse_rust_functions(sources: &[(&str, &str)]) -> Result<BTreeMap<String, usize>, String> {
    let mut functions = BTreeMap::new();
    for &(_file, source) in sources {
        let clean = strip_comments(source);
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
            let close = find_matching_delim(&clean, open_offset, '(', ')')?;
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
                let close = find_matching_delim(&clean, open, '(', ')')?;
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

fn parse_c_functions(header: &str) -> Result<BTreeMap<String, usize>, String> {
    let clean = strip_preprocessor_lines(&strip_comments(header));
    let bytes = clean.as_bytes();
    let mut functions = BTreeMap::new();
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
        let is_skipped_decl = ["typedef", "enum"].into_iter().any(|kw| {
            rest.starts_with(kw)
                && rest
                    .as_bytes()
                    .get(kw.len())
                    .is_some_and(|b| !is_ident_char(*b))
        });
        if is_skipped_decl {
            i = skip_c_statement(&clean, i)?;
            continue;
        }
        let stmt_end = skip_c_statement(&clean, i)?;
        let stmt = clean[i..stmt_end].trim();
        let stmt = stmt.strip_suffix(';').unwrap_or(stmt);
        if let Some(open_rel) = stmt.find('(') {
            let name = trailing_ident(&stmt[..open_rel]);
            if name.starts_with("yivacy_") {
                let close_rel = find_matching_delim(stmt, open_rel, '(', ')')?;
                let arity = count_params(&stmt[open_rel + 1..close_rel], true);
                insert_unique(&mut functions, name.to_owned(), arity, "function")?;
            }
        }
        i = stmt_end;
    }

    Ok(functions)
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

fn parse_rust_types(sources: &[(&str, &str)]) -> Result<ParsedTypes, String> {
    let mut opaque = BTreeSet::new();
    let mut structs = BTreeMap::new();

    for &(_file, source) in sources {
        let clean = strip_comments(source);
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
            if bytes[i] == b'"' {
                i += 1;
                while i < bytes.len() {
                    if bytes[i] == b'\\' {
                        i = (i + 2).min(bytes.len());
                    } else if bytes[i] == b'"' {
                        i += 1;
                        break;
                    } else {
                        i += 1;
                    }
                }
                continue;
            }
            if depth == 0 && clean[i..].starts_with("#[") {
                let close = find_matching_delim(&clean, i + 1, '[', ']')?;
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
                    let close = find_matching_delim(&clean, open, '{', '}')?;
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

fn parse_c_types(header: &str) -> Result<ParsedTypes, String> {
    let clean = strip_preprocessor_lines(&strip_comments(header));
    let mut opaque = BTreeSet::new();
    let mut structs = BTreeMap::new();
    let mut cursor = 0;

    while let Some(rel) = clean[cursor..].find("typedef struct ") {
        let after = cursor + rel + "typedef struct ".len();
        let trimmed = clean[after..].trim_start();
        let tag_offset = after + (clean[after..].len() - trimmed.len());
        let tag = read_ident(trimmed);
        let after_tag = &clean[tag_offset + tag.len()..];
        let trimmed_after_tag = after_tag.trim_start();
        let ws = after_tag.len() - trimmed_after_tag.len();
        if trimmed_after_tag.starts_with('{') {
            let open = tag_offset + tag.len() + ws;
            let close = find_matching_delim(&clean, open, '{', '}')?;
            let tail = &clean[close + 1..];
            let Some(semi) = tail.find(';') else {
                return Err(format!(
                    "unterminated struct typedef for {tag} in {FFI_HEADER}"
                ));
            };
            let alias = tail[..semi].trim();
            if alias.starts_with("Yivacy") {
                let fields = parse_c_struct_fields(&clean[open + 1..close]);
                insert_unique(&mut structs, alias.to_owned(), fields, "struct")?;
            }
            cursor = close + 1 + semi + 1;
        } else {
            let Some(semi) = trimmed_after_tag.find(';') else {
                return Err(format!(
                    "unterminated opaque typedef for {tag} in {FFI_HEADER}"
                ));
            };
            let alias = trimmed_after_tag[..semi].trim();
            if alias.starts_with("Yivacy") {
                opaque.insert(alias.to_owned());
            }
            cursor = tag_offset + tag.len() + ws + semi + 1;
        }
    }

    Ok((opaque, structs))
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
