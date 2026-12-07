use std::collections::HashMap;

use bytes::Bytes;
use chrono::Utc;
use sqlx::Row;
use uuid::Uuid;

use super::super::*;
use super::{Fixture, ScriptedReader, day, synthetic_photo, years_from};
use crate::db;
use crate::verification::{DeletionStore, PostgresVerificationStore};

pub(super) async fn upload(
    service: &Service,
    account: Uuid,
    session_id: Uuid,
    kind: DocumentType,
    side: Side,
    data: Vec<u8>,
) -> Result<(Session, Quality), Error> {
    service
        .upload(account, session_id, kind, side, Bytes::from(data), None)
        .await
}

pub(super) async fn submit(
    service: &Service,
    account: Uuid,
    session_id: Uuid,
) -> Result<Session, Error> {
    service
        .submit(
            account,
            session_id,
            Issuer::default(),
            AccountName::default(),
        )
        .await
}

async fn start(service: &Service, account: Uuid) -> Started {
    service
        .start(account, true, POLICY_VERSION, "")
        .await
        .expect("start")
}

async fn sent_passport(service: &Service, account: Uuid) -> Session {
    let started = start(service, account).await;
    upload(
        service,
        account,
        started.session.id,
        DocumentType::Passport,
        Side::Passport,
        synthetic_photo(),
    )
    .await
    .expect("upload");
    submit(service, account, started.session.id)
        .await
        .expect("submit")
}

async fn queued_for_deletion(fixture: &Fixture, session_id: Uuid) -> bool {
    fixture
        .store
        .documents_to_delete(200)
        .await
        .expect("candidates")
        .iter()
        .any(|candidate| candidate.session_id == session_id)
}

