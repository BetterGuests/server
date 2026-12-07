use std::sync::Arc;

use chrono::Utc;
use sqlx::Row;
use uuid::Uuid;

use super::super::service::document_key;
use super::super::*;
use super::face::{ScriptedFaces, allowed, comparing};
use super::store::{submit, upload};
use super::{Fixture, MemoryObjects, ScriptedReader, storeless, synthetic_photo, years_from};
use crate::db;

fn valid_passport() -> ScriptedReader {
    ScriptedReader {
        passport: PassportFacts {
            read: true,
            mrz: Mrz {
                issuing_state: "CAN".into(),
                given_names: "ANA".into(),
                surname: "LEE".into(),
                expires_on: Some(years_from(Utc::now(), 4)),
                ..Mrz::default()
            },
        },
        ..ScriptedReader::default()
    }
}

fn with_faces(fixture: &Fixture, faces: ScriptedFaces) -> Service {
    fixture
        .service(valid_passport())
        .with_face_comparer(Arc::new(faces), allowed())
}

async fn submitted_with_selfie(service: &Service, account: Uuid) -> Session {
    let started = service
        .start(account, true, BIOMETRIC_POLICY_VERSION, "CA")
        .await
        .expect("start");
    for side in [Side::Passport, Side::Selfie] {
        upload(
            service,
            account,
            started.session.id,
            DocumentType::Passport,
            side,
            synthetic_photo(),
        )
        .await
        .expect("upload");
    }
    let name = AccountName {
        first: "Ana".into(),
        last: "Lee".into(),
    };
    service
        .submit(account, started.session.id, Issuer::default(), name)
        .await
        .expect("submit")
}

async fn stored_score(fixture: &Fixture, session_id: Uuid) -> (Option<String>, Option<f64>) {
    let row = sqlx::query(
        "SELECT face_status, face_score::float8 FROM app.identity_sessions WHERE id = $1",
    )
    .bind(session_id)
    .fetch_one(&fixture.admin)
    .await
    .expect("score");
    (row.get(0), row.get(1))
}

async fn clean_up(fixture: &Fixture) {
    Worker::new(
        fixture.store.clone(),
        Some(fixture.objects.clone()),
        DEFAULT_REVIEW_LIMIT,
    )
    .run_once()
    .await
    .expect("cleanup");
}

fn photos_left(objects: &MemoryObjects, session_id: Uuid) -> usize {
    let prefix = format!("identity/{session_id}/");
    objects
        .objects
        .lock()
        .expect("objects")
        .keys()
        .filter(|key| key.starts_with(&prefix))
        .count()
}

async fn approve(service: &Service, reviewer: Uuid, session_id: Uuid) {
    service
        .decide(
            reviewer,
            session_id,
            Action::Approve,
            DecisionReason::DocumentReviewed,
        )
        .await
        .expect("the reviewer decides whatever the score");
}

fn mentions_the_comparison(text: &str) -> bool {
    let text = text.to_lowercase();
    text.contains("face") || text.contains("score")
}

fn names_the_comparison(value: &serde_json::Value) -> bool {
    match value {
        serde_json::Value::Object(fields) => fields
            .iter()
            .any(|(name, nested)| mentions_the_comparison(name) || names_the_comparison(nested)),
        serde_json::Value::Array(items) => items.iter().any(names_the_comparison),
        serde_json::Value::String(text) => {
            Uuid::parse_str(text).is_err() && mentions_the_comparison(text)
        }
        _ => false,
    }
}

