use chrono::NaiveDate;

use super::Stay;
use crate::third_party_integrations::pms::Guests;

const DATE_LENGTH: usize = 10;

const ADULT_NAMES: [&str; 2] = ["adults", "numberofadults"];
const CHILD_NAMES: [&str; 2] = ["children", "numberofchildren"];
const INFANT_NAMES: [&str; 1] = ["infants"];
const PET_NAMES: [&str; 1] = ["pets"];
const HEADCOUNT_NAMES: [&str; 5] = [
    "guests",
    "numberofguests",
    "guestcount",
    "guestscount",
    "minoccupancy",
];

fn dates_in(link: &str) -> Vec<(usize, NaiveDate)> {
    let bytes = link.as_bytes();
    let digit_at = |index: usize| bytes.get(index).is_some_and(u8::is_ascii_digit);
    let mut found = Vec::new();
    let mut start = 0;
    while start + DATE_LENGTH <= bytes.len() {
        let end = start + DATE_LENGTH;
        let stands_alone = (start == 0 || !digit_at(start - 1)) && !digit_at(end);
        let shaped = (start..end).all(|index| match index - start {
            4 | 7 => bytes[index] == b'-',
            _ => digit_at(index),
        });
        let date = (stands_alone && shaped)
            .then(|| link[start..end].parse::<NaiveDate>().ok())
            .flatten();
        match date {
            Some(date) => {
                found.push((start, date));
                start = end;
            }
            None => start += 1,
        }
    }
    found
}

fn sample_stay(dates: &[(usize, NaiveDate)]) -> Option<(NaiveDate, NaiveDate)> {
    let first = dates.iter().map(|(_, date)| *date).min()?;
    let last = dates.iter().map(|(_, date)| *date).max()?;
    let only_two = dates
        .iter()
        .all(|(_, date)| *date == first || *date == last);
    (first < last && only_two).then_some((first, last))
}

pub fn fills_dates(link: &str) -> bool {
    sample_stay(&dates_in(link)).is_some()
}

fn with_dates(link: &str, starts_on: NaiveDate, ends_on: NaiveDate) -> String {
    let dates = dates_in(link);
    let Some((first, _)) = sample_stay(&dates) else {
        return link.to_owned();
    };
    let mut filled = link.to_owned();
    for (start, sample) in dates {
        let wanted = if sample == first { starts_on } else { ends_on };
        filled.replace_range(start..start + DATE_LENGTH, &wanted.to_string());
    }
    filled
}

fn count_for(name: &str, guests: Guests) -> Option<i64> {
    let name: String = name
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|character| character.to_ascii_lowercase())
        .collect();
    let named = |names: &[&str]| names.contains(&name.as_str());
    if named(&ADULT_NAMES) {
        Some(guests.adults)
    } else if named(&CHILD_NAMES) {
        Some(guests.children)
    } else if named(&INFANT_NAMES) {
        Some(guests.infants)
    } else if named(&PET_NAMES) {
        Some(guests.pets)
    } else if named(&HEADCOUNT_NAMES) {
        Some(guests.adults + guests.children)
    } else {
        None
    }
}

fn with_guests(link: &str, guests: Guests) -> String {
    link.split_inclusive(['?', '&', '#'])
        .map(|part| {
            let (pair, separator) = match part.char_indices().next_back() {
                Some((at, '?' | '&' | '#')) => part.split_at(at),
                _ => (part, ""),
            };
            let counted = pair.split_once('=').and_then(|(name, value)| {
                let numeric = !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit());
                let count = count_for(name, guests).filter(|_| numeric)?;
                Some(format!("{name}={count}{separator}"))
            });
            counted.unwrap_or_else(|| part.to_owned())
        })
        .collect()
}

pub(super) fn for_stay(link: &str, stay: &Stay) -> String {
    with_guests(&with_dates(link, stay.starts_on, stay.ends_on), stay.guests)
}
