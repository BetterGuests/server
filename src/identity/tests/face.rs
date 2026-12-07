use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use uuid::Uuid;

use super::super::face::{us_state, with_face_comparison};
use super::super::*;
use super::barcode_law::photo_document;
use super::{MemoryObjects, storeless};

pub(super) fn allowed() -> Vec<String> {
    vec!["CA".to_owned()]
}

pub(super) type Seen = Arc<Mutex<(Option<Vec<u8>>, Option<Vec<u8>>)>>;

#[derive(Clone)]
pub(super) struct ScriptedFaces {
    pub comparison: FaceComparison,
    pub fails: bool,
    pub crashes: bool,
    pub seen: Seen,
}

pub(super) fn comparing(score: f64) -> ScriptedFaces {
    answering(FaceMatchStatus::Compared, score)
}

fn answering(status: FaceMatchStatus, score: f64) -> ScriptedFaces {
    ScriptedFaces {
        comparison: FaceComparison {
            status,
            score,
            several_faces_in_selfie: false,
        },
        fails: false,
        crashes: false,
        seen: Seen::default(),
    }
}

#[async_trait]
impl FaceComparer for ScriptedFaces {
    async fn compare(
        &self,
        document_photo: &[u8],
        selfie: &[u8],
    ) -> anyhow::Result<FaceComparison> {
        assert!(!self.crashes, "model failure");
        *self.seen.lock().expect("seen") = (Some(document_photo.to_vec()), Some(selfie.to_vec()));
        if self.fails {
            anyhow::bail!("failed");
        }
        Ok(self.comparison)
    }
}

pub(super) async fn photos_for(objects: &MemoryObjects, sides: &[(Side, &str)]) -> Vec<Document> {
    let mut documents = Vec::new();
    for (side, content) in sides {
        let key = Uuid::new_v4().to_string();
        objects
            .write(&key, "image/jpeg", content.as_bytes())
            .await
            .expect("write");
        documents.push(photo_document(*side, &key));
    }
    documents
}

fn comparing_service(objects: &Arc<MemoryObjects>, faces: ScriptedFaces) -> Service {
    storeless(Some(objects.clone())).with_face_comparer(Arc::new(faces), allowed())
}

#[tokio::test]
async fn the_selfie_is_compared_with_the_printed_photo_only() {
    for (kind, printed) in [
        (DocumentType::DriversLicense, Side::Front),
        (DocumentType::StateId, Side::Front),
        (DocumentType::Passport, Side::Passport),
    ] {
        let objects = Arc::new(MemoryObjects::default());
        let faces = comparing(0.5);
        let seen = faces.seen.clone();
        let service = comparing_service(&objects, faces);
        let mut sides = vec![(printed, "printed photo"), (Side::Selfie, "selfie")];
        if kind != DocumentType::Passport {
            sides.push((Side::Back, "barcode"));
        }
        let documents = photos_for(&objects, &sides).await;
        let found = service.compare_faces(kind, &documents).await;
        assert_eq!(found.status, FaceMatchStatus::Compared, "{kind}");
        let (document_photo, selfie) = seen.lock().expect("seen").clone();
        assert_eq!(document_photo.as_deref(), Some(&b"printed photo"[..]));
        assert_eq!(selfie.as_deref(), Some(&b"selfie"[..]));
    }
}

#[tokio::test]
async fn a_comparison_that_fails_leaves_no_score() {
    let both = [(Side::Passport, "page"), (Side::Selfie, "selfie")];
    let failing = ScriptedFaces {
        fails: true,
        ..comparing(0.9)
    };
    let crashing = ScriptedFaces {
        crashes: true,
        ..comparing(0.9)
    };
    for (name, faces, photos) in [
        ("error", failing, &both[..]),
        ("crash", crashing, &both[..]),
        (
            "unavailable status",
            answering(FaceMatchStatus::Unavailable, 0.9),
            &both[..],
        ),
        ("impossible score", comparing(3.0), &both[..]),
        ("not a number", comparing(f64::NAN), &both[..]),
        ("no selfie", comparing(0.9), &both[..1]),
    ] {
        let objects = Arc::new(MemoryObjects::default());
        let service = comparing_service(&objects, faces);
        let documents = photos_for(&objects, photos).await;
        let found = service
            .compare_faces(DocumentType::Passport, &documents)
            .await;
        assert_eq!(found.status, FaceMatchStatus::Unavailable, "{name}");
        assert_eq!(found.score, None, "{name}");
    }
}

