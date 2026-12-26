use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Months, SubsecRound, Utc};
use sqlx::{AssertSqlSafe, PgPool};
use uuid::Uuid;

use super::super::service::key_prefix;
use super::super::*;
use crate::auth::BoxError;
use crate::listings::{
    self, Address, CreateListingInput, HostVerifier, Listing, ListingDeleteStore, ListingPhoto,
    ListingService, ListingType, MediaStore, PostgresListingStore, PropertyType,
};
use crate::verification::{
    CompletedReader, DeletionStore, IdName, PostgresVerificationStore, RedactionMarker,
};
use crate::{db, testing};

struct VerifiedHosts;

#[async_trait]
impl HostVerifier for VerifiedHosts {
    async fn current_verification_id(&self, _: Uuid) -> Result<Option<Uuid>, listings::BoxError> {
        Ok(Some(Uuid::nil()))
    }
}

struct UploadedObjects;

#[async_trait]
impl ObjectStore for UploadedObjects {
    async fn presign_upload(
        &self,
        key: &str,
        _: &str,
        _: i64,
        _: Duration,
    ) -> Result<String, BoxError> {
        Ok(format!("https://storage.test/upload/{key}"))
    }

    async fn presign_download(&self, key: &str, _: Duration) -> Result<String, BoxError> {
        Ok(format!("https://storage.test/download/{key}"))
    }

    async fn stat(&self, _: &str) -> Result<ObjectInfo, BoxError> {
        Ok(ObjectInfo {
            size: 2048,
            content_type: "application/pdf".to_owned(),
        })
    }

    async fn remove(&self, _: &str) -> Result<(), BoxError> {
        Ok(())
    }

    async fn copy(&self, _: &str, _: &str, _: i64) -> Result<(), BoxError> {
        Ok(())
    }
}

pub struct Fixture {
    pub pool: PgPool,
    pub admin: PgPool,
    pub proofs: ProofService,
    pub store: PostgresProofStore,
    pub listings: ListingService,
    pub listing_store: PostgresListingStore,
}

impl Fixture {
    pub async fn new() -> Option<Self> {
        let pool = testing::pool().await?;
        let admin = testing::superuser_pool().await?;
        let listing_store = PostgresListingStore::new(pool.clone());
        let shared = Arc::new(listing_store.clone());
        let store = PostgresProofStore::new(pool.clone());
        Some(Self {
            proofs: ProofService::new(Arc::new(store.clone()), Some(Arc::new(UploadedObjects))),
            listings: ListingService::new(shared.clone())
                .with_publishing(shared, Arc::new(VerifiedHosts)),
            listing_store,
            store,
            pool,
            admin,
        })
    }

    pub async fn draft(&self, host_id: Uuid) -> Listing {
        testing::sign_up(&self.pool, host_id).await;
        let input = CreateListingInput {
            title: "Proof House".to_owned(),
            description: "A complete listing used by the proof integration test.".to_owned(),
            address: Address {
                line1: format!("{} Proof Way", &testing::unique_street_code()[..6]),
                city: "Phoenix".to_owned(),
                country_code: "US".to_owned(),
                latitude: 33.4,
                longitude: -112.1,
                ..Address::default()
            },
            listing_type: ListingType::ENTIRE_PLACE,
            property_type: PropertyType::HOUSE,
            max_guests: 4,
            minimum_age_to_book: 21,
            bedrooms: 2,
            beds: 2,
            bathrooms: 1.5,
            ..CreateListingInput::default()
        };
        let listing = self.listings.create_listing(host_id, input).await.unwrap();
        self.listing_store
            .set_price(host_id, listing.id, 12_000)
            .await
            .unwrap();
        self.listing_store
            .set_booking_url(host_id, listing.id, "https://book.example.com/place")
            .await
            .unwrap();
        for _ in 0..5 {
            let photo = ListingPhoto {
                id: Uuid::new_v4(),
                object_key: format!("listings/{}/{}.jpg", listing.id, Uuid::new_v4()),
                ..ListingPhoto::default()
            };
            self.listing_store
                .add_photo(host_id, listing.id, &photo)
                .await
                .unwrap();
        }
        listing
    }

