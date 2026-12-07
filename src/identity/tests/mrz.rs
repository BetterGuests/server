use chrono::{DateTime, Datelike, Utc};

use super::super::*;
use super::{day, instant};

const ICAO_SPECIMEN: &str =
    "P<UTOERIKSSON<<ANNA<MARIA<<<<<<<<<<<<<<<<<<<\nL898902C36UTO7408122F1204159ZE184226B<<<<<10";

fn now() -> DateTime<Utc> {
    instant(2026, 11, 29, 0)
}

#[test]
fn check_digit_matches_icao_examples() {
    for (data, want) in [
        ("L898902C3", b'6'),
        ("740812", b'2'),
        ("120415", b'9'),
        ("ZE184226B<<<<<", b'1'),
    ] {
        assert_eq!(check_digit(data), Some(want), "{data}");
    }
}

#[test]
fn parses_the_icao_specimen() {
    let mrz = parse_td3(ICAO_SPECIMEN, now()).expect("parse");
    assert!(mrz.checks_pass(), "{:?}", mrz.failed);
    assert_eq!(mrz.issuing_state, "UTO");
    assert_eq!(mrz.surname, "ERIKSSON");
    assert_eq!(mrz.given_names, "ANNA MARIA");
    assert_eq!(mrz.sex, "F");
    assert_eq!(mrz.birth_date, Some(day(1974, 8, 12)));
    assert!(mrz.expires_on.expect("expiry") < now().date_naive());
}

fn synthetic(number: &str, birth: &str, expiry: &str) -> String {
    let pad = |value: &str, length: usize| format!("{value:<<length$}");
    let digit = |value: &str| char::from(check_digit(value).expect("digit")).to_string();
    let first = pad("P<UTOTESTER<<SAMPLE<PERSON", 44);
    let number = pad(number, 9);
    let head = format!(
        "{number}{}UTO{birth}{}X{expiry}{}{}<",
        digit(&number),
        digit(birth),
        digit(expiry),
        "<".repeat(14)
    );
    let composite = [&head[0..10], &head[13..20], &head[21..43]].concat();
    format!("{first}\n{head}{}", digit(&composite))
}

#[test]
fn synthetic_passport_passes() {
    let mrz = parse_td3(&synthetic("X1234567", "900115", "300115"), now()).expect("parse");
    assert!(mrz.checks_pass(), "{mrz:?}");
    assert_eq!(mrz.expires_on.map(|date| date.year()), Some(2030));
    assert_eq!(mrz.birth_date.map(|date| date.year()), Some(1990));
    assert_eq!(mrz.surname, "TESTER");
    assert_eq!(mrz.given_names, "SAMPLE PERSON");
}

#[test]
fn tampered_fields_fail_their_checks() {
    let valid = synthetic("X1234567", "900115", "300115");
    let (first, second) = valid.split_once('\n').expect("two lines");
    let mut second = second.to_owned();
    second.replace_range(21..22, "4");
    let mrz = parse_td3(&format!("{first}\n{second}"), now()).expect("parse");
    assert!(!mrz.checks_pass());
    assert!(mrz.failed.contains(&"expiry_date".to_owned()));
    assert!(mrz.failed.contains(&"composite".to_owned()));
}

#[test]
fn rejects_malformed_zones() {
    for (name, text) in [
        ("one line", "P<UTOERIKSSON<<ANNA".to_owned()),
        ("short line", "P<UTO\nL898902C3".to_owned()),
        ("not passport", ICAO_SPECIMEN.replacen("P<UTO", "I<UTO", 1)),
        ("bad char", ICAO_SPECIMEN.replacen("ANNA", "AN#A", 1)),
    ] {
        assert!(parse_td3(&text, now()).is_err(), "{name}");
    }
}

#[test]
fn normalises_reader_output() {
    let (first, second) = ICAO_SPECIMEN.split_once('\n').expect("two lines");
    let messy = format!("\n  {} \r\n{second}\n\n", first.to_lowercase());
    assert!(parse_td3(&messy, now()).expect("parse").checks_pass());
}
