use bytes::Bytes;
use chrono::Utc;
use uuid::Uuid;

use super::super::*;
use super::{Fixture, ScriptedReader, day, synthetic_photo, years_from};

fn license_reader() -> ScriptedReader {
    ScriptedReader {
        license: LicenseFacts {
            read: true,
            jurisdiction: "AZ".into(),
            country: "USA".into(),
            birth_date: Some(day(1985, 4, 2)),
            expires_on: Some(years_from(Utc::now(), 3)),
            name: NameParts {
                first: "JASON".into(),
                last: "COAWETTE".into(),
                ..NameParts::default()
            },
        },
        ..ScriptedReader::default()
    }
}

async fn send_license(service: &Service, account: Uuid, first: &str, last: &str) -> Session {
    let started = service
        .start(account, true, POLICY_VERSION, "")
        .await
        .expect("start");
    for side in [Side::Front, Side::Back] {
        service
            .upload(
                account,
                started.session.id,
                DocumentType::DriversLicense,
                side,
                Bytes::from(synthetic_photo()),
                Some(Issuer::new("AZ")),
            )
            .await
            .expect("upload");
    }
    let name = AccountName {
        first: first.into(),
        last: last.into(),
    };
    service
        .submit(account, started.session.id, Issuer::new("AZ"), name)
        .await
        .expect("submit")
}

#[tokio::test]
async fn clean_read_with_matching_name_is_approved_without_a_person() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let guest = fixture.account().await;
    let service = fixture.service(license_reader()).with_auto_approve(true);
    let sent = send_license(&service, guest, "Jason", "Coawette").await;
    assert_eq!(sent.state, State::Verified);
    assert!(fixture.passed_verification(guest).await);
}

#[tokio::test]
async fn name_mismatch_waits_for_a_person() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let guest = fixture.account().await;
    let service = fixture.service(license_reader()).with_auto_approve(true);
    let sent = send_license(&service, guest, "Someone", "Else").await;
    assert_eq!(sent.state, State::ManualReview);
    assert!(!fixture.passed_verification(guest).await);
}

#[tokio::test]
async fn auto_approve_off_leaves_clean_reads_for_a_person() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let guest = fixture.account().await;
    let service = fixture.service(license_reader()).with_auto_approve(false);
    let sent = send_license(&service, guest, "Jason", "Coawette").await;
    assert_eq!(sent.state, State::ManualReview);
}

#[tokio::test]
async fn database_refuses_to_auto_approve_an_unclean_session() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let guest = fixture.account().await;
    let service = fixture.service(license_reader()).with_auto_approve(false);
    let sent = send_license(&service, guest, "Someone", "Else").await;
    assert!(fixture.store.auto_approve(guest, sent.id).await.is_err());
    let other = fixture.account().await;
    let clean = send_license(&service, other, "Jason", "Coawette").await;
    assert!(
        fixture.store.auto_approve(guest, clean.id).await.is_err(),
        "an account auto approved someone else's session"
    );
}
