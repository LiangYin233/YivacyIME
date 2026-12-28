//! Built-in number extension provider converting Arabic numerals to uppercase Chinese numerals.

use crate::mode::ModeCandidate;
use std::sync::atomic::AtomicBool;
use yivacy_types::is_cancelled;

const UPPER_DIGITS: [char; 10] = ['零', '壹', '贰', '叁', '肆', '伍', '陆', '柒', '捌', '玖'];

pub(crate) fn query(query: &str, cancelled: Option<&AtomicBool>) -> Vec<ModeCandidate> {
    if is_cancelled(cancelled) {
        return Vec::new();
    }
    if query.trim().is_empty() {
        return default_candidates();
    }
    parse_arabic_candidates(query, cancelled).unwrap_or_default()
}

fn default_candidates() -> Vec<ModeCandidate> {
    UPPER_DIGITS
        .into_iter()
        .map(|digit| ModeCandidate {
            text: digit.to_string(),
            annotation: Some("大写".to_owned()),
        })
        .collect()
}

fn parse_arabic_candidates(
    query: &str,
    cancelled: Option<&AtomicBool>,
) -> Option<Vec<ModeCandidate>> {
    let trimmed = query.trim();
    let (negative, unsigned) = trimmed
        .strip_prefix('-')
        .map_or((false, trimmed), |rest| (true, rest));
    if unsigned.is_empty() {
        return None;
    }

    let (int_part, frac_part) = match unsigned.split_once('.') {
        Some((int_part, frac_part)) => {
            if int_part.is_empty()
                || !int_part.bytes().all(|byte| byte.is_ascii_digit())
                || frac_part.contains('.')
                || !frac_part.bytes().all(|byte| byte.is_ascii_digit())
            {
                return None;
            }
            (int_part, (!frac_part.is_empty()).then_some(frac_part))
        }
        None => {
            if !unsigned.bytes().all(|byte| byte.is_ascii_digit()) {
                return None;
            }
            (unsigned, None)
        }
    };

    if is_cancelled(cancelled) {
        return Some(Vec::new());
    }

    let mut out = Vec::new();
    let prefix = if negative { "负" } else { "" };
    let int_text = format_arabic_integer(int_part);
    let serial_int = format_arabic_digits(int_part);
    let int_is_zero = int_text.as_deref() == Some("零");
    let push = |out: &mut Vec<ModeCandidate>, text: String, annotation: &'static str| {
        out.push(ModeCandidate {
            text,
            annotation: Some(annotation.to_owned()),
        });
    };

    if let Some(frac_part) = frac_part {
        let frac_serial = format_arabic_digits(frac_part);
        let all_zero = int_is_zero && frac_part.bytes().all(|byte| byte == b'0');
        let num_prefix = if negative && !all_zero { prefix } else { "" };
        if let Some(int_zh) = &int_text {
            push(
                &mut out,
                format!("{num_prefix}{int_zh}点{frac_serial}"),
                "大写",
            );
            if let Some(currency_suffix) = format_arabic_currency_fraction(frac_part) {
                push(
                    &mut out,
                    format!("{num_prefix}{int_zh}{currency_suffix}"),
                    "金额",
                );
            }
        }
        return Some(out);
    }

    let num_prefix = if negative && !int_is_zero { prefix } else { "" };
    if let Some(int_zh) = int_text {
        push(&mut out, format!("{num_prefix}{int_zh}"), "大写");
        push(&mut out, format!("{num_prefix}{int_zh}元整"), "金额");
        if !int_is_zero {
            push(&mut out, format!("{num_prefix}{int_zh}元"), "金额");
        }
    }
    if int_part.len() >= 2 {
        push(&mut out, format!("{num_prefix}{serial_int}"), "逐位");
    }

    Some(out)
}

fn format_arabic_digits(digits: &str) -> String {
    let mut out = String::with_capacity(digits.len() * 3);
    for byte in digits.bytes() {
        out.push(UPPER_DIGITS[usize::from(byte - b'0')]);
    }
    out
}

fn format_arabic_integer(digits: &str) -> Option<String> {
    const SECTIONS: [&str; 4] = ["", "万", "亿", "万亿"];
    let sig = digits.trim_start_matches('0');
    if sig.is_empty() {
        return Some("零".to_owned());
    }
    if sig.len() > SECTIONS.len() * 4 {
        return None;
    }

    let section_count = sig.len().div_ceil(4);
    let mut out = String::new();
    let mut pending_zero = false;
    for section_idx in (0..section_count).rev() {
        let end = sig.len() - section_idx * 4;
        let start = end.saturating_sub(4);
        let value = sig[start..end].parse::<u16>().ok()?;
        if value == 0 {
            if !out.is_empty() {
                pending_zero = true;
            }
            continue;
        }
        if !out.is_empty() && (pending_zero || value < 1000) {
            out.push('零');
        }
        pending_zero = false;
        append_arabic_section(&mut out, value);
        out.push_str(SECTIONS[section_idx]);
    }
    Some(out)
}

fn append_arabic_section(out: &mut String, value: u16) {
    const UNITS: [Option<char>; 4] = [Some('仟'), Some('佰'), Some('拾'), None];
    let digits = [
        (value / 1000) % 10,
        (value / 100) % 10,
        (value / 10) % 10,
        value % 10,
    ];
    let mut started = false;
    let mut inner_zero = false;
    for (digit, unit) in digits.into_iter().zip(UNITS) {
        if digit == 0 {
            if started {
                inner_zero = true;
            }
            continue;
        }
        if inner_zero {
            out.push('零');
            inner_zero = false;
        }
        started = true;
        out.push(UPPER_DIGITS[usize::from(digit)]);
        if let Some(unit) = unit {
            out.push(unit);
        }
    }
}

fn format_decimal_currency_suffix(jiao: u8, fen: Option<u8>) -> String {
    match (jiao, fen.unwrap_or(0)) {
        (0, 0) => "元整".to_owned(),
        (jiao, 0) => format!("元{}角", UPPER_DIGITS[usize::from(jiao)]),
        (0, fen) => format!("元零{}分", UPPER_DIGITS[usize::from(fen)]),
        (jiao, fen) => format!(
            "元{}角{}分",
            UPPER_DIGITS[usize::from(jiao)],
            UPPER_DIGITS[usize::from(fen)]
        ),
    }
}

fn format_arabic_currency_fraction(frac_digits: &str) -> Option<String> {
    let bytes = frac_digits.as_bytes();
    match bytes.len() {
        1 => Some(format_decimal_currency_suffix(bytes[0] - b'0', None)),
        2 => Some(format_decimal_currency_suffix(
            bytes[0] - b'0',
            Some(bytes[1] - b'0'),
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(num_mode);
}