#[tokio::test]
async fn a_score_is_rounded_and_no_face_carries_none() {
    let objects = Arc::new(MemoryObjects::default());
    let documents = photos_for(
        &objects,
        &[(Side::Passport, "page"), (Side::Selfie, "selfie")],
    )
    .await;
    let mut faces = comparing(0.514_499_9);
    faces.comparison.several_faces_in_selfie = true;
    let found = comparing_service(&objects, faces)
        .compare_faces(DocumentType::Passport, &documents)
        .await;
    assert_eq!(found.score, Some(0.514));
    assert!(found.several_faces_in_selfie);
    let faces = answering(FaceMatchStatus::NotFoundInSelfie, 0.7);
    let found = comparing_service(&objects, faces)
        .compare_faces(DocumentType::Passport, &documents)
        .await;
    assert_eq!(found.status, FaceMatchStatus::NotFoundInSelfie);
    assert_eq!(found.score, None);
}

#[test]
fn only_a_fully_validated_document_reaches_selfie_compared() {
    use Assurance as A;
    let compared = FaceMatch::stored(FaceMatchStatus::Compared, Some(0.01), false);
    for (document, found, want) in [
        (A::FormatValidated, compared.clone(), A::SelfieCompared),
        (
            A::FormatValidated,
            FaceMatch::unavailable(),
            A::FormatValidated,
        ),
        (A::DocumentReadable, compared.clone(), A::DocumentReadable),
        (A::DocumentReceived, compared, A::DocumentReceived),
    ] {
        let mut outcome = Outcome::received();
        outcome.assurance = document;
        assert_eq!(with_face_comparison(outcome, found).assurance, want);
    }
}

#[tokio::test]
async fn the_consent_version_follows_the_face_flag_and_the_state() {
    let off = storeless(None);
    let plain = |ask_state| Requirements {
        policy_version: POLICY_VERSION,
        selfie_policy_version: None,
        ask_state,
    };
    assert_eq!(off.requirements("CA"), plain(false));
    let on = storeless(None).with_face_comparer(Arc::new(comparing(0.0)), allowed());
    assert_eq!(
        on.requirements("CA"),
        Requirements {
            selfie_policy_version: Some(BIOMETRIC_POLICY_VERSION),
            ..plain(true)
        }
    );
    for state in ["", "IL", "ca", "ZZ"] {
        assert_eq!(on.requirements(state), plain(true), "{state:?}");
        let started = on
            .start(Uuid::new_v4(), true, BIOMETRIC_POLICY_VERSION, state)
            .await;
        assert!(matches!(started, Err(Error::PolicyOutdated)), "{state:?}");
    }
    let started = off
        .start(Uuid::new_v4(), true, BIOMETRIC_POLICY_VERSION, "CA")
        .await;
    assert!(matches!(started, Err(Error::PolicyOutdated)));
    for state in ["CA", "IL", ""] {
        assert!(on.offers(POLICY_VERSION, state), "{state:?}");
    }
    assert!(on.offers(BIOMETRIC_POLICY_VERSION, "CA"));
    assert!(!on.offers("", "CA"));
    let started = on
        .start(Uuid::new_v4(), false, BIOMETRIC_POLICY_VERSION, "CA")
        .await;
    assert!(matches!(started, Err(Error::ConsentRequired)));
}

#[tokio::test]
async fn only_a_license_from_an_allowed_state_is_measured() {
    let license = |read: bool, jurisdiction: &str, country: &str| LicenseFacts {
        read,
        jurisdiction: jurisdiction.into(),
        country: country.into(),
        ..LicenseFacts::default()
    };
    for (name, facts, want) in [
        (
            "allowed state",
            license(true, "CA", "USA"),
            FaceMatchStatus::Compared,
        ),
        (
            "country omitted",
            license(true, "CA", ""),
            FaceMatchStatus::Compared,
        ),
        (
            "other state",
            license(true, "IL", "USA"),
            FaceMatchStatus::Unavailable,
        ),
        (
            "other country",
            license(true, "CA", "CAN"),
            FaceMatchStatus::Unavailable,
        ),
        (
            "barcode not readable",
            license(false, "CA", ""),
            FaceMatchStatus::Unavailable,
        ),
    ] {
        let objects = Arc::new(MemoryObjects::default());
        let service = comparing_service(&objects, comparing(0.5));
        let documents = photos_for(
            &objects,
            &[(Side::Front, "front"), (Side::Selfie, "selfie")],
        )
        .await;
        let found = service
            .face_outcome(
                DocumentType::DriversLicense,
                us_state(&facts),
                &documents,
                std::future::pending(),
            )
            .await;
        assert_eq!(found.status, want, "{name}");
    }
}
