use std::sync::Arc;

use bytes::Bytes;
use uuid::Uuid;

use super::super::barcode_law::{required_sides, valid_issuer};
use super::super::*;
use super::{MemoryObjects, ScriptedReader, day, storeless};

pub(super) fn missouri_license() -> LicenseFacts {
    LicenseFacts {
        read: true,
        jurisdiction: "MO".into(),
        country: "USA".into(),
        expires_on: Some(super::years_from(chrono::Utc::now(), 2)),
        birth_date: Some(day(1990, 1, 2)),
        ..LicenseFacts::default()
    }
}

pub(super) fn photo_document(side: Side, key: &str) -> Document {
    Document {
        id: Uuid::new_v4(),
        session_id: Uuid::new_v4(),
        side,
        object_key: key.to_owned(),
        size_bytes: 0,
        width: 0,
        height: 0,
        quality: Quality::default(),
        created_at: chrono::Utc::now(),
        deleted: false,
    }
}

#[tokio::test]
async fn barcodes_are_read_only_where_the_law_and_the_guest_allow() {
    let objects = Arc::new(MemoryObjects::default());
    let documents = [
        photo_document(Side::Front, "f"),
        photo_document(Side::Back, "b"),
    ];
    for document in &documents {
        objects
            .write(&document.object_key, "image/jpeg", &[1])
            .await
            .expect("write");
    }
    let issuer = |region: &str| Issuer::new(region);
    let texas = LicenseFacts {
        jurisdiction: "TX".into(),
        ..missouri_license()
    };
    let opted_out = Issuer {
        region: "MO".into(),
        skip_barcode: true,
    };
    for (name, issuer, barcode, want_reads, withheld) in [
        (
            "Missouri is read",
            issuer("MO"),
            missouri_license(),
            1,
            false,
        ),
        (
            "Texas is never read",
            issuer("TX"),
            missouri_license(),
            0,
            true,
        ),
        (
            "Virginia is never read",
            issuer("VA"),
            missouri_license(),
            0,
            true,
        ),
        (
            "Oregon is never read",
            issuer("or"),
            missouri_license(),
            0,
            true,
        ),
        (
            "Nebraska is never read",
            issuer("NE"),
            missouri_license(),
            0,
            true,
        ),
        (
            "a guest who opts out is never read",
            opted_out,
            missouri_license(),
            0,
            true,
        ),
        (
            "no answer reads as before",
            Issuer::default(),
            missouri_license(),
            1,
            false,
        ),
        (
            "a Texas barcode under a wrong answer is dropped unused",
            issuer("MO"),
            texas,
            1,
            true,
        ),
    ] {
        let reader = ScriptedReader {
            license: barcode,
            ..ScriptedReader::default()
        };
        let service = Service::new(
            Arc::new(super::NoStore),
            Some(objects.clone()),
            Some(Arc::new(reader.clone())),
        );
        let (outcome, license_state) = service
            .process(
                DocumentType::DriversLicense,
                &documents,
                &issuer,
                &AccountName::default(),
            )
            .await
            .expect(name);
        assert_eq!(reader.reads(), want_reads, "{name}");
        assert_eq!(
            outcome.signals.contains_key("barcode_not_scanned"),
            withheld,
            "{name}"
        );
        if withheld {
            assert_eq!(license_state, "", "{name}");
            assert_eq!(outcome.assurance, Assurance::DocumentReceived, "{name}");
        }
    }
}

#[test]
fn only_the_front_is_collected_when_the_barcode_wont_be_read() {
    assert_eq!(
        required_sides(Some(DocumentType::DriversLicense), &Issuer::new("MO")),
        [Side::Front, Side::Back]
    );
    let opted_out = Issuer {
        region: "MO".into(),
        skip_barcode: true,
    };
    for issuer in [Issuer::new("TX"), Issuer::new("NE"), opted_out] {
        assert_eq!(
            required_sides(Some(DocumentType::StateId), &issuer),
            [Side::Front],
            "{issuer:?}"
        );
    }
    assert_eq!(
        required_sides(Some(DocumentType::Passport), &Issuer::new("TX")),
        [Side::Passport]
    );
}

#[tokio::test]
async fn passport_only_states_refuse_license_photos_before_anything_is_stored() {
    let objects = Arc::new(MemoryObjects::default());
    let service = storeless(Some(objects.clone()));
    let upload = |side, region: &str| {
        service.upload(
            Uuid::new_v4(),
            Uuid::new_v4(),
            DocumentType::DriversLicense,
            side,
            Bytes::from_static(&[0xFF, 0xD8, 0xFF]),
            Some(Issuer::new(region)),
        )
    };
    for region in ["NH", "RI"] {
        assert!(
            matches!(upload(Side::Front, region).await, Err(Error::PassportOnly)),
            "{region}"
        );
    }
    assert!(matches!(
        upload(Side::Back, "TX").await,
        Err(Error::WrongSide)
    ));
    assert_eq!(objects.count(), 0, "a refused photo was stored");
}

#[test]
fn issuer_codes() {
    for good in ["NH", "MO", "ON"] {
        assert!(valid_issuer(good), "{good} refused");
    }
    for bad in ["", "nh", "N", "NHX", "1A"] {
        assert!(!valid_issuer(bad), "{bad:?} accepted");
    }
}