async fn run_as_owner(fixture: &Fixture, owner: Uuid, session_id: Uuid) -> Result<(), Error> {
    let mut tx = db::user_tx(&fixture.pool, owner).await?;
    sqlx::query("UPDATE app.identity_sessions SET state = 'verified' WHERE id = $1")
        .bind(session_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

#[tokio::test]
async fn native_identity_check_against_postgres() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let (guest, stranger, reviewer) = (
        fixture.account().await,
        fixture.account().await,
        fixture.account().await,
    );
    fixture.make_admin(reviewer).await;
    let license = LicenseFacts {
        read: true,
        expires_on: Some(years_from(Utc::now(), 2)),
        birth_date: Some(day(1991, 3, 4)),
        jurisdiction: "IL".into(),
        country: "USA".into(),
        ..LicenseFacts::default()
    };
    let service = fixture.service(ScriptedReader {
        license,
        ..ScriptedReader::default()
    });
    let photo = synthetic_photo();
    let license_kind = DocumentType::DriversLicense;

    assert!(matches!(
        service.start(guest, false, POLICY_VERSION, "").await,
        Err(Error::ConsentRequired)
    ));
    assert!(matches!(
        service.start(guest, true, "old-terms", "").await,
        Err(Error::PolicyOutdated)
    ));

    let started = start(&service, guest).await;
    let session_id = started.session.id;

    let stored: Vec<u8> =
        sqlx::query_scalar("SELECT token_hash FROM app.identity_handoffs WHERE session_id = $1")
            .bind(session_id)
            .fetch_one(&fixture.admin)
            .await
            .expect("hash");
    assert_eq!(stored, hash_handoff_token(&started.handoff_token));

    assert!(matches!(
        service.claim(stranger, &started.handoff_token).await,
        Err(Error::HandoffInvalid)
    ));
    let claimed = service
        .claim(guest, &started.handoff_token)
        .await
        .expect("claim");
    assert!(claimed.phone_connected);
    assert!(matches!(
        service.claim(guest, &started.handoff_token).await,
        Err(Error::HandoffInvalid)
    ));

    assert!(matches!(
        service.status(stranger, session_id).await,
        Err(Error::NotFound)
    ));
    let stolen = upload(
        &service,
        stranger,
        session_id,
        license_kind,
        Side::Front,
        photo.clone(),
    )
    .await;
    assert!(matches!(stolen, Err(Error::NotFound)), "{stolen:?}");
    assert!(matches!(
        service.cancel(stranger, session_id).await,
        Err(Error::NotFound)
    ));

    let html = upload(
        &service,
        guest,
        session_id,
        license_kind,
        Side::Front,
        b"<html><script>".to_vec(),
    )
    .await;
    assert!(matches!(html, Err(Error::UnsupportedImage)));
    let wrong_side = upload(
        &service,
        guest,
        session_id,
        license_kind,
        Side::Passport,
        photo.clone(),
    )
    .await;
    assert!(matches!(wrong_side, Err(Error::WrongSide)));
    assert_eq!(fixture.objects.count(), 0, "rejected uploads were stored");

    upload(
        &service,
        guest,
        session_id,
        license_kind,
        Side::Front,
        photo.clone(),
    )
    .await
    .expect("front");
    assert!(matches!(
        submit(&service, guest, session_id).await,
        Err(Error::SidesMissing)
    ));

    upload(
        &service,
        guest,
        session_id,
        license_kind,
        Side::Front,
        photo.clone(),
    )
    .await
    .expect("retake");
    assert_eq!(fixture.objects.count(), 1);
    let switched = upload(
        &service,
        guest,
        session_id,
        DocumentType::Passport,
        Side::Passport,
        photo.clone(),
    )
    .await;
    assert!(matches!(switched, Err(Error::DocumentChanged)));

    let refused = run_as_owner(&fixture, guest, session_id)
        .await
        .expect_err("self-verify");
    assert!(refused.is_refused(), "{refused}");

    upload(
        &service,
        guest,
        session_id,
        license_kind,
        Side::Back,
        photo.clone(),
    )
    .await
    .expect("back");
    let (first, second) = tokio::join!(
        submit(&service, guest, session_id),
        submit(&service, guest, session_id)
    );
    first.expect("first submit");
    second.expect("second submit");
    let processed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.identity_audit_events WHERE session_id = $1 AND event = 'processed'",
    )
    .bind(session_id)
    .fetch_one(&fixture.admin)
    .await
    .expect("count");
    let settled = service.status(guest, session_id).await.expect("status");
    assert_eq!(processed, 1);
    assert_eq!(settled.state, State::ManualReview);
    assert_eq!(settled.assurance, Assurance::FormatValidated);
    assert_eq!(settled.issuing_region, "");
    assert_eq!(settled.document_expires, None);
    assert!(!fixture.passed_verification(guest).await);

    assert!(matches!(
        service.review_queue(stranger, 10).await,
        Err(Error::NotReviewer)
    ));
    let by_stranger = service
        .decide(
            stranger,
            session_id,
            Action::Approve,
            DecisionReason::DocumentReviewed,
        )
        .await;
    assert!(matches!(by_stranger, Err(Error::NotReviewer)));
    let mismatched = service
        .decide(
            reviewer,
            session_id,
            Action::Approve,
            DecisionReason::Expired,
        )
        .await;
    assert!(matches!(mismatched, Err(Error::DecisionReason)));
    assert!(
        service
            .review_queue(reviewer, 100)
            .await
            .expect("queue")
            .iter()
            .any(|queued| queued.id == session_id)
    );

    let item = service
        .review_item(reviewer, session_id)
        .await
        .expect("review item");
    assert_eq!(item.documents.len(), 2);
    let viewed = service
        .review_photo(reviewer, session_id, item.documents[0].id)
        .await
        .expect("review photo");
    assert!(!viewed.is_empty());
    assert!(matches!(
        service
            .review_photo(stranger, session_id, item.documents[0].id)
            .await,
        Err(Error::NotReviewer)
    ));
    let decided = service
        .decide(
            reviewer,
            session_id,
            Action::Approve,
            DecisionReason::DocumentReviewed,
        )
        .await
        .expect("approve");
    assert_eq!(decided.state, State::Verified);
    assert!(fixture.passed_verification(guest).await);
    let views: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.identity_audit_events WHERE session_id = $1 AND actor_id = $2 AND event IN ('review_opened', 'document_viewed')",
    )
    .bind(session_id)
    .bind(reviewer)
    .fetch_one(&fixture.admin)
    .await
    .expect("views");
    assert_eq!(views, 2);

    let candidates = fixture
        .store
        .documents_to_delete(50)
        .await
        .expect("candidates");
    let mut mine = 0;
    for candidate in candidates
        .iter()
        .filter(|candidate| candidate.session_id == session_id)
    {
        mine += 1;
        fixture
            .objects
            .remove(&candidate.object_key)
            .await
            .expect("remove");
        fixture
            .store
            .mark_deleted(candidate.document_id)
            .await
            .expect("mark");
    }
    let settled = service.status(guest, session_id).await.expect("status");
    assert_eq!(mine, 2);
    assert!(settled.documents_gone);
    assert_eq!(fixture.objects.count(), 0);

    service
        .decide(
            reviewer,
            session_id,
            Action::Revoke,
            DecisionReason::RevokedByTeam,
        )
        .await
        .expect("revoke");
    assert!(!fixture.passed_verification(guest).await);
}

