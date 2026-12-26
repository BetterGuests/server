use chrono::{DateTime, TimeDelta, Utc};

use super::*;
use crate::host_payouts::signature::sign;

const SECRET: &str = "whsec_repull";
const BODY: &str = r#"{"type":"reservation.created"}"#;

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_798_000_000, 0).unwrap()
}

fn check(header: &str, body: &str) -> Result<(), BadSignature> {
    verify_signature(SECRET, header, body.as_bytes(), now())
}

#[test]
fn a_good_signature_is_accepted() {
    assert_eq!(check(&sign(SECRET, now(), BODY), BODY), Ok(()));
}

#[test]
fn a_known_signature_made_outside_our_code_is_accepted() {
    let header = concat!(
        "t=1798000000,v1=",
        "2fafd1edfec69fba9115ac572dfd0dffb4afc4649264c5c0c971c3a7caa46215"
    );
    assert_eq!(check(header, BODY), Ok(()));
}

#[test]
fn a_bad_signature_is_refused() {
    let good = sign(SECRET, now(), BODY);
    assert_eq!(check(&good, "{}"), Err(BadSignature::Wrong));
    let other = sign("whsec_other", now(), BODY);
    assert_eq!(check(&other, BODY), Err(BadSignature::Wrong));
    let (_, signed) = good.split_once(',').unwrap();
    let moved = format!("t={},{signed}", now().timestamp() + 1);
    assert_eq!(check(&moved, BODY), Err(BadSignature::Wrong));
    let cut_short = &good[..good.len() - 2];
    assert_eq!(check(cut_short, BODY), Err(BadSignature::Wrong));
    for header in [
        "",
        "v1=00",
        "t=1798000000",
        "t=soon,v1=00",
        "t=1798000000,v1=zz",
    ] {
        assert_eq!(
            check(header, BODY),
            Err(BadSignature::Unreadable),
            "{header}"
        );
    }
    assert_eq!(
        verify_signature("", &sign("", now(), BODY), BODY.as_bytes(), now()),
        Err(BadSignature::Wrong),
        "no secret set"
    );
}

#[test]
fn a_signature_outside_five_minutes_is_refused() {
    for (seconds, outcome) in [
        (-300, Ok(())),
        (300, Ok(())),
        (-301, Err(BadSignature::TooOld)),
        (301, Err(BadSignature::TooOld)),
    ] {
        let header = sign(SECRET, now() + TimeDelta::seconds(seconds), BODY);
        assert_eq!(check(&header, BODY), outcome, "{seconds}");
    }
}