    pub async fn make_admin(&self) -> Uuid {
        let admin_id = Uuid::new_v4();
        sqlx::query("INSERT INTO app.accounts (id, clerk_user_id) VALUES ($1, $2)")
            .bind(admin_id)
            .bind(format!("user_test_{admin_id}"))
            .execute(&self.admin)
            .await
            .unwrap();
        sqlx::query("INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)")
            .bind(admin_id)
            .bind(format!("{admin_id}@admin.test"))
            .execute(&self.admin)
            .await
            .unwrap();
        admin_id
    }

    pub async fn submit_for(&self, host_id: Uuid, listing_id: Uuid) -> Proof {
        let key = new_key(listing_id);
        self.proofs
            .submit(host_id, listing_id, UTILITY_BILL, &key)
            .await
            .unwrap()
    }

    pub async fn submit(&self, listing: &Listing) -> Proof {
        self.submit_for(listing.host_id, listing.id).await
    }

    pub async fn is_due(&self, proof_id: Uuid) -> bool {
        self.store
            .files_due_for_deletion(500)
            .await
            .unwrap()
            .iter()
            .any(|file| file.proof_id == proof_id)
    }

    pub async fn latest(&self, listing: &Listing) -> Proof {
        self.store
            .latest(listing.host_id, listing.id)
            .await
            .unwrap()
            .unwrap()
    }

    pub async fn pass(&self, account_id: Uuid, at: DateTime<Utc>) {
        testing::sign_up(&self.pool, account_id).await;
        PostgresVerificationStore::new(self.pool.clone())
            .record_pass(account_id, &format!("native_{}", Uuid::new_v4()), at)
            .await
            .unwrap();
    }

    async fn pass_with_name(&self, account_id: Uuid, name: &IdName) -> Uuid {
        self.pass(account_id, Utc::now().trunc_subsecs(0)).await;
        let completed = PostgresVerificationStore::new(self.pool.clone())
            .latest_completed(account_id)
            .await
            .unwrap()
            .unwrap();
        sqlx::query("INSERT INTO app.identity_names (verification_id, account_id, first_name, middle_name, last_name, suffix, verified_at) VALUES ($1, $2, $3, $4, $5, $6, now())")
            .bind(completed.id)
            .bind(account_id)
            .bind(&name.first)
            .bind(&name.middle)
            .bind(&name.last)
            .bind(&name.suffix)
            .execute(&self.admin)
            .await
            .unwrap();
        completed.id
    }

    async fn age(&self, proof_id: Uuid, column: &str, days: i32) {
        sqlx::query(AssertSqlSafe(format!(
            "UPDATE app.property_proofs SET {column} = now() - make_interval(days => $2) WHERE id = $1"
        )))
        .bind(proof_id)
        .bind(days)
        .execute(&self.admin)
        .await
        .unwrap();
    }

    async fn name_count(&self, account_id: Uuid) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM app.identity_names WHERE account_id = $1")
            .bind(account_id)
            .fetch_one(&self.admin)
            .await
            .unwrap()
    }
}

fn new_key(listing_id: Uuid) -> String {
    format!("{}{}.pdf", key_prefix(listing_id), Uuid::new_v4())
}

#[tokio::test]
async fn rejected_proof_shows_the_reason_and_allows_resubmission() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let listing = f.draft(Uuid::new_v4()).await;
    let admin_id = f.make_admin().await;
    let first = f.submit(&listing).await;

    f.proofs
        .decide(admin_id, first.id, REJECT, "Name does not match")
        .await
        .unwrap();
    let latest = f
        .proofs
        .status(listing.host_id, listing.id)
        .await
        .unwrap()
        .unwrap();

    assert_eq!(latest.status, REJECTED);
    assert_eq!(latest.rejection_reason, "Name does not match");
    f.submit(&listing).await;
}

#[tokio::test]
async fn second_submission_while_one_is_pending_is_refused() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let listing = f.draft(Uuid::new_v4()).await;
    f.submit(&listing).await;

    let second = f
        .proofs
        .submit(listing.host_id, listing.id, DEED, &new_key(listing.id))
        .await;

    assert!(matches!(second, Err(Error::ProofPending)));
}

