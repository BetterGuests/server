use chrono::{Days, NaiveDate};

use super::{
    Error, HORIZON_YEARS, MAX_BLOCKS_PER_FEED, MAX_FEED_BYTES, OWN_EVENT_SUFFIX, Range, Reservation,
};

const CALENDAR_DATE: &str = "%Y%m%d";
const CALENDAR_STAMP: &str = "%Y%m%dT%H%M%SZ";
const CALENDAR_DATE_LENGTH: usize = 8;
const FOLDED_LINE_LENGTH: usize = 75;
const BYTE_ORDER_MARK: &[u8] = b"\xef\xbb\xbf";

#[derive(Default)]
struct Event {
    uid: String,
    start: String,
    end: String,
    duration: String,
    cancelled: bool,
    free: bool,
}

pub(super) fn add_years(date: NaiveDate, years: i32) -> NaiveDate {
    use chrono::Datelike;
    NaiveDate::from_ymd_opt(date.year() + years, date.month(), 1)
        .and_then(|first| first.checked_add_days(Days::new(u64::from(date.day0()))))
        .unwrap_or(NaiveDate::MAX)
}

fn next_day(date: NaiveDate, days: u64) -> NaiveDate {
    date.checked_add_days(Days::new(days))
        .unwrap_or(NaiveDate::MAX)
}

pub(super) fn parse_busy_ranges(data: &[u8], today: NaiveDate) -> Result<Vec<Range>, Error> {
    let lines = unfold(data)?;
    let framed = lines
        .first()
        .is_some_and(|line| line.eq_ignore_ascii_case(b"BEGIN:VCALENDAR"))
        && lines
            .last()
            .is_some_and(|line| line.eq_ignore_ascii_case(b"END:VCALENDAR"));
    if !framed {
        return Err(Error::NotACalendar);
    }
    let horizon = add_years(today, HORIZON_YEARS);
    let mut ranges = Vec::new();
    let mut current: Option<Event> = None;
    let mut nested = 0usize;
    for line in &lines {
        let (name, value) = property(line);
        if name == "BEGIN" && value.eq_ignore_ascii_case("VEVENT") {
            current = Some(Event::default());
            continue;
        }
        let Some(event) = current.as_mut() else {
            continue;
        };
        match name.as_str() {
            "BEGIN" => nested += 1,
            "END" if nested > 0 => nested -= 1,
            "END" => {
                if let Some(held) = event.held()?
                    && held.ends_on > today
                    && held.starts_on < horizon
                {
                    ranges.push(held);
                }
                if ranges.len() > MAX_BLOCKS_PER_FEED {
                    return Err(Error::TooLarge);
                }
                current = None;
            }
            _ if nested == 0 => event.read(&name, value),
            _ => {}
        }
    }
    if current.is_some() {
        return Err(Error::NotACalendar);
    }
    Ok(ranges)
}

fn unfold(data: &[u8]) -> Result<Vec<Vec<u8>>, Error> {
    let data = data.strip_prefix(BYTE_ORDER_MARK).unwrap_or(data);
    let mut lines: Vec<Vec<u8>> = Vec::new();
    for mut line in data.split(|byte| *byte == b'\n') {
        if line.len() >= MAX_FEED_BYTES {
            return Err(Error::NotACalendar);
        }
        while let Some(shorter) = line.strip_suffix(b"\r") {
            line = shorter;
        }
        match (line.split_first(), lines.last_mut()) {
            (None, _) => {}
            (Some((b' ' | b'\t', rest)), Some(previous)) => previous.extend_from_slice(rest),
            _ => lines.push(line.to_vec()),
        }
    }
    Ok(lines)
}

fn property(line: &[u8]) -> (String, String) {
    let mut quoted = false;
    for (index, byte) in line.iter().enumerate() {
        match byte {
            b'"' => quoted = !quoted,
            b':' if !quoted => {
                let name = line[..index]
                    .split(|byte| *byte == b';')
                    .next()
                    .unwrap_or_default();
                return (
                    String::from_utf8_lossy(name).to_uppercase(),
                    String::from_utf8_lossy(&line[index + 1..])
                        .trim()
                        .to_owned(),
                );
            }
            _ => {}
        }
    }
    (String::new(), String::new())
}

