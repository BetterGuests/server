use bytes::Bytes;

use super::super::*;
use super::barcode_law::missouri_license;
use super::{Fixture, ScriptedReader, synthetic_photo};

#[tokio::test]
async fn a_texas_license_is_checked_from_the_front_alone() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let guest = fixture.account().await;
    let reader = ScriptedReader {
        license: missouri_license(),
        ..ScriptedReader::default()
    };
    let service = fixture.service(reader.clone());
    let started = service
        .start(guest, true, POLICY_VERSION, "")
        .await
        .expect("start");
    let session_id = started.session.id;
    let texas = Issuer::new("TX");
    service
        .upload(
            guest,
            session_id,
            DocumentType::DriversLicense,
            Side::Front,
            Bytes::from(synthetic_photo()),
            Some(texas.clone()),
        )
        .await
        .expect("upload");
    let early = service
        .submit(guest, session_id, Issuer::new("MO"), AccountName::default())
        .await;
    assert!(matches!(early, Err(Error::SidesMissing)));
    let done = service
        .submit(guest, session_id, texas, AccountName::default())
        .await
        .expect("submit");
    assert_eq!(done.state, State::ManualReview);
    assert_eq!(reader.reads(), 0);
}
