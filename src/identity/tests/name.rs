use super::super::*;
use super::{day, instant};

fn parts(first: &str, middle: &str, last: &str) -> NameParts {
    NameParts {
        first: first.into(),
        middle: middle.into(),
        last: last.into(),
        suffix: String::new(),
    }
}

fn typed(first: &str, last: &str) -> AccountName {
    AccountName {
        first: first.into(),
        last: last.into(),
    }
}

#[test]
fn names_are_matched_like_a_reviewer_would() {
    for (name, document, account, want) in [
        (
            "same name",
            parts("JASON", "", "COAWETTE"),
            typed("Jason", "Coawette"),
            true,
        ),
        (
            "middle name on the card",
            parts("JASON", "LEE", "COAWETTE"),
            typed("Jason", "Coawette"),
            true,
        ),
        (
            "accents and case",
            parts("JOSE", "", "GARCIA"),
            typed("Jos\u{e9}", "Garc\u{ed}a"),
            true,
        ),
        (
            "hyphenated surname typed in full",
            parts("ANA", "", "SMITH-JONES"),
            typed("Ana", "Smith-Jones"),
            true,
        ),
        (
            "card shows only one surname",
            parts("ANA", "", "JONES"),
            typed("Ana", "Smith Jones"),
            true,
        ),
        (
            "typed first is the card's middle name",
            parts("JAMES", "ROBERT", "LEE"),
            typed("Robert", "Lee"),
            true,
        ),
        (
            "different surname",
            parts("JASON", "", "SMITH"),
            typed("Jason", "Coawette"),
            false,
        ),
        (
            "different first name",
            parts("MICHAEL", "", "COAWETTE"),
            typed("Mike", "Coawette"),
            false,
        ),
        (
            "partial surname does not match",
            parts("JASON", "", "COAWETTES"),
            typed("Jason", "Coawette"),
            false,
        ),
        (
            "card without a name",
            parts("", "", ""),
            typed("Jason", "Coawette"),
            false,
        ),
        (
            "account without a name",
            parts("JASON", "", "COAWETTE"),
            typed("", ""),
            false,
        ),
        (
            "account with only a first name",
            parts("JASON", "", "COAWETTE"),
            typed("Jason", ""),
            false,
        ),
    ] {
        assert_eq!(names_match(&document, &account), want, "{name}");
    }
}

fn clean_license() -> LicenseFacts {
    LicenseFacts {
        read: true,
        jurisdiction: "AZ".into(),
        country: "USA".into(),
        birth_date: Some(day(1985, 4, 2)),
        expires_on: Some(day(2030, 4, 2)),
        name: parts("JASON", "", "COAWETTE"),
    }
}

fn checked(license: &LicenseFacts, account: &AccountName) -> Outcome {
    let passport = PassportFacts::default();
    let kind = DocumentType::DriversLicense;
    assess(kind, &[], license, &passport, instant(2026, 12, 2, 0))
        .with_name_check(kind, license, &passport, account)
}

#[test]
fn clean_license_with_matching_name_is_auto_approvable() {
    let outcome = checked(&clean_license(), &typed("Jason", "Coawette"));
    assert!(outcome.clean_match(), "{outcome:?}");
}

#[test]
fn name_mismatch_goes_to_a_person() {
    let outcome = checked(&clean_license(), &typed("Someone", "Else"));
    assert!(!outcome.clean_match());
    assert_eq!(outcome.reasons, [ReviewReason::NameMismatch]);
}

#[test]
fn missing_account_name_goes_to_a_person() {
    let outcome = checked(&clean_license(), &AccountName::default());
    assert!(!outcome.clean_match());
    assert_eq!(outcome.reasons.first(), Some(&ReviewReason::NameMissing));
}

#[test]
fn expired_license_with_matching_name_is_not_auto_approvable() {
    let license = LicenseFacts {
        expires_on: Some(day(2025, 1, 1)),
        ..clean_license()
    };
    assert!(!checked(&license, &typed("Jason", "Coawette")).clean_match());
}

#[test]
fn unread_barcode_is_never_auto_approvable() {
    let outcome = checked(&LicenseFacts::default(), &typed("Jason", "Coawette"));
    assert!(!outcome.clean_match());
}