#[tokio::test]
async fn hosts_cannot_submit_proof_for_someone_elses_listing() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let listing = f.draft(Uuid::new_v4()).await;

    let outcome = f
        .proofs
        .submit(Uuid::new_v4(), listing.id, LEASE, &new_key(listing.id))
        .await;

    assert!(matches!(
        outcome,
        Err(Error::ListingNotFound | Error::NotListingOwner)
    ));
}

#[tokio::test]
async fn only_admins_can_see_or_decide_other_hosts_proofs() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let listing = f.draft(Uuid::new_v4()).await;
    let proof = f.submit(&listing).await;
    let stranger = Uuid::new_v4();

    let mut tx = db::user_tx(&f.pool, stranger).await.unwrap();
    let visible: i64 = sqlx::query_scalar("SELECT count(*) FROM app.property_proofs WHERE id = $1")
        .bind(proof.id)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(visible, 0);
    assert!(matches!(
        f.proofs.list_submitted(stranger).await,
        Err(Error::NotAdmin)
    ));
    assert!(matches!(
        f.proofs.decide(stranger, proof.id, APPROVE, "").await,
        Err(Error::NotAdmin)
    ));
}

#[tokio::test]
async fn database_refuses_self_approval_by_the_host() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let listing = f.draft(Uuid::new_v4()).await;
    let proof = f.submit(&listing).await;

    let mut tx = db::user_tx(&f.pool, listing.host_id).await.unwrap();
    let updated = sqlx::query(
        "UPDATE app.property_proofs
         SET status = 'approved', reviewed_by = $2, reviewed_at = now(), updated_at = now()
         WHERE id = $1",
    )
    .bind(proof.id)
    .bind(listing.host_id)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    assert_eq!(updated.rows_affected(), 0);
}

#[tokio::test]
async fn admin_can_approve_and_revoke_their_own_listing() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let admin_id = f.make_admin().await;
    let listing = f.draft(admin_id).await;
    let proof = f.submit(&listing).await;

    f.proofs
        .decide(admin_id, proof.id, APPROVE, "")
        .await
        .unwrap();
    f.proofs
        .revoke(admin_id, proof.id, "Moved out.")
        .await
        .unwrap();
}

#[tokio::test]
async fn decided_proof_cannot_be_decided_again() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let listing = f.draft(Uuid::new_v4()).await;
    let admin_id = f.make_admin().await;
    let proof = f.submit(&listing).await;
    f.proofs
        .decide(admin_id, proof.id, APPROVE, "")
        .await
        .unwrap();

    let again = f
        .proofs
        .decide(admin_id, proof.id, REJECT, "changed my mind")
        .await;

    assert!(matches!(again, Err(Error::NotAwaitingReview)));
}

#[tokio::test]
async fn admin_queue_lists_submitted_proofs_with_address() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let listing = f.draft(Uuid::new_v4()).await;
    let admin_id = f.make_admin().await;
    let proof = f.submit(&listing).await;

    let items = f.proofs.list_submitted(admin_id).await.unwrap();
    let item = items
        .iter()
        .find(|item| item.proof.id == proof.id)
        .expect("submitted proof in the admin queue");

    assert_eq!(item.address_line1, listing.address.line1);
    assert_eq!(item.country_code, "US");
    assert!(item.document_url.contains(&proof.object_key));
}

#[tokio::test]
async fn proofs_cannot_be_deleted_by_the_application() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let listing = f.draft(Uuid::new_v4()).await;
    let proof = f.submit(&listing).await;

    let mut tx = db::user_tx(&f.pool, listing.host_id).await.unwrap();
    let deleted = sqlx::query("DELETE FROM app.property_proofs WHERE id = $1")
        .bind(proof.id)
        .execute(&mut *tx)
        .await;

    assert!(deleted.is_err());
}

#[tokio::test]
async fn only_the_migrator_can_grant_admin() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let account = Uuid::new_v4();

    let mut tx = db::user_tx(&f.pool, account).await.unwrap();
    let granted = sqlx::query(
        "INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, 'self@grant.test')",
    )
    .bind(account)
    .execute(&mut *tx)
    .await;

    assert!(granted.is_err());
}

