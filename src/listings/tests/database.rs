use std::sync::Arc;

use sqlx::PgPool;
use uuid::Uuid;

use super::super::*;
use super::stubs::*;
use crate::accounts::{NameStore, PostgresAccountStore};
use crate::{db, testing};

pub struct AlwaysVerified;

#[async_trait::async_trait]
impl HostVerifier for AlwaysVerified {
    async fn current_verification_id(&self, _: Uuid) -> Result<Option<Uuid>, BoxError> {
        Ok(Some(Uuid::nil()))
    }
}

pub struct Fixture {
    pub pool: PgPool,
    pub store: PostgresListingStore,
    pub service: ListingService,
}

impl Fixture {
    pub async fn new() -> Option<Self> {
        let pool = testing::pool().await?;
        let store = PostgresListingStore::new(pool.clone());
        let shared = Arc::new(store.clone());
        let service =
            ListingService::new(shared.clone()).with_publishing(shared, Arc::new(AlwaysVerified));
        Some(Self {
            pool,
            store,
            service,
        })
    }

    pub async fn signed_up_host(&self) -> Uuid {
        testing::signed_up_account(&self.pool).await
    }

    pub async fn create(&self, input: CreateListingInput) -> Listing {
        let host_id = self.signed_up_host().await;
        self.service
            .create_listing(host_id, input)
            .await
            .expect("create listing")
    }

    pub async fn add_photo(&self, listing: &Listing, screening: PhotoScreening) -> ListingPhoto {
        let photo = ListingPhoto {
            id: Uuid::new_v4(),
            object_key: own_key(listing.id),
            screening,
            ..ListingPhoto::default()
        };
        self.store
            .add_photo(listing.host_id, listing.id, &photo)
            .await
            .expect("add photo");
        photo
    }

    pub async fn link(&self, listing: &Listing) {
        self.store
            .set_booking_url(
                listing.host_id,
                listing.id,
                "https://book.example.com/place",
            )
            .await
            .expect("booking link");
    }

    pub async fn price_and_picture(&self, listing: &Listing) {
        self.link(listing).await;
        self.store
            .set_price(listing.host_id, listing.id, 12_000)
            .await
            .expect("price");
        for _ in 0..5 {
            self.add_photo(listing, PhotoScreening::default()).await;
        }
    }

    pub async fn publish(&self, listing: &Listing) -> Result<(), Error> {
        self.service
            .publish_listing(listing.host_id, listing.id)
            .await
    }
}

pub fn input_at(line1: String, line2: &str, postal_code: &str) -> CreateListingInput {
    CreateListingInput {
        address: Address {
            line1,
            line2: line2.to_owned(),
            city: "Phoenix".to_owned(),
            postal_code: postal_code.to_owned(),
            country_code: "US".to_owned(),
            latitude: 33.4,
            longitude: -112.1,
            ..Address::default()
        },
        ..valid_create_input()
    }
}

pub fn unique_input() -> CreateListingInput {
    input_at(
        format!("1 Test Way {}", testing::unique_street_code()),
        "",
        "",
    )
}

async fn publish_directly(pool: &PgPool, listing: &Listing) {
    let mut tx = db::user_tx(pool, listing.host_id).await.expect("begin");
    sqlx::query(
        "UPDATE app.listings SET status = 'published', nightly_price_cents = 25000 WHERE id = $1",
    )
    .bind(listing.id)
    .execute(&mut *tx)
    .await
    .expect("publish");
    tx.commit().await.expect("commit");
}

async fn count(pool: &PgPool, listing: &Listing, query: &'static str) -> i64 {
    let mut tx = db::user_tx(pool, listing.host_id).await.expect("begin");
    let total = sqlx::query_scalar(query)
        .bind(listing.id)
        .fetch_one(&mut *tx)
        .await
        .expect("count");
    tx.commit().await.expect("commit");
    total
}

#[tokio::test]
async fn batched_child_inserts_write_every_row_and_reject_unknown_amenities() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let mut input = unique_input();
    input.amenities = vec![Amenity::WIFI, Amenity::KITCHEN];
    input.rules = None;
    let listing = fixture.create(input).await;
    let pool = &fixture.pool;
    let amenities = "SELECT count(*) FROM app.listing_amenities WHERE listing_id = $1";
    assert_eq!(count(pool, &listing, amenities).await, 2);

    let photos: Vec<ListingPhoto> = ["Front", "", "Pool"]
        .into_iter()
        .zip(0..)
        .map(|(alt_text, position)| ListingPhoto {
            id: Uuid::new_v4(),
            object_key: format!("listings/a/{position}.jpg"),
            alt_text: alt_text.to_owned(),
            position,
            ..ListingPhoto::default()
        })
        .collect();
    let rules = [
        HouseRule {
            title: "No parties".to_owned(),
            description: String::new(),
        },
        HouseRule {
            title: "Quiet hours".to_owned(),
            description: "After 10 pm".to_owned(),
        },
    ];
    let mut tx = db::user_tx(pool, listing.host_id).await.expect("begin");
    insert_listing_photos(&mut tx, listing.id, &photos)
        .await
        .expect("photos");
    insert_listing_rules(&mut tx, listing.id, &rules)
        .await
        .expect("rules");
    tx.commit().await.expect("commit");
    for (query, expected) in [
        (
            "SELECT count(*) FROM app.listing_photos WHERE listing_id = $1",
            3,
        ),
        (
            "SELECT count(*) FROM app.listing_rules WHERE listing_id = $1",
            2,
        ),
        (
            "SELECT count(*) FROM app.listing_photos WHERE listing_id = $1 AND alt_text IS NULL",
            1,
        ),
        (
            "SELECT count(*) FROM app.listing_rules WHERE listing_id = $1 AND description IS NULL",
            1,
        ),
    ] {
        assert_eq!(count(pool, &listing, query).await, expected, "{query}");
    }

    let mut tx = db::user_tx(pool, listing.host_id).await.expect("begin");
    let unknown = insert_listing_amenities(&mut tx, listing.id, &["not_in_catalog".into()]).await;
    assert_eq!(
        unknown.expect_err("unknown amenity").to_string(),
        "amenity catalog is missing 1 of 1 requested amenities"
    );
    insert_listing_amenities(&mut tx, listing.id, &[])
        .await
        .expect("no amenities");
    insert_listing_photos(&mut tx, listing.id, &[])
        .await
        .expect("no photos");
    insert_listing_rules(&mut tx, listing.id, &[])
        .await
        .expect("no rules");
}

