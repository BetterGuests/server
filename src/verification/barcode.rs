use std::collections::HashMap;
use std::sync::LazyLock;

use chrono::{DateTime, Days, NaiveDate, NaiveTime, Utc};
use regex::Regex;

use super::{Error, IdName};

pub(super) const MAX_BARCODE_BYTES: usize = 4 << 10;
const BARCODE_FILE_TYPE: &str = "ANSI ";
const CANADA_COUNTRY_CODE: &str = "CAN";
const ELEMENT_ID_LENGTH: usize = 3;
const MAX_NAME_PART_LENGTH: usize = 200;
const BIRTH_DATE_LAYOUT: &str = "%Y-%m-%d";
const EIGHT_DIGITS: usize = 8;

static FIRST_ELEMENT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:DL|ID)(D[A-Z]{2}.*)$").expect("valid license barcode pattern")
});

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LicenseBarcode {
    pub name: IdName,
    pub birth_date: String,
    pub expires_on: String,
    pub document_number: String,
    pub jurisdiction: String,
    pub country: String,
}

#[derive(Clone, Copy)]
enum DateOrder {
    MonthDayYear,
    YearMonthDay,
}

pub fn parse_license_barcode(text: &str) -> Result<LicenseBarcode, Error> {
    if text.len() > MAX_BARCODE_BYTES || !text.starts_with('@') || !text.contains(BARCODE_FILE_TYPE)
    {
        return Err(Error::NotLicenseBarcode);
    }
    let mut elements = barcode_elements(text);
    let name = barcode_name(&elements);
    let mut take = |id: &str| elements.remove(id.as_bytes()).unwrap_or_default();
    let document_number = take("DAQ");
    let jurisdiction = take("DAJ");
    let country = take("DCG");
    let order = if country == CANADA_COUNTRY_CODE {
        DateOrder::YearMonthDay
    } else {
        DateOrder::MonthDayYear
    };
    let birth_date = iso_date(order, &take("DBB")).ok_or(Error::NotLicenseBarcode)?;
    let expires_on = iso_date(order, &take("DBA")).ok_or(Error::NotLicenseBarcode)?;
    if document_number.is_empty() || name.first.is_empty() || name.last.is_empty() {
        return Err(Error::NotLicenseBarcode);
    }
    Ok(LicenseBarcode {
        name,
        birth_date,
        expires_on,
        document_number,
        jurisdiction,
        country,
    })
}

fn barcode_elements(text: &str) -> HashMap<Vec<u8>, String> {
    let mut elements = HashMap::new();
    for mut line in text.split(['\n', '\r']).filter(|line| !line.is_empty()) {
        if line.starts_with(BARCODE_FILE_TYPE)
            && let Some(found) = FIRST_ELEMENT
                .captures(line)
                .and_then(|captures| captures.get(1))
        {
            line = found.as_str();
        }
        let bytes = line.as_bytes();
        if bytes.len() <= ELEMENT_ID_LENGTH {
            continue;
        }
        let (id, raw) = bytes.split_at(ELEMENT_ID_LENGTH);
        elements
            .entry(id.to_vec())
            .or_insert_with(|| barcode_value(&String::from_utf8_lossy(raw)));
    }
    elements
}

fn name_part(value: &str) -> &str {
    let trimmed = value.trim();
    if trimmed.chars().count() > MAX_NAME_PART_LENGTH {
        return "";
    }
    trimmed
}

fn barcode_value(raw: &str) -> String {
    match name_part(raw) {
        "NONE" | "UNAVL" => String::new(),
        value => value.to_owned(),
    }
}

fn barcode_name(elements: &HashMap<Vec<u8>, String>) -> IdName {
    let element = |id: &str| elements.get(id.as_bytes()).cloned().unwrap_or_default();
    let mut name = IdName {
        first: element("DAC"),
        middle: element("DAD"),
        last: element("DCS"),
        suffix: element("DCU"),
    };
    if name.first.is_empty() {
        let given = element("DCT");
        let (first, middle) = given.split_once(',').unwrap_or((&given, ""));
        name.first = first.trim().to_owned();
        if name.middle.is_empty() {
            name.middle = middle.trim().to_owned();
        }
    }
    if !name.last.is_empty() {
        return name;
    }
    let combined = element("DAA");
    let mut parts = combined.split(',').map(str::trim);
    let last = parts.next().unwrap_or_default().to_owned();
    let first = parts.next().unwrap_or_default().to_owned();
    let middle = parts.next().unwrap_or_default().to_owned();
    IdName {
        first,
        middle,
        last,
        suffix: String::new(),
    }
}

fn iso_date(order: DateOrder, value: &str) -> Option<String> {
    if value.len() != EIGHT_DIGITS || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number = |from: usize, to: usize| value[from..to].parse::<u32>().ok();
    let (year, month, day) = match order {
        DateOrder::MonthDayYear => (number(4, 8)?, number(0, 2)?, number(2, 4)?),
        DateOrder::YearMonthDay => (number(0, 4)?, number(4, 6)?, number(6, 8)?),
    };
    let date = NaiveDate::from_ymd_opt(i32::try_from(year).ok()?, month, day)?;
    Some(date.format(BIRTH_DATE_LAYOUT).to_string())
}

impl LicenseBarcode {
    pub fn expired(&self, at: DateTime<Utc>) -> bool {
        NaiveDate::parse_from_str(&self.expires_on, BIRTH_DATE_LAYOUT)
            .ok()
            .and_then(|last_day| last_day.checked_add_days(Days::new(1)))
            .is_none_or(|next_day| at >= next_day.and_time(NaiveTime::MIN).and_utc())
    }
}
