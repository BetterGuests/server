use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use chrono::Utc;
use sqlx::PgPool;
use uuid::Uuid;

use super::super::*;
use crate::auth::BoxError;
use crate::listings::{
    self, CreateListingInput, ListingService, ListingType, PostgresListingStore, PropertyType,
};
use crate::proofs::{self, PostgresProofStore, ProofService, ReviewItem};
use crate::testing;

struct PdfObjects;

#[async_trait]
impl proofs::ObjectStore for PdfObjects {
    async fn presign_upload(
        &self,
        _: &str,
        _: &str,
        _: i64,
        _: Duration,
    ) -> Result<String, BoxError> {
        Ok(String::new())
    }

    async fn presign_download(&self, _: &str, _: Duration) -> Result<String, BoxError> {
        Ok(String::new())
    }

    async fn stat(&self, _: &str) -> Result<proofs::ObjectInfo, BoxError> {
        Ok(proofs::ObjectInfo {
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

pub struct ScanFixture {
    pub pool: PgPool,
    pub admin: PgPool,
    pub store: PostgresStore,
}

impl ScanFixture {
    pub async fn new() -> Option<Self> {
        let pool = testing::pool().await?;
        let admin = testing::superuser_pool().await?;
        Some(Self {
            store: PostgresStore::new(pool.clone(), true),
            pool,
            admin,
        })
    }

    pub fn reviews(&self) -> ProofService {
        ProofService::new(
            Arc::new(PostgresProofStore::new(self.pool.clone())),
            Some(Arc::new(PdfObjects)),
        )
    }

    pub async fn submitted_proof(&self, line1: &str) -> Uuid {
        let host_id = testing::signed_up_account(&self.pool).await;
        let listing = ListingService::new(Arc::new(PostgresListingStore::new(self.pool.clone())))
            .create_listing(
                host_id,
                CreateListingInput {
                    title: "Scan House".to_owned(),
                    description: "A listing used by the document scan integration test.".to_owned(),
                    address: listings::Address {
                        line1: line1.to_owned(),
                        city: "Phoenix".to_owned(),
                        country_code: "US".to_owned(),
                        latitude: 33.4,
                        longitude: -112.1,
                        ..listings::Address::default()
                    },
                    listing_type: ListingType::ENTIRE_PLACE,
                    property_type: PropertyType::HOUSE,
                    max_guests: 4,
                    minimum_age_to_book: 21,
                    bedrooms: 2,
                    beds: 2,
                    bathrooms: 1.5,
                    ..CreateListingInput::default()
                },
            )
            .await
            .unwrap();
        let key = format!("property-proofs/{}/{}.pdf", listing.id, Uuid::new_v4());
        self.reviews()
            .submit(host_id, listing.id, proofs::UTILITY_BILL, &key)
            .await
            .unwrap()
            .id
    }

    pub async fn due_by_id(&self) -> HashMap<Uuid, Due> {
        self.store
            .due_for_scan(100)
            .await
            .unwrap()
            .into_iter()
            .map(|due| (due.proof_id, due))
            .collect()
    }

    pub async fn admin_account(&self) -> Uuid {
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
}

pub fn street(name: &str) -> String {
    format!("{} {name} Way", &testing::unique_street_code()[..6])
}

pub fn review_item(items: Vec<ReviewItem>, proof_id: Uuid) -> ReviewItem {
    items
        .into_iter()
        .find(|item| item.proof.id == proof_id)
        .expect("proof in the review list")
}

fn scanned(proof_id: Uuid, name_verdict: NameVerdict) -> ScanResult {
    ScanResult {
        proof_id,
        name_verdict,
        scanned_at: Utc::now(),
        ..ScanResult::default()
    }
}

#[tokio::test]
async fn a_scanned_proof_is_not_due_again() {
    let Some(f) = ScanFixture::new().await else {
        return;
    };
    let line1 = street("Scan");
    let proof_id = f.submitted_proof(&line1).await;

    let due = f
        .due_by_id()
        .await
        .remove(&proof_id)
        .expect("new proof due");
    assert_eq!(due.address.line1, line1);
    assert_eq!(due.content_type, "application/pdf");

    let result = ScanResult {
        found_name: "Jason Coawette".to_owned(),
        address_matched: true,
        excerpt: "text".to_owned(),
        ..scanned(proof_id, NameVerdict::Match)
    };
    f.store.record(&result).await.unwrap();
    f.store
        .record(&scanned(proof_id, NameVerdict::NoMatch))
        .await
        .unwrap();
    assert!(!f.due_by_id().await.contains_key(&proof_id));
    let verdict: String =
        sqlx::query_scalar("SELECT name_verdict FROM app.property_proof_scans WHERE proof_id = $1")
            .bind(proof_id)
            .fetch_one(&f.admin)
            .await
            .unwrap();
    assert_eq!(verdict, "match");
}

#[tokio::test]
async fn scan_text_is_forgotten_once_the_document_is_deleted() {
    let Some(f) = ScanFixture::new().await else {
        return;
    };
    let proof_id = f.submitted_proof(&street("Forget")).await;
    let result = ScanResult {
        found_name: "Jason Coawette".to_owned(),
        excerpt: "private text".to_owned(),
        ..scanned(proof_id, NameVerdict::Match)
    };
    f.store.record(&result).await.unwrap();
    sqlx::query("UPDATE app.property_proofs SET file_deleted_at = now() WHERE id = $1")
        .bind(proof_id)
        .execute(&f.admin)
        .await
        .unwrap();

    f.store.forget_deleted_text().await.unwrap();

    let (found, excerpt): (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT found_name, excerpt FROM app.property_proof_scans WHERE proof_id = $1",
    )
    .bind(proof_id)
    .fetch_one(&f.admin)
    .await
    .unwrap();
    assert_eq!((found, excerpt), (None, None));
}

#[tokio::test]
async fn the_app_role_cannot_write_scans_directly() {
    let Some(f) = ScanFixture::new().await else {
        return;
    };
    let proof_id = f.submitted_proof(&street("Locked")).await;

    let written = sqlx::query("INSERT INTO app.property_proof_scans (proof_id, name_verdict, address_matched, scanned_at) VALUES ($1, 'match', true, now())")
        .bind(proof_id)
        .execute(&f.pool)
        .await;

    assert!(written.is_err());
}

#[tokio::test]
async fn the_review_list_carries_the_scan_only_once_it_exists() {
    let Some(f) = ScanFixture::new().await else {
        return;
    };
    let admin_id = f.admin_account().await;
    let proof_id = f.submitted_proof(&street("Review")).await;
    let reviews = f.reviews();

    let before = reviews.list_submitted(admin_id).await.unwrap();
    assert_eq!(review_item(before, proof_id).scan, None);

    let result = ScanResult {
        found_name: "JASON COAWETTE".to_owned(),
        address_matched: true,
        ..scanned(proof_id, NameVerdict::Match)
    };
    f.store.record(&result).await.unwrap();
    let after = reviews.list_submitted(admin_id).await.unwrap();
    let scan = review_item(after, proof_id).scan.expect("scan");
    assert_eq!(scan.found_name, "JASON COAWETTE");
    assert_eq!(scan.name_verdict, "match");
    assert!(scan.address_matched);
}

#[tokio::test]
async fn a_document_that_failed_waits_behind_ones_not_tried() {
    let Some(f) = ScanFixture::new().await else {
        return;
    };
    let failed = f.submitted_proof(&street("Stuck")).await;
    let fresh = f.submitted_proof(&street("Fresh")).await;
    let order = || async {
        let due = f.store.due_for_scan(100).await.unwrap();
        let place = |id| due.iter().position(|proof| proof.proof_id == id);
        (place(failed), place(fresh))
    };

    let (stuck_before, fresh_before) = order().await;
    f.store.record_failure(failed).await.unwrap();
    let (stuck_after, fresh_after) = order().await;

    assert!(stuck_before < fresh_before);
    assert!(fresh_after.unwrap() < stuck_after.unwrap_or(usize::MAX));
}
