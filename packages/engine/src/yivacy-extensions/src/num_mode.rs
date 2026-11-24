//! Built-in `num\` extension provider converting Chinese number pinyin to uppercase numerals.

use crate::mode::{ModeCandidate, ModeProvider};
use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;
use yivacy_types::{is_cancelled, YivacyError};

const UPPER_DIGITS: [char; 10] = ['零', '壹', '贰', '叁', '肆', '伍', '陆', '柒', '捌', '玖'];

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Token {
    Digit(u8),
    Yi,
    Shi,
    Bai,
    Qian,
    Wan,
    Dian,
    Fu,
    Yuan,
    Jiao,
    Fen,
    Zheng,
}

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
enum SectionRank {
    Start = 0,
    Qian = 1,
    Bai = 2,
    Shi = 3,
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct ParsedExpr {
    text: String,
    starts_with_bare_shi: bool,
    has_qian: bool,
    has_qian_wan: bool,
    rank: u8,
}

// Closed syllable table ordered with longer prefixes first (`qian` before `qi`, `bai` before `ba`).
const LEXICON: [(&str, Token); 21] = [
    ("liang", Token::Digit(2)),
    ("zheng", Token::Zheng),
    ("ling", Token::Digit(0)),
    ("qian", Token::Qian),
    ("dian", Token::Dian),
    ("yuan", Token::Yuan),
    ("jiao", Token::Jiao),
    ("san", Token::Digit(3)),
    ("liu", Token::Digit(6)),
    ("jiu", Token::Digit(9)),
    ("shi", Token::Shi),
    ("bai", Token::Bai),
    ("wan", Token::Wan),
    ("fen", Token::Fen),
    ("yi", Token::Yi),
    ("er", Token::Digit(2)),
    ("si", Token::Digit(4)),
    ("wu", Token::Digit(5)),
    ("qi", Token::Digit(7)),
    ("ba", Token::Digit(8)),
    ("fu", Token::Fu),
];

/// Built-in `num\` extension provider converting Pinyin number expressions to Chinese uppercase numerals.
#[derive(Clone, Copy, Debug, Default)]
pub struct NumModeProvider;

impl ModeProvider for NumModeProvider {
    fn query(
        &self,
        query: &str,
        cancelled: Option<&AtomicBool>,
    ) -> Result<Vec<ModeCandidate>, YivacyError> {
        if is_cancelled(cancelled) {
            return Ok(Vec::new());
        }
        Ok(query_candidates(query, cancelled).unwrap_or_default())
    }
}

fn query_candidates(query: &str, cancelled: Option<&AtomicBool>) -> Option<Vec<ModeCandidate>> {
    if let Some(arabic) = parse_arabic_candidates(query, cancelled) {
        return (!is_cancelled(cancelled)).then_some(arabic);
    }
    let parsed = parse_query(query, cancelled)?;
    let mut out = Vec::new();
    let mut seen = BTreeSet::new();

    if parsed.exact_complete && !parsed.full_tokens.is_empty() {
        extend_unique(
            &mut out,
            &mut seen,
            evaluate_tokens(&parsed.full_tokens, cancelled),
        );
    }

    if !parsed.completions.is_empty() {
        let mut branch = Vec::new();
        let mut completion_candidates = Vec::new();
        for (prefix_len, token) in parsed.completions {
            if is_cancelled(cancelled) {
                return None;
            }
            branch.clear();
            branch.extend_from_slice(&parsed.full_tokens[..prefix_len]);
            branch.push(token);
            completion_candidates.extend(evaluate_tokens(&branch, cancelled));
        }
        completion_candidates
            .sort_by_key(|candidate| candidate.annotation.as_deref() == Some("逐位"));
        extend_unique(&mut out, &mut seen, completion_candidates);
    }

    if !out.is_empty() {
        return (!is_cancelled(cancelled)).then_some(out);
    }

    for end in (1..=parsed.full_tokens.len()).rev() {
        if is_cancelled(cancelled) {
            return None;
        }
        let candidates = evaluate_tokens(&parsed.full_tokens[..end], cancelled);
        if !candidates.is_empty() {
            return Some(candidates);
        }
    }

    (!is_cancelled(cancelled)).then(default_candidates)
}

fn extend_unique(
    out: &mut Vec<ModeCandidate>,
    seen: &mut BTreeSet<String>,
    candidates: Vec<ModeCandidate>,
) {
    for candidate in candidates {
        if seen.insert(candidate.text.clone()) {
            out.push(candidate);
        }
    }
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
    let mut seen = BTreeSet::new();
    let prefix = if negative { "负" } else { "" };
    let int_text = format_arabic_integer(int_part);
    let serial_int = format_arabic_digits(int_part);
    let int_is_zero = int_text.as_deref() == Some("零");

    if let Some(frac_part) = frac_part {
        let frac_serial = format_arabic_digits(frac_part);
        let all_zero = int_is_zero && frac_part.bytes().all(|byte| byte == b'0');
        let num_prefix = if negative && !all_zero { prefix } else { "" };
        if let Some(int_zh) = &int_text {
            push_unique_arabic(
                &mut out,
                &mut seen,
                format!("{num_prefix}{int_zh}点{frac_serial}"),
                "大写",
            );
            if let Some(currency_suffix) = format_arabic_currency_fraction(frac_part) {
                push_unique_arabic(
                    &mut out,
                    &mut seen,
                    format!("{num_prefix}{int_zh}{currency_suffix}"),
                    "金额",
                );
            }
        } else if frac_part.bytes().all(|byte| byte == b'0') {
            push_unique_arabic(
                &mut out,
                &mut seen,
                format!("{num_prefix}{serial_int}点{frac_serial}"),
                "逐位",
            );
        }
        return Some(out);
    }

    let num_prefix = if negative && !int_is_zero { prefix } else { "" };
    if let Some(int_zh) = int_text {
        push_unique_arabic(&mut out, &mut seen, format!("{num_prefix}{int_zh}"), "大写");
        push_unique_arabic(
            &mut out,
            &mut seen,
            format!("{num_prefix}{int_zh}元整"),
            "金额",
        );
        if !int_is_zero {
            push_unique_arabic(
                &mut out,
                &mut seen,
                format!("{num_prefix}{int_zh}元"),
                "金额",
            );
        }
    }
    if int_part.len() >= 2 {
        push_unique_arabic(
            &mut out,
            &mut seen,
            format!("{num_prefix}{serial_int}"),
            "逐位",
        );
    }

    Some(out)
}

fn push_unique_arabic(
    out: &mut Vec<ModeCandidate>,
    seen: &mut BTreeSet<String>,
    text: String,
    annotation: &'static str,
) {
    if seen.insert(text.clone()) {
        out.push(ModeCandidate {
            text,
            annotation: Some(annotation.to_owned()),
        });
    }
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

fn format_arabic_currency_fraction(frac_digits: &str) -> Option<String> {
    let bytes = frac_digits.as_bytes();
    match bytes.len() {
        1 => {
            let jiao = bytes[0] - b'0';
            Some(if jiao == 0 {
                "元整".to_owned()
            } else {
                format!("元{}角", UPPER_DIGITS[usize::from(jiao)])
            })
        }
        2 => {
            let jiao = bytes[0] - b'0';
            let fen = bytes[1] - b'0';
            Some(match (jiao, fen) {
                (0, 0) => "元整".to_owned(),
                (0, fen) => format!("元零{}分", UPPER_DIGITS[usize::from(fen)]),
                (jiao, 0) => format!("元{}角", UPPER_DIGITS[usize::from(jiao)]),
                (jiao, fen) => format!(
                    "元{}角{}分",
                    UPPER_DIGITS[usize::from(jiao)],
                    UPPER_DIGITS[usize::from(fen)]
                ),
            })
        }
        _ => None,
    }
}

struct ParsedQuery {
    full_tokens: Vec<Token>,
    completions: Vec<(usize, Token)>,
    exact_complete: bool,
}

fn parse_query(query: &str, cancelled: Option<&AtomicBool>) -> Option<ParsedQuery> {
    let normalized = query.trim().to_ascii_lowercase();
    let valid_len = normalized
        .bytes()
        .position(|byte| !(byte.is_ascii_lowercase() || byte == b'\''))
        .unwrap_or(normalized.len());
    let has_trailing_invalid = valid_len < normalized.len();
    let chunks: Vec<&str> = normalized[..valid_len]
        .split('\'')
        .filter(|chunk| !chunk.is_empty())
        .collect();

    let mut full_tokens = Vec::new();
    let mut completions = Vec::new();
    let mut exact_complete = !has_trailing_invalid && !chunks.is_empty();

    for (chunk_index, chunk) in chunks.iter().enumerate() {
        let is_last_chunk = !has_trailing_invalid && chunk_index + 1 == chunks.len();
        let mut offset = 0;
        while offset < chunk.len() {
            if is_cancelled(cancelled) {
                return None;
            }
            let rest = &chunk[offset..];
            if is_last_chunk {
                for (syllable, token) in LEXICON {
                    if syllable != rest && syllable.starts_with(rest) {
                        completions.push((full_tokens.len(), token));
                    }
                }
            }
            let Some((syllable, token)) = LEXICON
                .iter()
                .find(|(syllable, _)| rest.starts_with(syllable))
            else {
                exact_complete = false;
                return Some(ParsedQuery {
                    full_tokens,
                    completions,
                    exact_complete,
                });
            };
            full_tokens.push(*token);
            offset += syllable.len();
        }
    }

    Some(ParsedQuery {
        full_tokens,
        completions,
        exact_complete,
    })
}

fn evaluate_tokens(tokens: &[Token], cancelled: Option<&AtomicBool>) -> Vec<ModeCandidate> {
    let (negative, body) = match tokens.split_first() {
        Some((Token::Fu, rest)) if !rest.is_empty() => (true, rest),
        _ => (false, tokens),
    };
    if body.is_empty() || body.contains(&Token::Fu) {
        return Vec::new();
    }

    let has_currency = body
        .iter()
        .any(|token| matches!(token, Token::Yuan | Token::Jiao | Token::Fen | Token::Zheng));

    let mut candidates = if has_currency {
        parse_currency_candidates(body)
    } else {
        parse_number_candidates(body, cancelled)
    };

    if negative {
        candidates.retain_mut(|candidate| {
            if candidate.text == "零" {
                return false;
            }
            candidate.text.insert(0, '负');
            true
        });
    }

    let mut seen = BTreeSet::new();
    candidates.retain(|candidate| seen.insert(candidate.text.clone()));
    candidates
}

fn parse_number_candidates(tokens: &[Token], cancelled: Option<&AtomicBool>) -> Vec<ModeCandidate> {
    if let Some(dian_pos) = tokens.iter().position(|token| *token == Token::Dian) {
        if tokens[dian_pos + 1..].contains(&Token::Dian) {
            return Vec::new();
        }
        return parse_decimal_candidates(&tokens[..dian_pos], &tokens[dian_pos + 1..]);
    }

    let mut out = Vec::new();
    let exprs = parse_positional_integer(tokens, true);
    push_prefixed_candidates(&mut out, &exprs, "", "大写");

    if out.is_empty() && !is_cancelled(cancelled) {
        if let Some(serial) = parse_serial_digits(tokens) {
            out.push(ModeCandidate {
                text: serial,
                annotation: Some("逐位".to_owned()),
            });
        }
    }
    out
}

fn parse_decimal_candidates(int_tokens: &[Token], frac_tokens: &[Token]) -> Vec<ModeCandidate> {
    if int_tokens.is_empty() || frac_tokens.is_empty() {
        return Vec::new();
    }
    let int_exprs = parse_positional_integer(int_tokens, false);
    if int_exprs.is_empty() {
        return Vec::new();
    }

    let mut frac_texts = Vec::new();
    if let Some(digits) = parse_serial_digits(frac_tokens) {
        frac_texts.push(digits);
    }
    if let Some((unit_len, unit_label)) = match frac_tokens {
        [.., Token::Wan, Token::Yi] if frac_tokens.len() >= 3 => Some((2, "万亿")),
        [.., Token::Wan] if frac_tokens.len() >= 2 => Some((1, "万")),
        [.., Token::Yi] if frac_tokens.len() >= 2 => Some((1, "亿")),
        _ => None,
    } {
        if let Some(digits) = parse_serial_digits(&frac_tokens[..frac_tokens.len() - unit_len]) {
            frac_texts.push(format!("{digits}{unit_label}"));
        }
    }

    let mut out = Vec::new();
    for frac_text in frac_texts {
        push_prefixed_candidates(&mut out, &int_exprs, &format!("点{frac_text}"), "大写");
    }
    out
}

fn parse_serial_digits(tokens: &[Token]) -> Option<String> {
    if tokens.is_empty() {
        return None;
    }
    let mut text = String::with_capacity(tokens.len() * 3);
    for token in tokens {
        text.push(UPPER_DIGITS[usize::from(single_digit(*token)?)]);
    }
    Some(text)
}

fn parse_currency_candidates(tokens: &[Token]) -> Vec<ModeCandidate> {
    if let Some(yuan_pos) = tokens.iter().position(|token| *token == Token::Yuan) {
        return parse_currency_with_yuan(&tokens[..yuan_pos], &tokens[yuan_pos + 1..]);
    }

    parse_currency_tail(tokens, false)
        .into_iter()
        .map(|text| ModeCandidate {
            text,
            annotation: Some("金额".to_owned()),
        })
        .collect()
}

fn parse_currency_with_yuan(before_yuan: &[Token], after_yuan: &[Token]) -> Vec<ModeCandidate> {
    if before_yuan.is_empty() {
        return Vec::new();
    }
    if let Some(dian_pos) = before_yuan.iter().position(|token| *token == Token::Dian) {
        if before_yuan[dian_pos + 1..].contains(&Token::Dian)
            || (!after_yuan.is_empty() && after_yuan != [Token::Zheng])
        {
            return Vec::new();
        }
        return parse_decimal_yuan(
            &before_yuan[..dian_pos],
            &before_yuan[dian_pos + 1..],
            after_yuan == [Token::Zheng],
        );
    }

    let int_exprs = parse_positional_integer(before_yuan, true);
    if int_exprs.is_empty() {
        return Vec::new();
    }

    let suffixes: Vec<String> = match after_yuan {
        [] => vec!["元".to_owned(), "元整".to_owned()],
        [Token::Zheng] => vec!["元整".to_owned()],
        _ => parse_currency_tail(after_yuan, true)
            .into_iter()
            .map(|tail| format!("元{tail}"))
            .collect(),
    };

    let mut out = Vec::new();
    for suffix in suffixes {
        push_prefixed_candidates(&mut out, &int_exprs, &suffix, "金额");
    }
    out
}

fn parse_decimal_yuan(
    int_tokens: &[Token],
    frac_tokens: &[Token],
    explicit_zheng: bool,
) -> Vec<ModeCandidate> {
    if int_tokens.is_empty() || frac_tokens.is_empty() || frac_tokens.len() > 2 {
        return Vec::new();
    }
    let mut digits = [0u8; 2];
    for (index, token) in frac_tokens.iter().enumerate() {
        let Some(digit) = single_digit(*token) else {
            return Vec::new();
        };
        digits[index] = digit;
    }

    let suffix = match (frac_tokens.len(), digits[0], digits[1], explicit_zheng) {
        (1, 0, _, _) | (2, 0, 0, _) => "元整".to_owned(),
        (1, jiao, _, false) | (2, jiao, 0, false) => {
            format!("元{}角", UPPER_DIGITS[usize::from(jiao)])
        }
        (1, jiao, _, true) | (2, jiao, 0, true) => {
            format!("元{}角整", UPPER_DIGITS[usize::from(jiao)])
        }
        (2, 0, fen, false) => format!("元零{}分", UPPER_DIGITS[usize::from(fen)]),
        (2, jiao, fen, false) => format!(
            "元{}角{}分",
            UPPER_DIGITS[usize::from(jiao)],
            UPPER_DIGITS[usize::from(fen)]
        ),
        (2, _, _, true) => return Vec::new(),
        _ => return Vec::new(),
    };

    let int_exprs = parse_positional_integer(int_tokens, false);
    let mut out = Vec::new();
    push_prefixed_candidates(&mut out, &int_exprs, &suffix, "金额");
    out
}

fn parse_currency_tail(tokens: &[Token], has_yuan_before: bool) -> Vec<String> {
    let (explicit_ling, rest) = match tokens.split_first() {
        Some((Token::Digit(0), rest)) if has_yuan_before => (true, rest),
        _ => (false, tokens),
    };
    let (explicit_zheng, core) = match rest.split_last() {
        Some((Token::Zheng, init)) => (true, init),
        _ => (false, rest),
    };

    match core {
        [d1, Token::Jiao] => single_nonzero_digit(*d1)
            .map(|jiao| {
                let prefix = if explicit_ling { "零" } else { "" };
                let suffix = if explicit_zheng { "整" } else { "" };
                format!("{prefix}{}角{suffix}", UPPER_DIGITS[usize::from(jiao)])
            })
            .into_iter()
            .collect(),
        [d1, Token::Fen] if !explicit_zheng => single_nonzero_digit(*d1)
            .map(|fen| {
                let prefix = if has_yuan_before { "零" } else { "" };
                format!("{prefix}{}分", UPPER_DIGITS[usize::from(fen)])
            })
            .into_iter()
            .collect(),
        [d1, Token::Jiao, d2] | [d1, Token::Jiao, d2, Token::Fen]
            if !explicit_zheng && !explicit_ling =>
        {
            match (single_nonzero_digit(*d1), single_nonzero_digit(*d2)) {
                (Some(jiao), Some(fen)) => vec![format!(
                    "{}角{}分",
                    UPPER_DIGITS[usize::from(jiao)],
                    UPPER_DIGITS[usize::from(fen)]
                )],
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

fn push_prefixed_candidates(
    out: &mut Vec<ModeCandidate>,
    exprs: &[ParsedExpr],
    suffix: &str,
    annotation: &'static str,
) {
    for expr in exprs {
        if expr.starts_with_bare_shi {
            out.push(ModeCandidate {
                text: format!("壹{}{suffix}", expr.text),
                annotation: Some(annotation.to_owned()),
            });
        }
        out.push(ModeCandidate {
            text: format!("{}{suffix}", expr.text),
            annotation: Some(annotation.to_owned()),
        });
    }
}

fn parse_positional_integer(tokens: &[Token], allow_colloquial_tail: bool) -> Vec<ParsedExpr> {
    let mut exprs = if tokens == [Token::Digit(0)] {
        vec![ParsedExpr {
            text: "零".to_owned(),
            starts_with_bare_shi: false,
            has_qian: false,
            has_qian_wan: false,
            rank: 0,
        }]
    } else {
        parse_yi_level(tokens, allow_colloquial_tail)
    };
    exprs.sort_by_key(|expr| (expr.rank, usize::from(expr.starts_with_bare_shi)));
    exprs
}

#[derive(Clone, Copy)]
enum SectionLevel {
    Wan,
    Yi,
}

impl SectionLevel {
    fn unit(self) -> &'static str {
        match self {
            Self::Wan => "万",
            Self::Yi => "亿",
        }
    }

    fn colloquial_unit(self) -> &'static str {
        match self {
            Self::Wan => "仟",
            Self::Yi => "仟万",
        }
    }

    fn rank(self) -> u8 {
        match self {
            Self::Wan => 0,
            Self::Yi => 1,
        }
    }

    fn parse_low(self, tokens: &[Token], allow_colloquial_tail: bool) -> Vec<ParsedExpr> {
        match self {
            Self::Wan => parse_section_only(tokens, allow_colloquial_tail)
                .into_iter()
                .collect(),
            Self::Yi => parse_wan_level(tokens, allow_colloquial_tail),
        }
    }

    fn has_top_place(self, low: &ParsedExpr) -> bool {
        match self {
            Self::Wan => low.has_qian,
            Self::Yi => low.has_qian_wan,
        }
    }
}

fn parse_yi_level(tokens: &[Token], allow_colloquial_tail: bool) -> Vec<ParsedExpr> {
    let mut results = parse_wan_level(tokens, allow_colloquial_tail);

    for (index, token) in tokens.iter().enumerate() {
        if *token != Token::Yi || index == 0 {
            continue;
        }
        let high_exprs = parse_wan_level(&tokens[..index], allow_colloquial_tail);
        if high_exprs.is_empty() {
            continue;
        }
        append_level_combinations(
            &mut results,
            &high_exprs,
            &tokens[index + 1..],
            SectionLevel::Yi,
            allow_colloquial_tail,
        );
    }

    results
}

fn parse_wan_level(tokens: &[Token], allow_colloquial_tail: bool) -> Vec<ParsedExpr> {
    let mut results: Vec<ParsedExpr> = parse_section_only(tokens, allow_colloquial_tail)
        .into_iter()
        .collect();

    let Some(wan_pos) = tokens.iter().position(|token| *token == Token::Wan) else {
        return results;
    };
    if wan_pos == 0 || tokens[wan_pos + 1..].contains(&Token::Wan) {
        return results;
    }
    let Some(high) = parse_section_only(&tokens[..wan_pos], allow_colloquial_tail) else {
        return results;
    };

    append_level_combinations(
        &mut results,
        &[high],
        &tokens[wan_pos + 1..],
        SectionLevel::Wan,
        allow_colloquial_tail,
    );

    results
}

fn append_level_combinations(
    out: &mut Vec<ParsedExpr>,
    high_exprs: &[ParsedExpr],
    low_tokens: &[Token],
    level: SectionLevel,
    allow_colloquial_tail: bool,
) {
    let push_joined = |out: &mut Vec<ParsedExpr>, tail: &str| {
        for high in high_exprs {
            out.push(ParsedExpr {
                text: format!("{}{}{tail}", high.text, level.unit()),
                starts_with_bare_shi: high.starts_with_bare_shi,
                has_qian: high.has_qian,
                has_qian_wan: matches!(level, SectionLevel::Wan) && high.has_qian,
                rank: level.rank(),
            });
        }
    };

    if low_tokens.is_empty() {
        push_joined(out, "");
        return;
    }

    if let Some((Token::Digit(0), rest)) = low_tokens.split_first() {
        for low in level.parse_low(rest, allow_colloquial_tail) {
            if !level.has_top_place(&low) {
                push_joined(out, &format!("零{}", low.prefixed_with_yi_if_bare_shi()));
            }
        }
        return;
    }

    if allow_colloquial_tail && low_tokens.len() == 1 {
        if let Some(digit) = single_nonzero_digit(low_tokens[0]) {
            push_joined(
                out,
                &format!(
                    "{}{}",
                    UPPER_DIGITS[usize::from(digit)],
                    level.colloquial_unit()
                ),
            );
        }
    }

    for low in level.parse_low(low_tokens, allow_colloquial_tail) {
        if level.has_top_place(&low) {
            push_joined(out, &low.text);
        }
    }
}

fn parse_section_only(tokens: &[Token], allow_colloquial_tail: bool) -> Option<ParsedExpr> {
    if tokens.is_empty()
        || tokens[0] == Token::Digit(0)
        || tokens
            .iter()
            .any(|token| matches!(token, Token::Wan | Token::Dian | Token::Fu))
    {
        return None;
    }

    let mut index = 0;
    let mut rank = SectionRank::Start;
    let mut pending_zero = false;
    let mut starts_with_bare_shi = false;
    let mut has_qian = false;
    let mut had_unit = false;
    let mut acc = String::new();

    while index < tokens.len() {
        if tokens[index] == Token::Digit(0) {
            if pending_zero || !had_unit || index + 1 == tokens.len() {
                return None;
            }
            acc.push('零');
            pending_zero = true;
            index += 1;
            continue;
        }

        if tokens[index] == Token::Shi && rank < SectionRank::Shi {
            let valid_bare =
                (index == 0 && !pending_zero) || (pending_zero && rank <= SectionRank::Qian);
            if !valid_bare {
                return None;
            }
            if index == 0 {
                starts_with_bare_shi = true;
            } else {
                acc.push('壹');
            }
            acc.push('拾');
            rank = SectionRank::Shi;
            pending_zero = false;
            had_unit = true;
            index += 1;
            continue;
        }

        let digit = single_nonzero_digit(tokens[index])?;
        let digit_char = UPPER_DIGITS[usize::from(digit)];

        if index + 1 < tokens.len() {
            let (next_rank, unit_char, next_has_qian) = match tokens[index + 1] {
                Token::Qian if rank < SectionRank::Qian && !pending_zero => {
                    (SectionRank::Qian, '仟', true)
                }
                Token::Bai if rank < SectionRank::Bai && !pending_zero => {
                    (SectionRank::Bai, '佰', has_qian)
                }
                Token::Shi
                    if rank < SectionRank::Shi && (!pending_zero || rank <= SectionRank::Qian) =>
                {
                    (SectionRank::Shi, '拾', has_qian)
                }
                _ => return None,
            };
            acc.push(digit_char);
            acc.push(unit_char);
            rank = next_rank;
            has_qian = next_has_qian;
            pending_zero = false;
            had_unit = true;
            index += 2;
            continue;
        }

        if pending_zero {
            if !matches!(
                rank,
                SectionRank::Start | SectionRank::Qian | SectionRank::Bai
            ) {
                return None;
            }
            acc.push(digit_char);
            pending_zero = false;
        } else if allow_colloquial_tail && matches!(rank, SectionRank::Qian | SectionRank::Bai) {
            acc.push(digit_char);
            acc.push(if rank == SectionRank::Qian {
                '佰'
            } else {
                '拾'
            });
        } else if matches!(rank, SectionRank::Start | SectionRank::Shi) {
            acc.push(digit_char);
        } else {
            return None;
        }
        break;
    }

    (!pending_zero && !acc.is_empty()).then_some(ParsedExpr {
        text: acc,
        starts_with_bare_shi,
        has_qian,
        has_qian_wan: false,
        rank: 0,
    })
}

impl ParsedExpr {
    fn prefixed_with_yi_if_bare_shi(&self) -> String {
        if self.starts_with_bare_shi {
            format!("壹{}", self.text)
        } else {
            self.text.clone()
        }
    }
}

fn single_digit(token: Token) -> Option<u8> {
    match token {
        Token::Digit(digit) => Some(digit),
        Token::Yi => Some(1),
        _ => None,
    }
}

fn single_nonzero_digit(token: Token) -> Option<u8> {
    single_digit(token).filter(|digit| *digit > 0)
}

#[cfg(test)]
mod tests {
    include!("tests.rs");
    yivacy_tests!(num_mode);
}
