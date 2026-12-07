use super::super::*;
use super::UTILITY_BILL;

#[test]
fn compare_names_follows_the_reviewer_rules() {
    let cases = [
        (
            "same name in another case",
            "Alexander J Sample",
            "ALEXANDER J SAMPLE",
            NameVerdict::Match,
        ),
        (
            "missing middle name",
            "Alexander James Sample",
            "Alexander Sample",
            NameVerdict::Match,
        ),
        (
            "middle initial with a period",
            "Alexander James Sample",
            "Alexander J. Sample",
            NameVerdict::Match,
        ),
        (
            "different first name, same last",
            "Alexander Sample",
            "Maria Sample",
            NameVerdict::LookCloser,
        ),
        (
            "different last name",
            "Alexander Sample",
            "Alexander Jones",
            NameVerdict::NoMatch,
        ),
        (
            "nothing found",
            "Alexander Sample",
            "",
            NameVerdict::NoMatch,
        ),
    ];
    for (name, expected, found, want) in cases {
        assert_eq!(compare_names(expected, found), want, "{name}");
    }
}

fn assert_found(text: &str, expected: &str, name: &str, verdict: NameVerdict) {
    assert_eq!(find_name(text, expected), (name.to_owned(), verdict));
}

#[test]
fn find_name_picks_the_line_that_best_matches_the_expected_name() {
    assert_found(
        UTILITY_BILL,
        "Jason Coawette",
        "JASON M. COAWETTE",
        NameVerdict::Match,
    );
}

#[test]
fn find_name_reports_a_different_person_as_no_match() {
    let text = "Account holder\nMaria Lopez\nService address";
    assert_found(text, "Maria Sample", "Maria Lopez", NameVerdict::NoMatch);
}

#[test]
fn find_name_ignores_the_column_beside_the_name() {
    let text = "Account holder\nJason Coawette                                  Billing period\n128 Juniper Lane";
    assert_found(text, "Jason Coawette", "Jason Coawette", NameVerdict::Match);
}

#[test]
fn find_name_skips_a_label_on_the_same_line() {
    let text = "Account holder: Jason M. Coawette\n";
    assert_found(
        text,
        "Jason Coawette",
        "Jason M. Coawette",
        NameVerdict::Match,
    );
}

#[test]
fn find_name_does_not_join_a_header_column_to_a_name() {
    let text = "Juniper Valley Power & Water                    SAMPLE - TEST ONLY";
    assert_found(
        text,
        "Alexander Sample",
        "SAMPLE TEST",
        NameVerdict::NoMatch,
    );
}

#[test]
fn find_name_reports_not_found_when_no_line_shares_a_word() {
    assert_found(UTILITY_BILL, "Alexander Sample", "", NameVerdict::NotFound);
}

#[test]
fn find_name_without_an_expected_name_is_not_found() {
    assert_eq!(find_name(UTILITY_BILL, " ").1, NameVerdict::NotFound);
}

fn matches(line1: &str, city: &str, postal_code: &str) -> bool {
    let address = Address {
        line1: line1.to_owned(),
        city: city.to_owned(),
        postal_code: postal_code.to_owned(),
    };
    address_matches(UTILITY_BILL, &address)
}

#[test]
fn address_matches_across_abbreviations_and_zip_plus_four() {
    assert!(matches(
        "4122 East Cathedral Rock Drive",
        "Phoenix",
        "85044"
    ));
}

#[test]
fn address_does_not_match_another_house_number() {
    assert!(!matches(
        "4124 East Cathedral Rock Drive",
        "Phoenix",
        "85044"
    ));
}

#[test]
fn address_does_not_match_the_same_street_in_another_zip() {
    assert!(!matches(
        "4122 East Cathedral Rock Drive",
        "Phoenix",
        "85048"
    ));
}

#[test]
fn address_falls_back_to_the_city_without_a_postal_code() {
    assert!(matches("4122 E Cathedral Rock Dr", "Phoenix", ""));
}

#[test]
fn address_without_a_street_never_matches() {
    assert!(!matches("", "Phoenix", "85044"));
}