#[tokio::test]
async fn reviewer_sees_the_name_from_the_hosts_id() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let named = f.draft(Uuid::new_v4()).await;
    let unnamed = f.draft(Uuid::new_v4()).await;
    let admin_id = f.make_admin().await;
    let verifications = PostgresVerificationStore::new(f.pool.clone());
    let name = IdName {
        first: "John".to_owned(),
        middle: "Michael".to_owned(),
        last: "Smith".to_owned(),
        suffix: "Jr".to_owned(),
    };
    let review_name = async |listing_id: Uuid| {
        f.store
            .list_submitted(admin_id)
            .await
            .unwrap()
            .into_iter()
            .find(|item| item.proof.listing_id == listing_id)
            .map(|item| IdName {
                first: item.id_first_name,
                middle: item.id_middle_name,
                last: item.id_last_name,
                suffix: item.id_name_suffix,
            })
    };
    f.submit(&named).await;
    f.submit(&unnamed).await;

    f.pass_with_name(named.host_id, &name).await;
    assert_eq!(review_name(named.id).await, Some(name.clone()));
    assert_eq!(review_name(unnamed.id).await, Some(IdName::default()));

    let mut tx = db::user_tx(&f.pool, unnamed.host_id).await.unwrap();
    let visible: i64 =
        sqlx::query_scalar("SELECT count(*) FROM app.identity_names WHERE account_id = $1")
            .bind(named.host_id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(visible, 0, "another account cannot read the name");

    let completed = verifications
        .latest_completed(named.host_id)
        .await
        .unwrap()
        .unwrap();
    verifications.mark_redacted(completed.id).await.unwrap();
    assert_eq!(review_name(named.id).await, Some(name.clone()));

    verifications.request_deletion(named.host_id).await.unwrap();
    assert_eq!(review_name(named.id).await, Some(IdName::default()));
}

#[tokio::test]
async fn held_id_name_is_deleted_once_the_hold_is_released() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let host_id = testing::signed_up_account(&f.pool).await;
    let verifications = PostgresVerificationStore::new(f.pool.clone());
    let name = IdName {
        first: "John".to_owned(),
        last: "Smith".to_owned(),
        ..IdName::default()
    };
    let verification_id = f.pass_with_name(host_id, &name).await;
    sqlx::query("INSERT INTO app.identity_verification_holds (id, verification_id, case_reference, approved_by) VALUES ($1, $2, 'case-1', 'counsel')")
        .bind(Uuid::new_v4())
        .bind(verification_id)
        .execute(&f.admin)
        .await
        .unwrap();

    verifications.request_deletion(host_id).await.unwrap();
    assert_eq!(f.name_count(host_id).await, 1);

    sqlx::query("UPDATE app.identity_verification_holds SET released_at = now(), released_by = 'counsel' WHERE verification_id = $1")
        .bind(verification_id)
        .execute(&f.admin)
        .await
        .unwrap();
    verifications.mark_redacted(verification_id).await.unwrap();
    assert_eq!(f.name_count(host_id).await, 0);
}

#[tokio::test]
async fn uploaded_documents_are_due_only_when_no_longer_needed() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let admin_id = f.make_admin().await;
    let decided = async |decision: &str| {
        let listing = f.draft(Uuid::new_v4()).await;
        let proof = f.submit(&listing).await;
        f.proofs
            .decide(admin_id, proof.id, decision, "Name does not match")
            .await
            .unwrap();
        proof
    };

    let waiting = f.submit(&f.draft(Uuid::new_v4()).await).await;
    let rejected = decided(REJECT).await;
    let approved = decided(APPROVE).await;
    assert!(!f.is_due(waiting.id).await);
    assert!(!f.is_due(rejected.id).await);
    assert!(!f.is_due(approved.id).await);

    f.age(rejected.id, "reviewed_at", 29).await;
    assert!(!f.is_due(rejected.id).await);
    f.age(rejected.id, "reviewed_at", 31).await;
    assert!(f.is_due(rejected.id).await);

    f.store.mark_file_deleted(approved.id).await.unwrap();
    f.age(approved.id, "reviewed_at", 89).await;
    assert!(!f.is_due(approved.id).await);
    f.age(approved.id, "reviewed_at", 91).await;
    assert!(f.is_due(approved.id).await);

    f.store.mark_file_deleted(rejected.id).await.unwrap();
    assert!(!f.is_due(rejected.id).await);
    let latest = f
        .store
        .latest(rejected.host_id, rejected.listing_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(latest.object_key, "");
    assert_eq!(latest.status, REJECTED);

    let withdrawn = decided(APPROVE).await;
    f.age(withdrawn.id, "revoked_at", 1).await;
    f.age(withdrawn.id, "reviewed_at", 1).await;
    sqlx::query("UPDATE app.property_proofs SET status = 'rejected', rejection_reason = 'Withdrawn' WHERE id = $1")
        .bind(withdrawn.id)
        .execute(&f.admin)
        .await
        .unwrap();
    assert!(!f.is_due(withdrawn.id).await);
    f.age(withdrawn.id, "revoked_at", 91).await;
    assert!(f.is_due(withdrawn.id).await);
}