#[tokio::test]
async fn native_identity_self_review_and_fail_closed() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let self_reviewer = fixture.account().await;
    fixture.make_admin(self_reviewer).await;
    let service = fixture.service(ScriptedReader {
        failure: Some("reader crashed"),
        ..ScriptedReader::default()
    });
    let settled = sent_passport(&service, self_reviewer).await;
    assert_eq!(settled.state, State::ManualReview);
    assert_eq!(settled.review_reasons, [ReviewReason::ProcessingError]);
    let own = service
        .decide(
            self_reviewer,
            settled.id,
            Action::Approve,
            DecisionReason::DocumentReviewed,
        )
        .await;
    assert!(matches!(own, Err(Error::OwnReview)));
    let mut tx = db::user_tx(&fixture.pool, self_reviewer).await.expect("tx");
    let written = sqlx::query("UPDATE app.identity_sessions SET state = 'verified', decided_by = $2, decided_at = now() WHERE id = $1")
        .bind(settled.id)
        .bind(self_reviewer)
        .execute(&mut *tx)
        .await;
    match written {
        Ok(_) => tx.commit().await.expect("commit"),
        Err(error) => assert!(Error::from(error).is_refused()),
    }
    let after = service
        .status(self_reviewer, settled.id)
        .await
        .expect("status");
    assert_eq!(after.state, State::ManualReview);
    assert!(!fixture.passed_verification(self_reviewer).await);
}

#[tokio::test]
async fn native_identity_expired_handoff_and_stale_sessions() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let guest = fixture.account().await;
    let service = fixture.service(ScriptedReader::default());
    let started = start(&service, guest).await;
    sqlx::query("UPDATE app.identity_handoffs SET expires_at = now() - interval '1 minute' WHERE session_id = $1")
        .bind(started.session.id)
        .execute(&fixture.admin)
        .await
        .expect("expire handoff");
    assert!(matches!(
        service.claim(guest, &started.handoff_token).await,
        Err(Error::HandoffInvalid)
    ));
    sqlx::query(
        "UPDATE app.identity_sessions SET expires_at = now() - interval '1 minute' WHERE id = $1",
    )
    .bind(started.session.id)
    .execute(&fixture.admin)
    .await
    .expect("expire session");
    fixture
        .store
        .close_stale(DEFAULT_REVIEW_LIMIT)
        .await
        .expect("close");
    let settled = service
        .status(guest, started.session.id)
        .await
        .expect("status");
    assert_eq!(settled.state, State::Expired);
}

