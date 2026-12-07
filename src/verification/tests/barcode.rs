use chrono::{TimeDelta, TimeZone, Utc};

use super::super::barcode::MAX_BARCODE_BYTES;
use super::super::{Error, IdName, LicenseBarcode, parse_license_barcode};

pub(super) const HEADER: &str = "@\n\u{1e}\rANSI 636035090002DL00410288ZI03290015DL";

pub(super) fn barcode_text(elements: &[&str]) -> String {
    format!("{HEADER}{}\r", elements.join("\n"))
}

pub(super) fn american_license() -> Vec<&'static str> {
    vec![
        "DAQD12345678901",
        "DCSMORGAN",
        "DACALEX",
        "DADJAMIE",
        "DCUJR",
        "DBB04091990",
        "DBA04092030",
        "DAJIL",
        "DCGUSA",
    ]
}

fn name(first: &str, middle: &str, last: &str, suffix: &str) -> IdName {
    IdName {
        first: first.to_owned(),
        middle: middle.to_owned(),
        last: last.to_owned(),
        suffix: suffix.to_owned(),
    }
}

#[test]
fn reads_an_american_license() {
    let got = parse_license_barcode(&barcode_text(&american_license())).unwrap();
    let want = LicenseBarcode {
        name: name("ALEX", "JAMIE", "MORGAN", "JR"),
        birth_date: "1990-04-09".to_owned(),
        expires_on: "2030-04-09".to_owned(),
        document_number: "D12345678901".to_owned(),
        jurisdiction: "IL".to_owned(),
        country: "USA".to_owned(),
    };
    assert_eq!(got, want);
}

#[test]
fn reads_canadian_dates_year_first() {
    let got = parse_license_barcode(&barcode_text(&[
        "DAQA1234",
        "DCSROY",
        "DACSAM",
        "DBB19881231",
        "DBA20291231",
        "DAJON",
        "DCGCAN",
    ]))
    .unwrap();
    assert_eq!(got.birth_date, "1988-12-31");
    assert_eq!(got.expires_on, "2029-12-31");
}

#[test]
fn reads_older_combined_names() {
    let got = parse_license_barcode(&barcode_text(&[
        "DAQA1234",
        "DAAMORGAN,ALEX,JAMIE",
        "DBB04091990",
        "DBA04092030",
    ]))
    .unwrap();
    assert_eq!(got.name, name("ALEX", "JAMIE", "MORGAN", ""));
}

#[test]
fn splits_shared_given_names() {
    let got = parse_license_barcode(&barcode_text(&[
        "DAQA1234",
        "DCSMORGAN",
        "DCTALEX,JAMIE",
        "DBB04091990",
        "DBA04092030",
    ]))
    .unwrap();
    assert_eq!(got.name.first, "ALEX");
    assert_eq!(got.name.middle, "JAMIE");
}

#[test]
fn treats_placeholders_as_empty() {
    let got = parse_license_barcode(&barcode_text(&[
        "DAQA1234",
        "DCSMORGAN",
        "DACALEX",
        "DADNONE",
        "DBB04091990",
        "DBA04092030",
    ]))
    .unwrap();
    assert_eq!(got.name.middle, "");
}

#[test]
fn refuses_anything_but_a_complete_license() {
    let oversized = format!("DZZ{}", "A".repeat(MAX_BARCODE_BYTES));
    let mut long = american_license();
    long.push(&oversized);
    let cases = [
        ("empty", String::new()),
        ("a web address", "https://example.com/DLDAQ1".to_owned()),
        (
            "no document number",
            barcode_text(&["DCSMORGAN", "DACALEX", "DBB04091990", "DBA04092030"]),
        ),
        (
            "no name",
            barcode_text(&["DAQA1234", "DBB04091990", "DBA04092030"]),
        ),
        (
            "no birth date",
            barcode_text(&["DAQA1234", "DCSMORGAN", "DACALEX", "DBA04092030"]),
        ),
        (
            "impossible date",
            barcode_text(&[
                "DAQA1234",
                "DCSMORGAN",
                "DACALEX",
                "DBB13451990",
                "DBA04092030",
            ]),
        ),
        (
            "no expiry",
            barcode_text(&["DAQA1234", "DCSMORGAN", "DACALEX", "DBB04091990"]),
        ),
        ("longer than a card", barcode_text(&long)),
        ("header without body", HEADER.to_owned()),
    ];
    for (case, text) in cases {
        assert!(
            matches!(parse_license_barcode(&text), Err(Error::NotLicenseBarcode)),
            "{case}"
        );
    }
}

#[test]
fn a_license_expires_after_its_last_day() {
    let license = LicenseBarcode {
        expires_on: "2030-04-09".to_owned(),
        ..LicenseBarcode::default()
    };
    let last_day = Utc.with_ymd_and_hms(2030, 4, 9, 23, 0, 0).unwrap();
    assert!(!license.expired(last_day));
    assert!(license.expired(last_day + TimeDelta::hours(2)));
}
