use chrono::{Datelike, Months};

use super::super::*;
use super::{day, instant, years_from};

fn now() -> chrono::DateTime<chrono::Utc> {
    instant(2026, 11, 29, 12)
}

fn good_license() -> LicenseFacts {
    LicenseFacts {
        read: true,
        expires_on: Some(years_from(now(), 3)),
        birth_date: Some(day(1990, 5, 1)),
        jurisdiction: "IL".into(),
        country: "USA".into(),
        ..LicenseFacts::default()
    }
}

fn good_passport() -> PassportFacts {
    PassportFacts {
        read: true,
        mrz: Mrz {
            issuing_state: "USA".into(),
            expires_on: Some(years_from(now(), 5)),
            ..Mrz::default()
        },
    }
}

type Case = (
    &'static str,
    DocumentType,
    Vec<Quality>,
    LicenseFacts,
    PassportFacts,
    Assurance,
    Vec<ReviewReason>,
);

#[test]
fn assess_never_approves_and_explains_what_to_check() {
    use Assurance as A;
    use DocumentType as D;
    use ReviewReason as R;
    let none = LicenseFacts::default;
    let no_passport = PassportFacts::default;
    let expired = LicenseFacts {
        expires_on: now().date_naive().checked_sub_months(Months::new(1)),
        country: String::new(),
        ..good_license()
    };
    let unborn = LicenseFacts {
        birth_date: Some(years_from(now(), 1)),
        country: String::new(),
        ..good_license()
    };
    let miscopied = PassportFacts {
        read: true,
        mrz: Mrz {
            issuing_state: "CAN".into(),
            expires_on: good_passport().mrz.expires_on,
            failed: vec!["document_number".into()],
            ..Mrz::default()
        },
    };
    let blurry = Quality {
        problems: vec!["blurry".into()],
        ..Quality::default()
    };
    let cases: Vec<Case> = vec![
        (
            "readable current license",
            D::DriversLicense,
            vec![],
            good_license(),
            no_passport(),
            A::FormatValidated,
            vec![],
        ),
        (
            "license barcode unreadable",
            D::StateId,
            vec![],
            none(),
            no_passport(),
            A::DocumentReceived,
            vec![R::BarcodeUnreadable],
        ),
        (
            "expired license",
            D::DriversLicense,
            vec![],
            expired,
            no_passport(),
            A::DocumentReadable,
            vec![R::DocumentExpired],
        ),
        (
            "license born in the future",
            D::DriversLicense,
            vec![],
            unborn,
            no_passport(),
            A::DocumentReadable,
            vec![R::FieldsInconsistent],
        ),
        (
            "readable current passport",
            D::Passport,
            vec![],
            none(),
            good_passport(),
            A::FormatValidated,
            vec![],
        ),
        (
            "passport MRZ unreadable",
            D::Passport,
            vec![],
            none(),
            no_passport(),
            A::DocumentReceived,
            vec![R::MrzUnreadable],
        ),
        (
            "passport check digit wrong",
            D::Passport,
            vec![],
            none(),
            miscopied,
            A::DocumentReadable,
            vec![R::MrzCheckFailed],
        ),
        (
            "blurry photo is a hint, not a rejection",
            D::Passport,
            vec![blurry],
            none(),
            good_passport(),
            A::FormatValidated,
            vec![R::QualityLow],
        ),
        (
            "unknown document",
            D::Unknown,
            vec![],
            none(),
            no_passport(),
            A::DocumentReceived,
            vec![R::UnsupportedDocument],
        ),
    ];
    for (name, kind, qualities, license, passport, assurance, reasons) in cases {
        let outcome = assess(kind, &qualities, &license, &passport, now());
        assert_eq!(outcome.assurance, assurance, "{name}");
        assert_eq!(outcome.reasons.len(), reasons.len(), "{name}");
        for reason in reasons {
            assert!(outcome.reasons.contains(&reason), "{name}: {reason}");
        }
    }
}

#[test]
fn assess_keeps_nothing_from_a_license_barcode() {
    let license = LicenseFacts {
        jurisdiction: "CA".into(),
        expires_on: Some(years_from(now(), 2)),
        ..good_license()
    };
    let outcome = assess(
        DocumentType::DriversLicense,
        &[],
        &license,
        &PassportFacts::default(),
        now(),
    );
    assert_eq!(outcome.issuing_region, "");
    assert_eq!(outcome.issuing_country, "");
    assert_eq!(outcome.document_expires, None);
    for (key, value) in &outcome.signals {
        assert!(value.is_boolean(), "signal {key} is {value}");
    }
    assert_eq!(outcome.assurance, Assurance::FormatValidated);
}

#[test]
fn assess_keeps_only_non_identifying_facts() {
    let passport = PassportFacts {
        read: true,
        mrz: Mrz {
            issuing_state: "GBR".into(),
            surname: "SAMPLE".into(),
            given_names: "TEST".into(),
            document_number: "123456789".into(),
            expires_on: Some(day(2031, 7, 14)),
            ..Mrz::default()
        },
    };
    let outcome = assess(
        DocumentType::Passport,
        &[],
        &LicenseFacts::default(),
        &passport,
        now(),
    );
    assert_eq!(outcome.issuing_country, "GBR");
    assert_eq!(outcome.document_expires.map(|date| date.day()), Some(1));
    for value in outcome.signals.values() {
        assert!(value != "SAMPLE" && value != "123456789");
    }
}

#[test]
fn an_id_belonging_to_someone_under_eighteen_is_flagged() {
    let now = instant(2026, 12, 1, 15);
    for (name, born, want) in [
        ("eighteen today", Some(day(2008, 12, 1)), false),
        ("eighteen tomorrow", Some(day(2008, 12, 2)), true),
        ("birth date unread", None, false),
    ] {
        let license = LicenseFacts {
            birth_date: born,
            expires_on: Some(years_from(now, 4)),
            jurisdiction: "AZ".into(),
            ..good_license()
        };
        let passport = PassportFacts {
            read: true,
            mrz: Mrz {
                issuing_state: "USA".into(),
                birth_date: born,
                expires_on: Some(years_from(now, 4)),
                ..Mrz::default()
            },
        };
        for outcome in [
            assess(
                DocumentType::DriversLicense,
                &[],
                &license,
                &PassportFacts::default(),
                now,
            ),
            assess(
                DocumentType::Passport,
                &[],
                &LicenseFacts::default(),
                &passport,
                now,
            ),
        ] {
            assert_eq!(
                outcome.reasons.contains(&ReviewReason::UnderAge),
                want,
                "{name}: {:?}",
                outcome.reasons
            );
            if want {
                assert_ne!(outcome.assurance, Assurance::FormatValidated, "{name}");
            }
        }
    }
}
