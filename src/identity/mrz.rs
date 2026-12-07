use chrono::{DateTime, Datelike, Days, NaiveDate, Utc};

use super::name::go_upper;

const TD3_LINE_LENGTH: usize = 44;
const FILLER: u8 = b'<';

#[derive(Debug, thiserror::Error)]
pub enum MrzError {
    #[error("passport MRZ is not two 44-character lines")]
    Format,
    #[error("passport MRZ is not two 44-character lines: unexpected character {0:?}")]
    UnexpectedCharacter(char),
    #[error("MRZ is not a passport (TD3) zone")]
    NotTd3,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mrz {
    pub document_type: String,
    pub issuing_state: String,
    pub surname: String,
    pub given_names: String,
    pub document_number: String,
    pub nationality: String,
    pub birth_date: Option<NaiveDate>,
    pub sex: String,
    pub expires_on: Option<NaiveDate>,
    pub failed: Vec<String>,
}

impl Mrz {
    pub fn checks_pass(&self) -> bool {
        self.failed.is_empty()
    }
}

pub fn parse_td3(text: &str, now: DateTime<Utc>) -> Result<Mrz, MrzError> {
    let lines = mrz_lines(text);
    let [first, second] = lines.as_slice() else {
        return Err(MrzError::Format);
    };
    if first.len() != TD3_LINE_LENGTH || second.len() != TD3_LINE_LENGTH {
        return Err(MrzError::Format);
    }
    if !first.starts_with('P') {
        return Err(MrzError::NotTd3);
    }
    for character in first.chars().chain(second.chars()) {
        if !(character == '<' || character.is_ascii_uppercase() || character.is_ascii_digit()) {
            return Err(MrzError::UnexpectedCharacter(character));
        }
    }

    let (surname, given_names) = mrz_names(&first[5..44]);
    let mut mrz = Mrz {
        document_type: trim_filler(&first[0..2]),
        issuing_state: trim_filler(&first[2..5]),
        surname,
        given_names,
        document_number: trim_filler(&second[0..9]),
        nationality: trim_filler(&second[10..13]),
        sex: trim_filler(&second[20..21]),
        ..Mrz::default()
    };

    let digits = second.as_bytes();
    let composite = [&second[0..10], &second[13..20], &second[21..43]].concat();
    let mut checks = vec![
        ("document_number", &second[0..9], digits[9]),
        ("birth_date", &second[13..19], digits[19]),
        ("expiry_date", &second[21..27], digits[27]),
        ("composite", composite.as_str(), digits[43]),
    ];
    let empty_personal_number = second[28..42].trim_matches('<').is_empty();
    if !(digits[42] == FILLER && empty_personal_number) {
        checks.push(("personal_number", &second[28..42], digits[42]));
    }
    for (name, data, digit) in checks {
        if !check_digit_matches(data, digit) {
            mrz.failed.push(name.to_owned());
        }
    }

    mrz.birth_date = mrz_date(&second[13..19], now, true);
    if mrz.birth_date.is_none() {
        mrz.failed.push("birth_date_value".to_owned());
    }
    mrz.expires_on = mrz_date(&second[21..27], now, false);
    if mrz.expires_on.is_none() {
        mrz.failed.push("expiry_date_value".to_owned());
    }
    Ok(mrz)
}

fn mrz_lines(text: &str) -> Vec<String> {
    text.replace('\r', "")
        .split('\n')
        .map(|line| go_upper(&line.trim().replace(' ', "")))
        .filter(|line| !line.is_empty())
        .collect()
}

fn trim_filler(value: &str) -> String {
    value.trim_matches('<').to_owned()
}

fn mrz_names(field: &str) -> (String, String) {
    let (surname, given) = field.split_once("<<").unwrap_or((field, ""));
    let surname = trim_filler(surname).replace('<', " ");
    let given = given
        .replace('<', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    (surname, given)
}

pub fn check_digit(data: &str) -> Option<u8> {
    const WEIGHTS: [u32; 3] = [7, 3, 1];
    let mut sum = 0;
    for (index, character) in data.chars().enumerate() {
        let value = match character {
            '0'..='9' | 'A'..='Z' => character.to_digit(36)?,
            '<' => 0,
            _ => return None,
        };
        sum += value * WEIGHTS[index % 3];
    }
    Some(b'0' + (sum % 10) as u8)
}

fn check_digit_matches(data: &str, digit: u8) -> bool {
    let digit = if digit == FILLER { b'0' } else { digit };
    check_digit(data) == Some(digit)
}

fn mrz_date(value: &str, now: DateTime<Utc>, birth: bool) -> Option<NaiveDate> {
    if value.len() != 6 || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let short_year: i32 = value[0..2].parse().ok()?;
    let month: u32 = value[2..4].parse().ok()?;
    let day: u32 = value[4..6].parse().ok()?;
    let parsed_century = if short_year >= 69 { 1900 } else { 2000 };
    NaiveDate::from_ymd_opt(parsed_century + short_year, month, day)?;
    let mut year = short_year + 2000;
    if birth && year > now.year() {
        year -= 100;
    }
    NaiveDate::from_ymd_opt(year, month, 1)?.checked_add_days(Days::new(u64::from(day) - 1))
}
