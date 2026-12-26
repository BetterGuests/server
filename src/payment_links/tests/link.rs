use chrono::NaiveDate;

use crate::payment_links::link::{fills_dates, for_stay, validated};
use crate::third_party_integrations::pms::Guests;

fn day(month: u32, day: u32) -> NaiveDate {
    NaiveDate::from_ymd_opt(2027, month, day).unwrap()
}

fn party() -> Guests {
    Guests {
        adults: 3,
        children: 1,
        infants: 0,
        pets: 1,
    }
}

fn filled(link: &str) -> String {
    for_stay(link, day(3, 5), day(3, 9), Some(party()))
}

#[test]
fn the_booked_dates_replace_the_dates_the_host_picked_whatever_they_are_called() {
    for (pasted, wanted) in [
        (
            "https://stay.example.com/checkout/7?start=2026-01-03&end=2026-01-05&numberOfGuests=2",
            "https://stay.example.com/checkout/7?start=2027-03-05&end=2027-03-09&numberOfGuests=4",
        ),
        (
            "https://booking.example.com/request?property=9&departure=2026-01-05&arrival=2026-01-03&adults=1&children=0&pets=0",
            "https://booking.example.com/request?property=9&departure=2027-03-09&arrival=2027-03-05&adults=3&children=1&pets=1",
        ),
        (
            "https://pay.example.com/en/#/7/2026-01-03,2026-01-05/guests",
            "https://pay.example.com/en/#/7/2027-03-05,2027-03-09/guests",
        ),
        (
            "https://stay.example.com/p?in=2026-01-03&out=2026-01-05&back=in-2026-01-03",
            "https://stay.example.com/p?in=2027-03-05&out=2027-03-09&back=in-2027-03-05",
        ),
    ] {
        assert!(fills_dates(pasted), "{pasted}");
        assert_eq!(filled(pasted), wanted);
    }
}

#[test]
fn a_link_without_exactly_two_dates_opens_as_the_host_saved_it() {
    for link in [
        "https://buy.example.com/abc123",
        "https://stay.example.com/p?from=2026-01-03",
        "https://stay.example.com/p?a=2026-01-03&b=2026-01-05&c=2026-01-09",
        "https://stay.example.com/p?a=2026-13-40&b=2026-01-05",
        "https://stay.example.com/12026-01-031/2026-01-05",
    ] {
        assert!(!fills_dates(link), "{link}");
        assert_eq!(filled(link), link);
    }
}

#[test]
fn an_unknown_party_keeps_the_count_in_the_link() {
    let link = "https://stay.example.com/p?in=2026-01-03&out=2026-01-05&adults=2";
    assert_eq!(
        for_stay(link, day(3, 5), day(3, 9), None),
        "https://stay.example.com/p?in=2027-03-05&out=2027-03-09&adults=2"
    );
}

#[test]
fn only_plain_public_https_links_are_saved() {
    assert_eq!(
        validated("  https://stay.example.com/p?in=2026-01-03 ").unwrap(),
        "https://stay.example.com/p?in=2026-01-03"
    );
    let long = format!("https://stay.example.com/{}", "a".repeat(2000));
    for refused in [
        "",
        "stay.example.com/p",
        "http://stay.example.com/p",
        "javascript:alert(1)",
        "https://localhost/p",
        "https://127.0.0.1/p",
        "https://user:pass@stay.example.com/p",
        "https://stay.example.com:8443/p",
        long.as_str(),
    ] {
        assert!(validated(refused).is_err(), "{refused}");
    }
}
