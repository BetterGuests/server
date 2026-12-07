use std::sync::Arc;

use chrono::{TimeDelta, TimeZone, Utc};
use uuid::Uuid;

use super::super::ical::{add_years, parse_busy_ranges, write_calendar};
use super::super::service::clean_address;
use super::super::*;
use super::{calendar_of, day, event_of};

fn offline_service() -> CalendarService {
    let pool = sqlx::PgPool::connect_lazy("postgres://localhost/unused").unwrap();
    let client = crate::public_web::Client::new(CALENDAR_FETCH_DEADLINE).unwrap();
    CalendarService::new(
        Arc::new(PostgresCalendarStore::new(pool)),
        Arc::new(WebFetcher::new(client)),
    )
}

#[tokio::test]
async fn host_blocks_need_real_future_dates() {
    let mut service = offline_service();
    let now = day("2027-01-10").and_hms_opt(0, 0, 0).unwrap().and_utc() + TimeDelta::hours(20);
    service.now = Arc::new(move || now);

    service
        .host_range("2027-01-10", "2027-01-12")
        .expect("today is blockable");
    for (name, starts_on, ends_on) in [
        ("past", "2027-01-01", "2027-01-03"),
        ("reversed", "2027-02-05", "2027-02-01"),
        ("no nights", "2027-02-05", "2027-02-05"),
        ("too far", "2030-01-01", "2030-01-03"),
        ("not dates", "soon", "later"),
        ("short month", "2027-2-05", "2027-02-08"),
    ] {
        assert!(
            matches!(
                service.host_range(starts_on, ends_on),
                Err(Error::InvalidDates)
            ),
            "{name}"
        );
    }
}

#[test]
fn a_leap_day_rolls_forward_two_years_later() {
    assert_eq!(add_years(day("2028-02-29"), 2), day("2030-03-01"));
}

#[test]
fn busy_dates_are_read_from_the_shapes_rental_sites_send() {
    let data = calendar_of(&[
        event_of(&[
            "UID:a",
            "DTSTART;VALUE=DATE:20270105",
            "DTEND;VALUE=DATE:20270108",
        ]),
        event_of(&[
            "UID:b",
            "DTSTART;TZID=\"America/Denver\":20270110T150000",
            "DTEND:20270112T100000Z",
        ]),
        event_of(&["UID:c", "DTSTART;VALUE=DATE:20270120"]),
        event_of(&["UID:d", "DTSTART;VALUE=DATE:20270201", "DURATION:P1W"]),
        event_of(&[
            "UID:e",
            "DTSTART:2027030",
            " 1",
            "DTEND:20270303",
            "BEGIN:VALARM",
            "DTSTART:20990101",
            "END:VALARM",
        ]),
    ]);

    let got = parse_busy_ranges(&data, day("2027-01-01")).unwrap();

    let want: Vec<Range> = [
        ("2027-01-05", "2027-01-08"),
        ("2027-01-10", "2027-01-12"),
        ("2027-01-20", "2027-01-21"),
        ("2027-02-01", "2027-02-08"),
        ("2027-03-01", "2027-03-03"),
    ]
    .map(|(starts_on, ends_on)| Range {
        starts_on: day(starts_on),
        ends_on: day(ends_on),
    })
    .into();
    assert_eq!(got, want);
}

#[test]
fn cancelled_free_past_and_our_own_events_hold_nothing() {
    let own = format!("UID:{}@better-guests.com", Uuid::new_v4());
    let data = calendar_of(&[
        event_of(&[
            "UID:a",
            "STATUS:CANCELLED",
            "DTSTART:20270105",
            "DTEND:20270108",
        ]),
        event_of(&[
            "UID:b",
            "TRANSP:TRANSPARENT",
            "DTSTART:20270105",
            "DTEND:20270108",
        ]),
        event_of(&["UID:c", "DTSTART:20250105", "DTEND:20250108"]),
        event_of(&[&own, "DTSTART:20270105", "DTEND:20270108"]),
    ]);

    assert_eq!(parse_busy_ranges(&data, day("2027-01-01")).unwrap(), []);
}

#[test]
fn a_cut_off_or_wrong_page_is_refused_so_dates_are_not_opened_by_mistake() {
    let unreadable = calendar_of(&[event_of(&["UID:a", "DTSTART:soon"])]);
    for (name, data) in [
        ("web page", b"<html>Sign in</html>".as_slice()),
        (
            "cut off",
            b"BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nDTSTART:20270105\r\n",
        ),
        (
            "unclosed",
            b"BEGIN:VCALENDAR\r\nBEGIN:VEVENT\r\nEND:VCALENDAR\r\n",
        ),
        ("unreadable", &unreadable),
        ("empty", b""),
    ] {
        assert!(
            matches!(
                parse_busy_ranges(data, day("2027-01-01")),
                Err(Error::NotACalendar)
            ),
            "{name}"
        );
    }
}

#[test]
fn our_calendar_names_no_guest_and_reads_back_as_ours() {
    let data = write_calendar(&[Reservation {
        id: Uuid::new_v4(),
        starts_on: day("2027-01-05"),
        ends_on: day("2027-01-08"),
        created_at: Utc.with_ymd_and_hms(2027, 1, 1, 0, 0, 0).unwrap(),
    }]);

    let text = String::from_utf8(data.clone()).unwrap();
    assert!(
        text.contains(
            "DTSTART;VALUE=DATE:20270105\r\nDTEND;VALUE=DATE:20270108\r\nSUMMARY:Reserved\r\n"
        ),
        "{text}"
    );
    assert!(text.contains("DTSTAMP:20270101T000000Z\r\n"), "{text}");
    assert_eq!(parse_busy_ranges(&data, day("2027-01-01")).unwrap(), []);
}

#[test]
fn only_secure_calendar_links_are_accepted() {
    assert_eq!(
        clean_address(" webcal://site.test/a.ics ").unwrap(),
        "https://site.test/a.ics"
    );
    for address in [
        "http://site.test/a.ics",
        "file:///etc/passwd",
        "https://user:pass@site.test/a",
        "https:site.test/a",
        "https:///a",
        "https://site .test/a",
        "https://site.test:port/a",
        "https://site.test/%zz",
        "nonsense",
        "",
    ] {
        assert!(
            matches!(clean_address(address), Err(Error::InvalidAddress)),
            "{address}"
        );
    }
}
