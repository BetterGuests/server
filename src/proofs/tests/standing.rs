use std::sync::Arc;

use chrono::{SubsecRound, TimeDelta, Utc};
use tokio::sync::Mutex;
use uuid::Uuid;

use super::super::*;
use super::store::Fixture;
use crate::listings::Listing;
use crate::notifications::{PostgresNotificationStore, TeamAlertQueue};
use crate::testing;
use crate::verification::{
    CurrentChecker, CurrentVerifier, DeletionStore, PostgresVerificationStore,
    VerificationPauseService,
};

static PAUSE_SWEEPS: Mutex<()> = Mutex::const_new(());

struct Published {
    host_id: Uuid,
    listing_id: Uuid,
    proof_id: Uuid,
    admin_id: Uuid,
}

async fn published(f: &Fixture) -> Published {
    let listing = f.draft(Uuid::new_v4()).await;
    let admin_id = f.make_admin().await;
    let proof = f.submit(&listing).await;
    f.proofs
        .decide(admin_id, proof.id, APPROVE, "")
        .await
        .unwrap();
    f.listings
        .publish_listing(listing.host_id, listing.id)
        .await
        .unwrap();
    Published {
        host_id: listing.host_id,
        listing_id: listing.id,
        proof_id: proof.id,
        admin_id,
    }
}

async fn verified(f: &Fixture, account_id: Uuid) -> bool {
    CurrentVerifier::new(Arc::new(PostgresVerificationStore::new(f.pool.clone())))
        .current_verification_id(account_id)
        .await
        .unwrap()
        .is_some()
}

async fn apply_pauses(f: &Fixture) {
    VerificationPauseService::new(Arc::new(PostgresVerificationStore::new(f.pool.clone())))
        .run_once()
        .await
        .unwrap();
}

async fn queue_alerts(f: &Fixture) {
    let _queue = testing::TEAM_ALERT_QUEUE.lock().await;
    PostgresNotificationStore::new(f.pool.clone())
        .queue_team_alerts()
        .await
        .unwrap();
}

async fn sweep(f: &Fixture) {
    apply_pauses(f).await;
    queue_alerts(f).await;
}

async fn paused(f: &Fixture, listing_id: Uuid) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM app.listing_suspensions WHERE listing_id = $1 AND lifted_at IS NULL)")
        .bind(listing_id)
        .fetch_one(&f.admin)
        .await
        .unwrap()
}

async fn kinds(f: &Fixture, account_id: Uuid) -> Vec<String> {
    sqlx::query_scalar("SELECT coalesce(array_agg(kind ORDER BY kind), '{}') FROM app.notifications WHERE account_id = $1")
        .bind(account_id)
        .fetch_one(&f.admin)
        .await
        .unwrap()
}

#[tokio::test]
async fn expired_id_pauses_after_the_grace_period_and_resumes_on_reverification() {
    let _alone = PAUSE_SWEEPS.lock().await;
    let Some(f) = Fixture::new().await else {
        return;
    };
    let listed = published(&f).await;
    let now = Utc::now().trunc_subsecs(0);

    f.pass(listed.host_id, now - TimeDelta::days(340)).await;
    sweep(&f).await;
    assert!(!paused(&f, listed.listing_id).await);
    assert!(
        kinds(&f, listed.host_id)
            .await
            .contains(&"id_expiring".to_owned())
    );
    let age = async |days: i32| {
        sqlx::query("UPDATE app.identity_verifications SET last_event_at = now() - make_interval(days => $2) WHERE account_id = $1")
            .bind(listed.host_id)
            .bind(days)
            .execute(&f.admin)
            .await
            .unwrap();
    };
    age(394).await;
    sweep(&f).await;
    assert!(!paused(&f, listed.listing_id).await);
    age(396).await;
    sweep(&f).await;
    assert!(paused(&f, listed.listing_id).await);
    f.pass(listed.host_id, now).await;
    sweep(&f).await;
    assert!(!paused(&f, listed.listing_id).await);
}

