use std::sync::LazyLock;

use regex::Regex;

const LONGEST_NAME_WITHOUT_SEMICOLON: usize = 6;

const WINDOWS_1252: [char; 32] = [
    '\u{20AC}', '\u{0081}', '\u{201A}', '\u{0192}', '\u{201E}', '\u{2026}', '\u{2020}', '\u{2021}',
    '\u{02C6}', '\u{2030}', '\u{0160}', '\u{2039}', '\u{0152}', '\u{008D}', '\u{017D}', '\u{008F}',
    '\u{0090}', '\u{2018}', '\u{2019}', '\u{201C}', '\u{201D}', '\u{2022}', '\u{2013}', '\u{2014}',
    '\u{02DC}', '\u{2122}', '\u{0161}', '\u{203A}', '\u{0153}', '\u{009D}', '\u{017E}', '\u{0178}',
];

fn compiled(source: &str) -> Regex {
    Regex::new(source).expect("markup pattern")
}

static LINE_BREAK_TAGS: LazyLock<Regex> =
    LazyLock::new(|| compiled(r"(?i)<(br|/p|/div|/li)[^>]*>"));
static MARKUP_TAGS: LazyLock<Regex> = LazyLock::new(|| compiled(r"</?[a-zA-Z][^>]*>"));
static BLANK_RUNS: LazyLock<Regex> = LazyLock::new(|| compiled(r"\n{3,}"));

pub(super) fn plain_text(value: &str) -> String {
    let value = LINE_BREAK_TAGS.replace_all(value, "\n");
    let value = MARKUP_TAGS.replace_all(&value, "");
    let value = unescape_entities(&value)
        .replace("\r\n", "\n")
        .replace('\0', "");
    BLANK_RUNS.replace_all(&value, "\n\n").trim().to_owned()
}

pub(super) fn clip(value: &str, limit: usize) -> String {
    if value.len() <= limit {
        return value.to_owned();
    }
    value[..value.floor_char_boundary(limit)].trim().to_owned()
}

fn unescape_entities(value: &str) -> String {
    let mut unescaped = String::with_capacity(value.len());
    let mut rest = value;
    while let Some(start) = rest.find('&') {
        unescaped.push_str(&rest[..start]);
        rest = &rest[start..];
        let consumed =
            numeric_reference(rest, &mut unescaped).or_else(|| named(rest, &mut unescaped));
        let consumed = consumed.unwrap_or_else(|| {
            unescaped.push('&');
            1
        });
        rest = &rest[consumed..];
    }
    unescaped.push_str(rest);
    unescaped
}

fn numeric_reference(reference: &str, into: &mut String) -> Option<usize> {
    let bytes = reference.as_bytes();
    if bytes.len() <= 3 || bytes[1] != b'#' {
        return None;
    }
    let mut index = 2;
    let radix = if matches!(bytes[index], b'x' | b'X') {
        index += 1;
        16
    } else {
        10
    };
    let mut number: i32 = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        index += 1;
        if let Some(digit) = char::from(byte).to_digit(radix) {
            number = number.wrapping_mul(radix as i32).wrapping_add(digit as i32);
            continue;
        }
        if byte != b';' {
            index -= 1;
        }
        break;
    }
    if index <= 3 {
        return None;
    }
    let character = match number {
        0x80..=0x9F => WINDOWS_1252[(number - 0x80) as usize],
        0 => char::REPLACEMENT_CHARACTER,
        negative if negative < 0 => char::REPLACEMENT_CHARACTER,
        other => char::from_u32(other as u32).unwrap_or(char::REPLACEMENT_CHARACTER),
    };
    into.push(character);
    Some(index)
}

fn entity(name_with_ampersand: &str) -> Option<&'static str> {
    htmlize::ENTITIES
        .get(name_with_ampersand.as_bytes())
        .and_then(|expansion| std::str::from_utf8(expansion).ok())
}

fn named(reference: &str, into: &mut String) -> Option<usize> {
    let bytes = reference.as_bytes();
    let mut end = 1;
    while end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
        end += 1;
    }
    if bytes.get(end) == Some(&b';') {
        end += 1;
    }
    if end == 1 {
        return None;
    }
    if let Some(expansion) = entity(&reference[..end]) {
        into.push_str(expansion);
        return Some(end);
    }
    let longest = (end - 2).min(LONGEST_NAME_WITHOUT_SEMICOLON);
    for length in (2..=longest).rev() {
        if let Some(expansion) = entity(&reference[..=length]) {
            into.push_str(expansion);
            return Some(length + 1);
        }
    }
    None
}
