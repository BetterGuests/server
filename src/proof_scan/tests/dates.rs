use chrono::{NaiveDate, TimeZone, Utc};

use super::super::latest_date;

#[test]
fn latest_dates() {
    let scanned = Utc.with_ymd_and_hms(2026, 11, 26, 18, 30, 0).unwrap();
    let day = |year, month, day| NaiveDate::from_ymd_opt(year, month, day);
    let cases = [
        (
            "statement and due dates on a bill",
            "Statement date: Nov 3, 2026\nBilling period Oct 1 - Oct 31, 2026\nTotal due Nov 24, 2026",
            day(2026, 11, 24),
        ),
        (
            "a due date after the scan is ignored",
            "Statement date: November 3, 2026\nPay by Dec. 1, 2026",
            day(2026, 11, 3),
        ),
        (
            "the scan day itself counts",
            "Issued Nov 26, 2026",
            day(2026, 11, 26),
        ),
        ("day before month", "Issued 14 Sept 2026", day(2026, 9, 14)),
        ("US slashes", "Bill date 10/07/2026", day(2026, 10, 7)),
        ("ISO dates", "printed 2026-08-19", day(2026, 8, 19)),
        (
            "impossible dates are skipped",
            "Due 02/30/2026 or Feb 30, 2026",
            None,
        ),
        ("no dates", "Juniper Valley Power & Water", None),
    ];
    for (name, text, want) in cases {
        assert_eq!(latest_date(text, scanned), want, "{name}");
    }
}