#[test]
fn the_comparison_is_found_in_names_and_values_but_not_in_ids() {
    for (body, want) in [
        (r#"{"id":"6f1c2a9e-3b7d-4c18-9a52-ffaceb2211c3"}"#, false),
        (r#"{"face_status":"compared"}"#, true),
        (r#"{"match":{"Score":0.9}}"#, true),
        (r#"{"review_reasons":["face_mismatch"]}"#, true),
        (r#"{"decision_reason":"low score"}"#, true),
    ] {
        let decoded = serde_json::from_str(body).expect("json");
        assert_eq!(names_the_comparison(&decoded), want, "{body}");
    }
}

#[tokio::test]
async fn native_identity_face_match_only_hints_to_the_reviewer() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let (matching, differing, reviewer) = (
        fixture.account().await,
        fixture.account().await,
        fixture.account().await,
    );
    fixture.make_admin(reviewer).await;
    for (account, score) in [(matching, 0.99), (differing, -0.2)] {
        let service = with_faces(&fixture, comparing(score));
        let session = submitted_with_selfie(&service, account).await;
        assert_eq!(session.state, State::ManualReview, "{score}");
        assert_eq!(session.assurance, Assurance::SelfieCompared, "{score}");
        assert!(!fixture.passed_verification(account).await);
        let view = serde_json::to_value(&session).expect("json");
        assert!(!names_the_comparison(&view), "{view}");
        assert!(session.selfie_required);
        assert!(session.sides_uploaded.contains(&Side::Selfie));
        assert!(session.review_reasons.is_empty());
        let item = service
            .review_item(reviewer, session.id)
            .await
            .expect("review");
        let found = item.face_match.expect("face match");
        assert_eq!(found.score, Some(score));
        assert_eq!(found.status, FaceMatchStatus::Compared);
        assert_eq!(found.suggested_threshold, SUGGESTED_FACE_THRESHOLD);
        let selfie = item
            .documents
            .iter()
            .find(|document| document.side == Side::Selfie)
            .expect("the reviewer sees the selfie");
        let photo = service
            .review_photo(reviewer, session.id, selfie.id)
            .await
            .expect("selfie view");
        assert!(!photo.is_empty());
        let audited: i64 = sqlx::query_scalar("SELECT count(*) FROM app.identity_audit_events WHERE session_id = $1 AND event = 'document_viewed' AND detail = 'selfie'")
            .bind(session.id)
            .fetch_one(&fixture.admin)
            .await
            .expect("audit");
        assert_eq!(audited, 1);
        approve(&service, reviewer, session.id).await;
        clean_up(&fixture).await;
        assert_eq!(photos_left(&fixture.objects, session.id), 0);
        assert_eq!(stored_score(&fixture, session.id).await, (None, None));
    }
}

#[tokio::test]
async fn native_identity_face_failure_keeps_the_document_result() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let guest = fixture.account().await;
    let crashing = ScriptedFaces {
        crashes: true,
        ..comparing(0.0)
    };
    let service = with_faces(&fixture, crashing);
    let session = submitted_with_selfie(&service, guest).await;
    assert_eq!(session.state, State::ManualReview);
    assert_eq!(session.assurance, Assurance::FormatValidated);
    assert!(session.review_reasons.is_empty());
    assert_eq!(
        stored_score(&fixture, session.id).await,
        (Some(FaceMatchStatus::Unavailable.as_str().to_owned()), None)
    );
}

async fn run_as_owner(
    fixture: &Fixture,
    owner: Uuid,
    statement: &'static str,
    arguments: &[Uuid],
    key: Option<&str>,
) -> Result<(), Error> {
    let mut tx = db::user_tx(&fixture.pool, owner).await?;
    let mut query = sqlx::query(statement);
    for argument in arguments {
        query = query.bind(*argument);
    }
    if let Some(key) = key {
        query = query.bind(key.to_owned());
    }
    query.execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn native_identity_selfie_needs_the_biometric_consent() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let guest = fixture.account().await;
    let off = fixture.service(valid_passport());
    let on = with_faces(&fixture, comparing(0.8));
    let older = off
        .start(guest, true, POLICY_VERSION, "")
        .await
        .expect("flag off start");
    assert!(!older.session.selfie_required);
    let session_id = older.session.id;
    let selfie = async |service: &Service| {
        upload(
            service,
            guest,
            session_id,
            DocumentType::Passport,
            Side::Selfie,
            synthetic_photo(),
        )
        .await
    };
    assert!(matches!(selfie(&off).await, Err(Error::SideNotOffered)));
    assert!(matches!(selfie(&on).await, Err(Error::BiometricConsent)));
    let id = Uuid::new_v4();
    let document = Document {
        id,
        session_id,
        side: Side::Selfie,
        object_key: document_key(session_id, id),
        size_bytes: 1,
        width: 700,
        height: 700,
        quality: Quality::default(),
        created_at: Utc::now(),
        deleted: false,
    };
    assert!(matches!(
        fixture
            .store
            .save_document(guest, session_id, DocumentType::Passport, &document)
            .await,
        Err(Error::BiometricConsent)
    ));
    let inserted = run_as_owner(
        &fixture,
        guest,
        "INSERT INTO app.identity_documents (id, session_id, account_id, side, object_key, size_bytes, width, height)
		VALUES ($1, $2, $3, 'selfie', $4, 1, 700, 700)",
        &[id, session_id, guest],
        Some(&document.object_key),
    )
    .await
    .expect_err("the database accepted a selfie without consent");
    assert!(inserted.is_refused(), "{inserted}");
    assert!(
        run_as_owner(
            &fixture,
            guest,
            "UPDATE app.identity_sessions SET face_status = 'compared', face_score = 1 WHERE id = $1",
            &[session_id],
            None,
        )
        .await
        .is_err()
    );
    assert_eq!(photos_left(&fixture.objects, session_id), 0);

    upload(
        &on,
        guest,
        session_id,
        DocumentType::Passport,
        Side::Passport,
        synthetic_photo(),
    )
    .await
    .expect("passport");
    let submitted = submit(&on, guest, session_id).await.expect("submit");
    assert_eq!(submitted.state, State::ManualReview);
    assert_eq!(submitted.assurance, Assurance::FormatValidated);
    assert_eq!(stored_score(&fixture, session_id).await.0, None);
}

async fn upload_passport(service: &Service, account: Uuid, session_id: Uuid) {
    upload(
        service,
        account,
        session_id,
        DocumentType::Passport,
        Side::Passport,
        synthetic_photo(),
    )
    .await
    .expect("upload");
}

#[tokio::test]
async fn native_identity_allowed_state_can_still_skip_the_selfie() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let guest = fixture.account().await;
    let faces = comparing(0.8);
    let compared = faces.seen.clone();
    let on = with_faces(&fixture, faces);
    let started = on
        .start(guest, true, POLICY_VERSION, "CA")
        .await
        .expect("start");
    assert!(!started.session.selfie_required);
    upload_passport(&on, guest, started.session.id).await;
    let submitted = submit(&on, guest, started.session.id)
        .await
        .expect("submit");
    assert_eq!(submitted.state, State::ManualReview);
    assert!(compared.lock().expect("seen").0.is_none());
}

#[tokio::test]
async fn native_identity_selfie_is_required_and_the_flag_can_be_turned_off_midway() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let guest = fixture.account().await;
    let faces = comparing(0.8);
    let compared = faces.seen.clone();
    let on = with_faces(&fixture, faces);
    let started = on
        .start(guest, true, BIOMETRIC_POLICY_VERSION, "CA")
        .await
        .expect("start");
    assert!(started.session.selfie_required);
    upload_passport(&on, guest, started.session.id).await;
    assert!(matches!(
        submit(&on, guest, started.session.id).await,
        Err(Error::SelfieMissing)
    ));
    let off = fixture.service(valid_passport());
    let submitted = submit(&off, guest, started.session.id)
        .await
        .expect("flag turned off");
    assert_eq!(submitted.state, State::ManualReview);
    assert!(!submitted.selfie_required);
    assert!(compared.lock().expect("seen").0.is_none());
    assert_eq!(stored_score(&fixture, started.session.id).await.0, None);
}

#[tokio::test]
async fn native_identity_selfie_follows_holds_and_account_deletion() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let (leaving, reviewer) = (fixture.account().await, fixture.account().await);
    fixture.make_admin(reviewer).await;
    let service = with_faces(&fixture, comparing(0.7));
    let session = submitted_with_selfie(&service, leaving).await;
    service
        .set_legal_hold(reviewer, session.id, true, "counsel request")
        .await
        .expect("hold");
    sqlx::query("INSERT INTO app.account_deletions (account_id, deleted_at) VALUES ($1, now())")
        .bind(leaving)
        .execute(&fixture.admin)
        .await
        .expect("delete account");
    clean_up(&fixture).await;
    assert_eq!(photos_left(&fixture.objects, session.id), 2);
    assert!(stored_score(&fixture, session.id).await.1.is_some());
    service
        .set_legal_hold(reviewer, session.id, false, "")
        .await
        .expect("release");
    clean_up(&fixture).await;
    assert_eq!(photos_left(&fixture.objects, session.id), 0);
    assert_eq!(stored_score(&fixture, session.id).await, (None, None));
}