#[tokio::test]
async fn admin_revoking_a_proof_pauses_the_listing() {
    let _alone = PAUSE_SWEEPS.lock().await;
    let Some(f) = Fixture::new().await else {
        return;
    };
    let listed = published(&f).await;

    assert!(matches!(
        f.proofs
            .revoke(listed.host_id, listed.proof_id, "mine")
            .await,
        Err(Error::NotAdmin)
    ));
    f.proofs
        .revoke(listed.admin_id, listed.proof_id, "Lease has ended")
        .await
        .unwrap();
    assert!(matches!(
        f.proofs
            .revoke(listed.admin_id, listed.proof_id, "again")
            .await,
        Err(Error::NotApproved)
    ));
    sweep(&f).await;
    assert!(paused(&f, listed.listing_id).await);
    let again = f.submit_for(listed.host_id, listed.listing_id).await;
    f.proofs
        .decide(listed.admin_id, again.id, APPROVE, "")
        .await
        .unwrap();
    sweep(&f).await;
    assert!(!paused(&f, listed.listing_id).await);
}

#[tokio::test]
async fn the_alert_sweep_leaves_pausing_to_the_hourly_job() {
    let _alone = PAUSE_SWEEPS.lock().await;
    let Some(f) = Fixture::new().await else {
        return;
    };
    let listed = published(&f).await;
    f.pass(listed.host_id, Utc::now() - TimeDelta::days(400))
        .await;

    queue_alerts(&f).await;
    assert!(!paused(&f, listed.listing_id).await);
    apply_pauses(&f).await;
    assert!(paused(&f, listed.listing_id).await);
    apply_pauses(&f).await;
    assert!(paused(&f, listed.listing_id).await);
}

#[tokio::test]
async fn deleting_id_data_ends_the_verification() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let account_id = Uuid::new_v4();

    f.pass(account_id, Utc::now().trunc_subsecs(0)).await;
    assert!(verified(&f, account_id).await);
    PostgresVerificationStore::new(f.pool.clone())
        .request_deletion(account_id)
        .await
        .unwrap();
    assert!(!verified(&f, account_id).await);
}

async fn rejected(f: &Fixture) -> (Listing, Proof, Uuid) {
    let listing = f.draft(Uuid::new_v4()).await;
    let admin_id = f.make_admin().await;
    let proof = f.submit(&listing).await;
    f.proofs
        .decide(
            admin_id,
            proof.id,
            REJECT,
            "The address does not match the listing.",
        )
        .await
        .unwrap();
    (listing, proof, admin_id)
}

#[tokio::test]
async fn a_rejected_document_is_kept_thirty_days_unless_erased() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let (_, proof, admin_id) = rejected(&f).await;

    assert!(!f.is_due(proof.id).await);
    let items = f.proofs.list_rejected(admin_id).await.unwrap();
    let item = items
        .iter()
        .find(|item| item.proof.id == proof.id)
        .expect("in rejected list");
    assert_ne!(item.document_url, "");
    assert!(!item.erasing);
    assert!(!item.withdrawn);
    f.proofs.erase(admin_id, proof.id).await.unwrap();
    assert!(f.is_due(proof.id).await);
    assert!(matches!(
        f.proofs.overturn(admin_id, proof.id, "Looked again").await,
        Err(Error::DocumentErased)
    ));
    sqlx::query("UPDATE app.property_proofs SET file_erase_requested_at = NULL, reviewed_at = now() - interval '31 days' WHERE id = $1")
        .bind(proof.id)
        .execute(&f.admin)
        .await
        .unwrap();
    assert!(f.is_due(proof.id).await);
}

#[tokio::test]
async fn a_rejected_document_can_be_approved_later_with_a_note() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let (listing, proof, admin_id) = rejected(&f).await;

    assert!(matches!(
        f.proofs.overturn(admin_id, proof.id, "  ").await,
        Err(Error::NoteRequired)
    ));
    f.proofs
        .overturn(admin_id, proof.id, "The unit number was on page two.")
        .await
        .unwrap();
    let latest = f.latest(&listing).await;
    assert_eq!(latest.status, APPROVED);
    assert_eq!(latest.rejection_reason, "");
    let approved = f.proofs.list_approved(admin_id).await.unwrap();
    let item = approved
        .iter()
        .find(|item| item.proof.id == proof.id)
        .expect("in approved list");
    assert_eq!(item.overturn_note, "The unit number was on page two.");
}

#[tokio::test]
async fn an_old_rejected_document_cannot_be_approved_over_a_newer_one() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let (listing, proof, admin_id) = rejected(&f).await;

    f.submit(&listing).await;
    assert!(matches!(
        f.proofs.overturn(admin_id, proof.id, "late").await,
        Err(Error::Superseded)
    ));
}
