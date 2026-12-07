use chrono::{TimeZone, Utc};

use super::super::authority::checked_submission;
use super::super::*;

type Change = fn(&mut Submission);

fn managed() -> Submission {
    Submission {
        relationship: PROPERTY_MANAGER.to_owned(),
        document_type: DEED.to_owned(),
        object_key: "a".to_owned(),
        attachments: vec![SubmittedAttachment {
            kind: MANAGEMENT_AGREEMENT.to_owned(),
            object_key: "b".to_owned(),
        }],
        owner_name: "Sam Owner".to_owned(),
        owner_contact: "sam@example.test".to_owned(),
        expires_on: "2027-11-25".to_owned(),
    }
}

#[test]
fn checked_submissions() {
    let today = Utc.with_ymd_and_hms(2026, 11, 25, 12, 0, 0).unwrap();
    let cases: [(&str, Change, &str); 12] = [
        ("a complete manager submission", |_| {}, ""),
        (
            "permission ending today still counts",
            |s| s.expires_on = "2026-11-25".into(),
            "",
        ),
        (
            "unknown connection",
            |s| s.relationship = "friend".into(),
            "choose how you are connected to this home",
        ),
        (
            "a manager cannot use a lease",
            |s| s.document_type = LEASE.into(),
            "that document does not work for your connection to this home",
        ),
        (
            "missing agreement",
            |s| s.attachments.clear(),
            "add each required document once",
        ),
        (
            "someone else's paperwork",
            |s| s.attachments[0].kind = LANDLORD_PERMISSION.into(),
            "add each required document once",
        ),
        (
            "missing owner",
            |s| s.owner_name = " ".into(),
            "add the owner's name and an email or phone number",
        ),
        (
            "missing contact",
            |s| s.owner_contact.clear(),
            "add the owner's name and an email or phone number",
        ),
        (
            "ended permission",
            |s| s.expires_on = "2026-11-24".into(),
            "add the date your permission ends, in the future",
        ),
        (
            "no end date",
            |s| s.expires_on.clear(),
            "add the date your permission ends, in the future",
        ),
        (
            "a short date",
            |s| s.expires_on = "2027-1-5".into(),
            "add the date your permission ends, in the future",
        ),
        (
            "an impossible date",
            |s| s.expires_on = "2027-02-30".into(),
            "add the date your permission ends, in the future",
        ),
    ];
    for (name, change, want) in cases {
        let mut submission = managed();
        change(&mut submission);
        let got = checked_submission(submission, today)
            .err()
            .map(|error| error.to_string())
            .unwrap_or_default();
        assert_eq!(got, want, "{name}");
    }
}

#[test]
fn an_owner_submission_keeps_no_third_party_details() {
    let submission = Submission {
        document_type: DEED.to_owned(),
        owner_name: "Someone".to_owned(),
        owner_contact: "x@example.test".to_owned(),
        ..Submission::default()
    };

    let checked = checked_submission(submission, Utc::now()).unwrap();

    assert_eq!(checked.relationship, OWNER);
    assert_eq!(checked.owner_name, "");
    assert_eq!(checked.owner_contact, "");
}