#[tokio::test]
async fn native_identity_face_scores_are_erased_at_the_decision() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let (guest, reviewer) = (fixture.account().await, fixture.account().await);
    fixture.make_admin(reviewer).await;
    let service = with_faces(&fixture, comparing(0.7));
    let session = submitted_with_selfie(&service, guest).await;
    clean_up(&fixture).await;
    assert!(
        stored_score(&fixture, session.id).await.1.is_some(),
        "the score was erased before the reviewer decided"
    );
    service
        .decide(
            reviewer,
            session.id,
            Action::Reject,
            DecisionReason::Mismatch,
        )
        .await
        .expect("reject");
    clean_up(&fixture).await;
    assert_eq!(stored_score(&fixture, session.id).await, (None, None));
}

#[tokio::test]
async fn native_identity_selfie_is_for_confirmed_adults_only() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let guest = fixture.account().await;
    let service = with_faces(&fixture, comparing(0.7));
    let selfie_start = async || {
        service
            .start_at(guest, true, BIOMETRIC_POLICY_VERSION, "CA", "CA")
            .await
    };
    assert!(matches!(selfie_start().await, Err(Error::FaceAdultsOnly)));
    sqlx::query("INSERT INTO app.age_confirmations (account_id, date_of_birth) VALUES ($1, current_date - interval '30 years')")
        .bind(guest)
        .execute(&fixture.admin)
        .await
        .expect("age");
    selfie_start().await.expect("confirmed adult");
    let other = fixture.account().await;
    service
        .start_at(other, true, POLICY_VERSION, "", "")
        .await
        .expect("document only");
}

