mod database;
mod fetch;
mod rules;

use chrono::NaiveDate;

fn day(value: &str) -> NaiveDate {
    value.parse().expect("test date")
}

fn calendar_of(events: &[String]) -> Vec<u8> {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\n{}END:VCALENDAR\r\n",
        events.concat()
    )
    .into_bytes()
}

fn event_of(lines: &[&str]) -> String {
    format!("BEGIN:VEVENT\r\n{}\r\nEND:VEVENT\r\n", lines.join("\r\n"))
}