#[tokio::test]
async fn native_identity_verified_person_can_update_their_id() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let (guest, reviewer) = (fixture.account().await, fixture.account().await);
    fixture.make_admin(reviewer).await;
    let service = fixture.service(ScriptedReader::default());
    let decide = async |session: &Session, action, reason| {
        service
            .decide(reviewer, session.id, action, reason)
            .await
            .expect("decide");
    };
    let first = sent_passport(&service, guest).await;
    decide(&first, Action::Approve, DecisionReason::DocumentReviewed).await;

    let rejected = sent_passport(&service, guest).await;
    assert!(fixture.passed_verification(guest).await);
    decide(&rejected, Action::Reject, DecisionReason::Unreadable).await;
    assert!(fixture.passed_verification(guest).await);

    let updated = sent_passport(&service, guest).await;
    decide(&updated, Action::Approve, DecisionReason::DocumentReviewed).await;
    assert!(fixture.passed_verification(guest).await);

    decide(&updated, Action::Revoke, DecisionReason::RevokedByTeam).await;
    assert!(!fixture.passed_verification(guest).await);
}

#[tokio::test]
async fn native_identity_stuck_processing_goes_to_a_person() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let guest = fixture.account().await;
    let service = fixture.service(ScriptedReader::default());
    let started = start(&service, guest).await;
    sqlx::query("UPDATE app.identity_sessions SET state = 'processing', document_type = 'passport', submitted_at = now() - interval '20 minutes' WHERE id = $1")
        .bind(started.session.id)
        .execute(&fixture.admin)
        .await
        .expect("stick");
    fixture
        .store
        .close_stale(DEFAULT_REVIEW_LIMIT)
        .await
        .expect("close");
    let settled = service
        .status(guest, started.session.id)
        .await
        .expect("status");
    assert_eq!(settled.state, State::ManualReview);
    assert_eq!(settled.review_reasons, [ReviewReason::ProcessingError]);
    assert!(!fixture.passed_verification(guest).await);
}

#[tokio::test]
async fn native_identity_deleted_accounts_lose_their_photos() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let leaving = fixture.account().await;
    let service = fixture.service(ScriptedReader::default());
    let sent = sent_passport(&service, leaving).await;
    sqlx::query("INSERT INTO app.account_deletions (account_id, deleted_at) VALUES ($1, now())")
        .bind(leaving)
        .execute(&fixture.admin)
        .await
        .expect("delete account");
    fixture
        .store
        .close_stale(DEFAULT_REVIEW_LIMIT)
        .await
        .expect("close");
    let row = sqlx::query("SELECT state, decision_reason FROM app.identity_sessions WHERE id = $1")
        .bind(sent.id)
        .fetch_one(&fixture.admin)
        .await
        .expect("session");
    assert_eq!(row.get::<String, _>(0), State::Rejected.as_str());
    assert_eq!(
        row.get::<String, _>(1),
        DecisionReason::AccountDeleted.as_str()
    );
    assert!(queued_for_deletion(&fixture, sent.id).await);
}

