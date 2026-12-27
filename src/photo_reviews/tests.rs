use std::sync::Arc;
use std::time::Duration;

use super::*;
use crate::listings::{
    Address, CreateListingInput, Listing, ListingPhoto, ListingService, MediaStore, PhotoScreening,
    PhotoSigner, PostgresListingStore, ScreeningVerdict,
};
use crate::testing;

struct OneAdmin(Uuid);

#[async_trait]
impl AdminChecker for OneAdmin {
    async fn is_admin(&self, account_id: Uuid) -> Result<bool, BoxError> {
        Ok(account_id == self.0)
    }
}

struct Signer;

#[async_trait]
impl PhotoSigner for Signer {
    async fn presign_download(&self, key: &str, _: Duration) -> Result<String, BoxError> {
        Ok(format!("https://photos.example.com/{key}"))
    }
}

struct Fixture {
    service: PhotoReviewService,
    listings: PostgresListingStore,
    superuser: sqlx::PgPool,
    admin: Uuid,
    host: Uuid,
}

impl Fixture {
    async fn new() -> Option<Self> {
        let pool = testing::pool().await?;
        let superuser = testing::superuser_pool().await?;
        let admin = testing::signed_up_account(&pool).await;
        let host = testing::signed_up_account(&pool).await;
        sqlx::query("INSERT INTO app.admin_accounts (account_id, email) VALUES ($1, $2)")
            .bind(admin)
            .bind(format!("{admin}@example.com"))
            .execute(&superuser)
            .await
            .expect("add admin");
        Some(Self {
            service: PhotoReviewService::new(
                Arc::new(PostgresPhotoReviewStore::new(pool.clone())),
                Arc::new(OneAdmin(admin)),
                Arc::new(Signer),
            ),
            listings: PostgresListingStore::new(pool),
            superuser,
            admin,
            host,
        })
    }

    async fn unsure_photo(&self, host_id: Uuid) -> (Listing, Uuid) {
        let input = CreateListingInput {
            title: "Desert casita".to_owned(),
            description: "A calm place to stay near the desert trails.".to_owned(),
            listing_type: "entire_place".to_owned().into(),
            property_type: "house".to_owned().into(),
            address: Address {
                line1: format!("9 Review Way {}", testing::unique_street_code()),
                city: "Phoenix".to_owned(),
                country_code: "US".to_owned(),
                latitude: 33.4,
                longitude: -112.1,
                ..Address::default()
            },
            max_guests: 2,
            minimum_age_to_book: 21,
            beds: 1,
            bathrooms: 1.0,
            ..CreateListingInput::default()
        };
        let listing = ListingService::new(Arc::new(self.listings.clone()))
            .create_listing(host_id, input)
            .await
            .expect("listing");
        let photo = ListingPhoto {
            id: Uuid::new_v4(),
            object_key: format!("listings/{}/{}.jpg", listing.id, Uuid::new_v4()),
            screening: PhotoScreening::PENDING,
            ..ListingPhoto::default()
        };
        self.listings
            .add_photo(host_id, listing.id, &photo)
            .await
            .expect("photo");
        let verdict = ScreeningVerdict {
            photo_id: photo.id,
            upload_key: photo.object_key.clone(),
            screened_key: photo.object_key,
            needs_review: true,
            ..ScreeningVerdict::default()
        };
        let recorded = self
            .listings
            .record_screening(host_id, listing.id, &verdict)
            .await;
        assert!(recorded.expect("record"));
        (listing, photo.id)
    }

    async fn photo(&self, listing: &Listing) -> ListingPhoto {
        self.listings
            .setup(listing.host_id, listing.id)
            .await
            .expect("setup")
            .photos
            .remove(0)
    }

    async fn close(self) {
        sqlx::query("DELETE FROM app.admin_accounts WHERE account_id = $1")
            .bind(self.admin)
            .execute(&self.superuser)
            .await
            .expect("remove admin");
    }
}

#[tokio::test]
async fn the_team_approves_or_refuses_a_waiting_photo_once() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let service = &fixture.service;
    let (listing, photo_id) = fixture.unsure_photo(fixture.host).await;
    assert!(fixture.photo(&listing).await.in_review);
    let waiting = service.waiting(fixture.admin).await.expect("waiting");
    let shown = waiting
        .iter()
        .find(|photo| photo.id == photo_id)
        .expect("in the queue");
    assert_eq!(shown.listing_title, "Desert casita");
    assert!(
        !shown.own
            && shown
                .url
                .starts_with("https://photos.example.com/listings/")
    );

    let vague = service.decide(fixture.admin, photo_id, "refuse", "").await;
    assert!(matches!(vague, Err(Error::InvalidDecision)));
    service
        .decide(fixture.admin, photo_id, "approve", "")
        .await
        .expect("approve");
    assert_eq!(
        fixture.photo(&listing).await.screening,
        PhotoScreening::PASSED
    );
    let again = service
        .decide(fixture.admin, photo_id, "refuse", "unrelated")
        .await;
    assert!(matches!(again, Err(Error::NotFound)));

    let (listing, photo_id) = fixture.unsure_photo(fixture.host).await;
    service
        .decide(fixture.admin, photo_id, "refuse", "unrelated")
        .await
        .expect("refuse");
    let refused = fixture.photo(&listing).await;
    assert_eq!(refused.screening, PhotoScreening::REFUSED);
    assert_eq!(refused.refusal, Some(PhotoRefusal::UNRELATED));
    fixture.close().await;
}

#[tokio::test]
async fn hosts_and_the_photo_owner_cannot_decide() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let (_, photo_id) = fixture.unsure_photo(fixture.host).await;
    let by_host = fixture
        .service
        .decide(fixture.host, photo_id, "approve", "")
        .await;
    assert!(matches!(by_host, Err(Error::NotFound)));
    assert!(matches!(
        fixture.service.waiting(fixture.host).await,
        Err(Error::NotFound)
    ));
    let (_, own_photo) = fixture.unsure_photo(fixture.admin).await;
    let own = fixture
        .service
        .decide(fixture.admin, own_photo, "approve", "")
        .await;
    assert!(matches!(own, Err(Error::NotFound)));
    fixture.close().await;
}