#[tokio::test]
async fn selfie_upload_with_the_flag_off_answers_as_before() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    let verifier = Verifier::new(super::TEST_SECRET).expect("verifier");
    let service = storeless(Some(Arc::default()));
    let routes = HttpHandler::new(Arc::new(service), Arc::new(verifier), None).router();
    let call = async |method: &str, path: String, body: Vec<u8>| {
        let mut request = Request::builder()
            .method(method)
            .uri(&path)
            .body(Body::from(body.clone()))
            .expect("request");
        sign(
            request.headers_mut(),
            method,
            &path,
            super::TEST_SECRET,
            Uuid::new_v4(),
            &body,
            Utc::now(),
        )
        .expect("sign");
        let response = routes.clone().oneshot(request).await.expect("response");
        let status = response.status();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body");
        (status, String::from_utf8_lossy(&body).trim().to_owned())
    };
    let path = format!(
        "/internal/v1/sessions/{}/documents/selfie?document_type=passport",
        Uuid::new_v4()
    );
    assert_eq!(
        call("PUT", path, synthetic_photo()).await,
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            r#"{"error":"choose a document type and side"}"#.to_owned()
        )
    );
    assert_eq!(
        call("GET", "/internal/v1/requirements".to_owned(), Vec::new()).await,
        (
            StatusCode::OK,
            format!(r#"{{"policy_version":"{POLICY_VERSION}"}}"#)
        )
    );
}