#[tokio::test]
async fn deleting_a_draft_queues_its_documents_for_deletion() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let listing = f.draft(Uuid::new_v4()).await;
    let proof = f.submit(&listing).await;

    let stranger = f
        .listing_store
        .delete_untouched(Uuid::new_v4(), listing.id)
        .await;
    assert!(stranger.is_err());
    f.listing_store
        .delete_untouched(listing.host_id, listing.id)
        .await
        .unwrap();

    let queued = f
        .store
        .files_due_for_deletion(500)
        .await
        .unwrap()
        .into_iter()
        .find(|file| file.object_key == proof.object_key)
        .map(|file| file.proof_id);
    assert_eq!(queued, Some(proof.id));
    f.store.mark_file_deleted(proof.id).await.unwrap();
    assert!(!f.is_due(proof.id).await);
}

#[tokio::test]
async fn manager_permission_is_reviewed_with_its_papers_and_ends() {
    let Some(f) = Fixture::new().await else {
        return;
    };
    let admin_id = f.make_admin().await;
    let listing = f.draft(Uuid::new_v4()).await;
    let next_year = Utc::now()
        .checked_add_months(Months::new(12))
        .unwrap()
        .format("%Y-%m-%d")
        .to_string();
    let proof = f
        .proofs
        .submit_authority(
            listing.host_id,
            listing.id,
            Submission {
                relationship: PROPERTY_MANAGER.to_owned(),
                document_type: DEED.to_owned(),
                object_key: new_key(listing.id),
                attachments: vec![SubmittedAttachment {
                    kind: MANAGEMENT_AGREEMENT.to_owned(),
                    object_key: new_key(listing.id),
                }],
                owner_name: "Sam Owner".to_owned(),
                owner_contact: "sam@example.test".to_owned(),
                expires_on: next_year,
            },
        )
        .await
        .unwrap();
    let agreement = proof.attachments[0].object_key.clone();

    let items = f.proofs.list_submitted(admin_id).await.unwrap();
    let reviewed = items
        .iter()
        .find(|item| item.proof.id == proof.id)
        .expect("manager proof in queue");
    assert_eq!(reviewed.proof.relationship, PROPERTY_MANAGER);
    assert_eq!(reviewed.proof.owner_name, "Sam Owner");
    assert_eq!(reviewed.proof.attachments.len(), 1);
    assert_ne!(reviewed.proof.attachments[0].url, "");

    f.proofs
        .decide(admin_id, proof.id, APPROVE, "")
        .await
        .unwrap();
    f.store.expire_authority(Utc::now()).await.unwrap();
    assert_eq!(f.latest(&listing).await.status, APPROVED);
    let later = Utc::now().checked_add_months(Months::new(24)).unwrap();
    f.store.expire_authority(later).await.unwrap();
    assert_eq!(f.latest(&listing).await.status, REJECTED);

    sqlx::query(
        "UPDATE app.property_proofs SET revoked_at = now() - interval '91 days' WHERE id = $1",
    )
    .bind(proof.id)
    .execute(&f.admin)
    .await
    .unwrap();
    let files = f.store.files_due_for_deletion(500).await.unwrap();
    let due = |key: &str| {
        files
            .iter()
            .find(|file| file.object_key == key)
            .map(|file| file.proof_id)
            .expect("file due")
    };
    for id in [due(&proof.object_key), due(&agreement)] {
        f.store.mark_file_deleted(id).await.unwrap();
    }
    let latest = f.latest(&listing).await;
    assert_eq!(latest.owner_name, "");
    assert_eq!(latest.owner_contact, "");
    f.listing_store
        .delete_untouched(listing.host_id, listing.id)
        .await
        .unwrap();
}