#[tokio::test]
async fn native_identity_legal_holds_and_audit_retention() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let (guest, stranger, reviewer) = (
        fixture.account().await,
        fixture.account().await,
        fixture.account().await,
    );
    fixture.make_admin(reviewer).await;
    let service = fixture.service(ScriptedReader::default());
    let session_id = sent_passport(&service, guest).await.id;

    assert!(matches!(
        service
            .set_legal_hold(stranger, session_id, true, "case 1")
            .await,
        Err(Error::NotReviewer)
    ));
    assert!(matches!(
        service.set_legal_hold(reviewer, session_id, true, "").await,
        Err(Error::DecisionReason)
    ));
    service
        .set_legal_hold(reviewer, session_id, true, "Fraud investigation")
        .await
        .expect("hold");
    service
        .decide(
            reviewer,
            session_id,
            Action::Reject,
            DecisionReason::SuspectedTampering,
        )
        .await
        .expect("reject");
    assert!(!queued_for_deletion(&fixture, session_id).await);

    sqlx::query(
        "INSERT INTO app.identity_audit_events (id, session_id, account_id, event, created_at) VALUES
		($1, $2, $3, 'old_held_event', now() - interval '4 years'), ($4, NULL, $3, 'old_loose_event', now() - interval '4 years')",
    )
    .bind(Uuid::new_v4())
    .bind(session_id)
    .bind(guest)
    .bind(Uuid::new_v4())
    .execute(&fixture.admin)
    .await
    .expect("old events");
    fixture
        .store
        .purge_audit(DEFAULT_AUDIT_RETENTION)
        .await
        .expect("purge");
    let row = sqlx::query(
        "SELECT count(*) FILTER (WHERE event = 'old_held_event'), count(*) FILTER (WHERE event = 'old_loose_event' AND account_id = $1)
		FROM app.identity_audit_events",
    )
    .bind(guest)
    .fetch_one(&fixture.admin)
    .await
    .expect("counts");
    assert!(row.get::<i64, _>(0) >= 1);
    assert_eq!(row.get::<i64, _>(1), 0);
    let held: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM app.identity_audit_events WHERE session_id = $1 AND event = 'old_held_event'",
    )
    .bind(session_id)
    .fetch_one(&fixture.admin)
    .await
    .expect("held");
    assert_eq!(held, 1);

    service
        .set_legal_hold(reviewer, session_id, false, "")
        .await
        .expect("release");
    assert!(queued_for_deletion(&fixture, session_id).await);
    let row = sqlx::query(
        "SELECT count(*) FILTER (WHERE event = 'legal_hold_placed' AND actor_id = $2), count(*) FILTER (WHERE event = 'legal_hold_released')
		FROM app.identity_audit_events WHERE session_id = $1",
    )
    .bind(session_id)
    .bind(reviewer)
    .fetch_one(&fixture.admin)
    .await
    .expect("audit");
    assert_eq!((row.get::<i64, _>(0), row.get::<i64, _>(1)), (1, 1));
}

async fn queued_alerts(fixture: &Fixture, accounts: [Uuid; 2]) -> HashMap<Uuid, String> {
    sqlx::query("SELECT account_id, kind FROM app.queue_native_identity_alerts()")
        .fetch_all(&fixture.pool)
        .await
        .expect("alerts")
        .iter()
        .map(|row| (row.get::<Uuid, _>(0), row.get::<String, _>(1)))
        .filter(|(account, _)| accounts.contains(account))
        .collect()
}

#[tokio::test]
async fn native_identity_notices_reach_the_person_and_the_team() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let (guest, reviewer) = (fixture.account().await, fixture.account().await);
    fixture.make_admin(reviewer).await;
    fixture.forget_notifications_of(&[guest, reviewer]);
    let service = fixture.service(ScriptedReader::default());
    let _queue = crate::testing::TEAM_ALERT_QUEUE.lock().await;
    let sent = sent_passport(&service, guest).await;
    let first = queued_alerts(&fixture, [guest, reviewer]).await;
    assert_eq!(
        first.get(&guest).map(String::as_str),
        Some("identity_in_review")
    );
    assert_eq!(
        first.get(&reviewer).map(String::as_str),
        Some("native_id_review")
    );
    assert!(queued_alerts(&fixture, [guest, reviewer]).await.is_empty());
    service
        .decide(
            reviewer,
            sent.id,
            Action::Approve,
            DecisionReason::DocumentReviewed,
        )
        .await
        .expect("approve");
    let decided = queued_alerts(&fixture, [guest, reviewer]).await;
    assert_eq!(decided.len(), 1);
    assert_eq!(
        decided.get(&guest).map(String::as_str),
        Some("native_id_result")
    );
}

#[tokio::test]
async fn native_identity_deleted_id_data_can_verify_again() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let (guest, reviewer) = (fixture.account().await, fixture.account().await);
    fixture.make_admin(reviewer).await;
    let service = fixture.service(ScriptedReader::default());
    let sent = sent_passport(&service, guest).await;
    service
        .decide(
            reviewer,
            sent.id,
            Action::Approve,
            DecisionReason::DocumentReviewed,
        )
        .await
        .expect("approve");
    PostgresVerificationStore::new(fixture.pool.clone())
        .request_deletion(guest)
        .await
        .expect("request deletion");
    service
        .start(guest, true, POLICY_VERSION, "")
        .await
        .expect("deleting ID data must allow verifying again");
}
