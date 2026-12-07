use std::sync::LazyLock;

use chrono::{DateTime, NaiveDate, Utc};
use regex::Regex;

macro_rules! month_pattern {
    () => {
        r"(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)[a-z]*\.?"
    };
}

fn pattern(expression: &str) -> Regex {
    Regex::new(expression).expect("date pattern")
}

static MONTH_FIRST: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"(?i)(?-u:\b)",
        month_pattern!(),
        r"[\t\n\f\r ]+([0-9]{1,2}),?[\t\n\f\r ]+([0-9]{4})(?-u:\b)"
    ))
});
static DAY_FIRST: LazyLock<Regex> = LazyLock::new(|| {
    pattern(concat!(
        r"(?i)(?-u:\b)([0-9]{1,2})[\t\n\f\r ]+",
        month_pattern!(),
        r",?[\t\n\f\r ]+([0-9]{4})(?-u:\b)"
    ))
});
static SLASH: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?-u:\b)([0-9]{1,2})/([0-9]{1,2})/([0-9]{4})(?-u:\b)"));
static ISO: LazyLock<Regex> =
    LazyLock::new(|| pattern(r"(?-u:\b)([0-9]{4})-([0-9]{2})-([0-9]{2})(?-u:\b)"));

fn calendar_date(year: &str, month: u32, day: &str) -> Option<NaiveDate> {
    NaiveDate::from_ymd_opt(year.parse().ok()?, month, day.parse().ok()?)
}

fn named_month(name: &str) -> Option<u32> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    let short = name.get(..3)?.to_lowercase();
    let index = MONTHS.iter().position(|month| *month == short)?;
    u32::try_from(index + 1).ok()
}

fn dates_in(text: &str) -> Vec<NaiveDate> {
    let month_first = MONTH_FIRST.captures_iter(text).filter_map(|found| {
        let [month, day, year] = found.extract().1;
        calendar_date(year, named_month(month)?, day)
    });
    let day_first = DAY_FIRST.captures_iter(text).filter_map(|found| {
        let [day, month, year] = found.extract().1;
        calendar_date(year, named_month(month)?, day)
    });
    let slash = SLASH.captures_iter(text).filter_map(|found| {
        let [month, day, year] = found.extract().1;
        calendar_date(year, month.parse().ok()?, day)
    });
    let iso = ISO.captures_iter(text).filter_map(|found| {
        let [year, month, day] = found.extract().1;
        calendar_date(year, month.parse().ok()?, day)
    });
    month_first
        .chain(day_first)
        .chain(slash)
        .chain(iso)
        .collect()
}

pub fn latest_date(text: &str, not_after: DateTime<Utc>) -> Option<NaiveDate> {
    let limit = not_after.date_naive();
    let earliest = NaiveDate::from_ymd_opt(1, 1, 1)?;
    dates_in(text)
        .into_iter()
        .filter(|date| *date <= limit && *date > earliest)
        .max()
}