impl Event {
    fn read(&mut self, name: &str, value: String) {
        match name {
            "UID" => self.uid = value,
            "DTSTART" => self.start = value,
            "DTEND" => self.end = value,
            "DURATION" => self.duration = value,
            "STATUS" => self.cancelled = value.eq_ignore_ascii_case("CANCELLED"),
            "TRANSP" => self.free = value.eq_ignore_ascii_case("TRANSPARENT"),
            _ => {}
        }
    }

    fn held(&self) -> Result<Option<Range>, Error> {
        if self.cancelled || self.free || self.uid.ends_with(OWN_EVENT_SUFFIX) {
            return Ok(None);
        }
        let starts_on = date_of(&self.start)?;
        let mut ends_on = if self.end.is_empty() {
            next_day(starts_on, days_in(&self.duration))
        } else {
            date_of(&self.end)?
        };
        if ends_on <= starts_on {
            ends_on = next_day(starts_on, 1);
        }
        Ok(Some(Range { starts_on, ends_on }))
    }
}

fn date_of(value: &str) -> Result<NaiveDate, Error> {
    let digits = value
        .get(..CALENDAR_DATE_LENGTH)
        .filter(|prefix| prefix.bytes().all(|byte| byte.is_ascii_digit()))
        .ok_or(Error::NotACalendar)?;
    let number = |range: std::ops::Range<usize>| digits[range].parse::<u32>().ok();
    number(0..4)
        .zip(number(4..6))
        .zip(number(6..8))
        .and_then(|((year, month), day)| NaiveDate::from_ymd_opt(year as i32, month, day))
        .ok_or(Error::NotACalendar)
}

fn days_in(duration: &str) -> u64 {
    let duration = duration.to_uppercase();
    let duration = duration.strip_prefix('+').unwrap_or(&duration);
    let duration = duration.strip_prefix('P').unwrap_or(duration);
    for (suffix, days) in [('W', 7i64), ('D', 1i64)] {
        let Some((number, _)) = duration.split_once(suffix) else {
            continue;
        };
        if let Ok(count) = number.parse::<i64>()
            && count > 0
        {
            let total = count.wrapping_mul(days).min(366 * i64::from(HORIZON_YEARS));
            return u64::try_from(total).unwrap_or(0);
        }
    }
    0
}

pub(super) fn write_calendar(reservations: &[Reservation]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut line = |text: String| {
        let mut rest = text.into_bytes();
        while rest.len() > FOLDED_LINE_LENGTH {
            let tail = rest.split_off(FOLDED_LINE_LENGTH);
            out.extend_from_slice(&rest);
            out.extend_from_slice(b"\r\n");
            rest = [b" ".as_slice(), &tail].concat();
        }
        out.extend_from_slice(&rest);
        out.extend_from_slice(b"\r\n");
    };
    line("BEGIN:VCALENDAR".to_owned());
    line("VERSION:2.0".to_owned());
    line("PRODID:-//Better Guests//Calendar//EN".to_owned());
    line("CALSCALE:GREGORIAN".to_owned());
    for held in reservations {
        line("BEGIN:VEVENT".to_owned());
        line(format!("UID:{}{OWN_EVENT_SUFFIX}", held.id));
        line(format!(
            "DTSTAMP:{}",
            held.created_at.format(CALENDAR_STAMP)
        ));
        line(format!(
            "DTSTART;VALUE=DATE:{}",
            held.starts_on.format(CALENDAR_DATE)
        ));
        line(format!(
            "DTEND;VALUE=DATE:{}",
            held.ends_on.format(CALENDAR_DATE)
        ));
        line("SUMMARY:Reserved".to_owned());
        line("END:VEVENT".to_owned());
    }
    line("END:VCALENDAR".to_owned());
    out
}