#[tokio::test]
async fn public_reads_return_only_published_listings_without_a_user() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let mut input = unique_input();
    input.property_type = PropertyType::CABIN;
    input.amenities = vec![Amenity::WIFI];
    let draft = fixture.create(input.clone()).await;
    let published = fixture
        .service
        .create_listing(draft.host_id, input)
        .await
        .expect("create");
    let photo = ListingPhoto {
        id: Uuid::new_v4(),
        object_key: "listings/test/0.jpg".to_owned(),
        ..ListingPhoto::default()
    };
    fixture
        .store
        .add_photo(published.host_id, published.id, &photo)
        .await
        .expect("photo");
    publish_directly(&fixture.pool, &published).await;

    let hidden = fixture.store.get_published(draft.id).await;
    assert!(matches!(hidden, Err(Error::ListingNotFound)));
    let found = fixture
        .store
        .get_published(published.id)
        .await
        .expect("public");
    assert_eq!(found.property_type, PropertyType::CABIN);
    assert_eq!(found.price.map(|price| price.nightly_cents), Some(25_000));
    assert_eq!(found.photos.len(), 1);
    assert_eq!(found.photos[0].object_key, "listings/test/0.jpg");
    assert_eq!(found.amenities.len(), 1);

    let listed = fixture.store.list_published().await.expect("list");
    assert!(listed.iter().all(|listing| listing.id != draft.id));
    fixture
        .store
        .list_featured(1, 8)
        .await
        .expect("featured query");
}

#[tokio::test]
async fn the_backfill_store_sees_only_published_photos_and_replaces_a_key_once() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let listing = fixture.create(unique_input()).await;
    let photo = fixture.add_photo(&listing, PhotoScreening::PASSED).await;
    let wanted = PhotoToResize {
        host_id: listing.host_id,
        listing_id: listing.id,
        photo_id: photo.id,
        object_key: photo.object_key.clone(),
    };
    let store = &fixture.store;
    let drafts = store.published_photos().await.expect("photos");
    assert!(!drafts.contains(&wanted));
    publish_directly(&fixture.pool, &listing).await;
    let published = store.published_photos().await.expect("photos");
    assert!(published.contains(&wanted));

    let replace = |suffix: &str| format!("{}{suffix}", photo.object_key);
    let first = store.replace_photo_key(&wanted, &replace("x")).await;
    assert!(first.expect("replace"));
    let again = store.replace_photo_key(&wanted, &replace("y")).await;
    assert!(!again.expect("stale replace"));
}

#[tokio::test]
async fn a_published_listing_shows_its_hosts_account_name_and_photo() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let names = PostgresAccountStore::new(fixture.pool.clone());
    let host_id = fixture.signed_up_host().await;
    names
        .remember(host_id, "Before B.", "")
        .await
        .expect("remember");
    let listing = fixture
        .service
        .create_listing(host_id, unique_input())
        .await
        .expect("create");
    fixture.price_and_picture(&listing).await;
    fixture.publish(&listing).await.expect("publish");

    for (name, avatar) in [
        ("Before B.", ""),
        ("After A.", "https://img.example.com/a.png"),
    ] {
        names
            .remember(host_id, name, avatar)
            .await
            .expect("remember");
        let public = fixture
            .store
            .get_published(listing.id)
            .await
            .expect("public");
        assert_eq!(
            (public.host_name.as_str(), public.host_avatar_url.as_str()),
            (name, avatar)
        );
    }
}

#[tokio::test]
async fn a_hosts_places_say_whether_they_have_photos() {
    let Some(fixture) = Fixture::new().await else {
        return;
    };
    let street = format!("{} Photo Way", &testing::unique_street_code()[..8]);
    let listing = fixture.create(input_at(street, "", "85016")).await;
    let has_photos = async || {
        let places = fixture.store.list_for_host(listing.host_id).await.unwrap();
        assert_eq!(places.len(), 1);
        places[0].has_photos
    };
    assert!(!has_photos().await);
    fixture.add_photo(&listing, PhotoScreening::PENDING).await;
    assert!(has_photos().await);
}
