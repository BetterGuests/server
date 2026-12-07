use std::sync::Arc;

use uuid::Uuid;

use super::super::*;
use super::face::{comparing, photos_for};
use super::{MemoryObjects, storeless};

fn offered(raw: &str) -> Vec<String> {
    offered_face_states(raw).expect(raw)
}

fn lists(states: &[String], code: &str) -> bool {
    states.iter().any(|state| state == code)
}

#[test]
fn maryland_and_oregon_are_never_offered() {
    for raw in ["", "none", "co,il", "AZ"] {
        let states = offered(raw);
        for never in NEVER_FACE_STATES {
            assert!(!lists(&states, never), "{raw:?} offers {never}");
        }
    }
}

#[test]
fn the_default_blocked_states_stay_blocked_until_counsel_clears_them() {
    let states = offered("");
    for blocked in DEFAULT_BLOCKED_FACE_STATES {
        assert!(!lists(&states, blocked), "{blocked} is offered by default");
    }
    for open in ["AZ", "CA", "NY", "FL"] {
        assert!(lists(&states, open), "{open} is not offered by default");
    }
}

#[test]
fn a_cleaned_state_is_offered_and_the_rest_stay_blocked() {
    let states = offered(" co, il ");
    for blocked in ["CO", "IL", "MD", "OR"] {
        assert!(!lists(&states, blocked), "{blocked} is offered");
    }
    for open in ["TX", "WA", "AZ"] {
        assert!(lists(&states, open), "{open} is not offered");
    }
    let everyone = offered("none");
    assert!(!lists(&everyone, "MD"));
    assert!(lists(&everyone, "IL"));
}

#[test]
fn the_blocked_list_must_name_real_states() {
    for raw in [" , ", "CA,XX", "California"] {
        assert!(
            matches!(offered_face_states(raw), Err(Error::FaceStates)),
            "{raw:?}"
        );
    }
}

#[tokio::test]
async fn the_selfie_needs_where_you_are_now_too() {
    let service =
        storeless(None).with_face_comparer(Arc::new(comparing(0.0)), vec!["AZ".to_owned()]);
    let account = Uuid::new_v4();
    let refusal = async |consented, state: &str, current: &str| {
        service
            .start_at(account, consented, BIOMETRIC_POLICY_VERSION, state, current)
            .await
            .err()
            .map(|error| error.to_string())
    };
    let says = |error: Error| Some(error.to_string());
    assert_eq!(
        refusal(true, "AZ", "").await,
        says(Error::FaceLocationRequired)
    );
    assert_eq!(refusal(true, "AZ", "IL").await, says(Error::PolicyOutdated));
    assert_eq!(refusal(true, "IL", "AZ").await, says(Error::PolicyOutdated));
    assert_eq!(refusal(true, "AZ", "AZ").await, says(Error::FaceAdultsOnly));
    assert_eq!(
        refusal(false, "AZ", "AZ").await,
        says(Error::ConsentRequired)
    );
}

#[tokio::test]
async fn an_unmeasured_selfie_is_deleted_at_once() {
    let objects = Arc::new(MemoryObjects::default());
    let service = storeless(Some(objects.clone()))
        .with_face_comparer(Arc::new(comparing(0.5)), vec!["AZ".to_owned()]);
    let documents = photos_for(
        &objects,
        &[(Side::Front, "front"), (Side::Selfie, "selfie")],
    )
    .await;
    let found = service
        .face_outcome(
            DocumentType::DriversLicense,
            "NV",
            &documents,
            std::future::pending(),
        )
        .await;
    assert_eq!(found.status, FaceMatchStatus::Unavailable);
    for document in &documents {
        assert_eq!(
            objects.has(&document.object_key),
            document.side != Side::Selfie,
            "{}",
            document.side
        );
    }
}
