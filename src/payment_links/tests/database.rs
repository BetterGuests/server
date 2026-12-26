use std::sync::Arc;

use sqlx::PgPool;
use uuid::Uuid;

use crate::listings::{
    Address, CreateListingInput, ListingService, ListingType, PostgresListingStore, PropertyType,
};
use crate::payment_links::{Error, PostgresStore, Store};
use crate::testing;

const URL: &str = "https://stay.example.com/p?in=2026-01-03&out=2026-01-05";

async fn listing_of(pool: &PgPool, host: Uuid) -> Uuid {
    ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
        .create_listing(
            host,
            CreateListingInput {
                title: "Harbor Loft".to_owned(),
                description: "A quiet loft by the harbor, used by the payment link tests."
                    .to_owned(),
                address: Address {
                    line1: format!("5 Harbor Road {}", testing::unique_street_code()),
                    city: "Seaside".to_owned(),
                    country_code: "US".to_owned(),
                    latitude: 45.99,
                    longitude: -123.92,
                    ..Address::default()
                },
                listing_type: ListingType::ENTIRE_PLACE,
                property_type: PropertyType::HOUSE,
                max_guests: 4,
                minimum_age_to_book: 18,
                bedrooms: 2,
                beds: 2,
                bathrooms: 1.0,
                ..CreateListingInput::default()
            },
        )
        .await
        .expect("create listing")
        .id
}

#[tokio::test]
async fn only_the_host_reads_or_changes_the_link_and_only_the_confirmed_guest_opens_it() {
    let (Some(pool), Some(superuser)) = (testing::pool().await, testing::superuser_pool().await)
    else {
        return;
    };
    let host = testing::signed_up_account(&pool).await;
    let guest = testing::signed_up_account(&pool).await;
    let stranger = testing::signed_up_account(&pool).await;
    let listing = listing_of(&pool, host).await;
    let store = PostgresStore::new(pool.clone());

    assert_eq!(store.find(host, listing).await.unwrap(), None);
    store
        .save(host, listing, "https://old.example.com")
        .await
        .unwrap();
    store.save(host, listing, URL).await.unwrap();
    assert_eq!(
        store.find(host, listing).await.unwrap().as_deref(),
        Some(URL)
    );
    for refused in [
        store.find(stranger, listing).await.map(|_| ()),
        store.save(stranger, listing, URL).await,
        store.remove(stranger, listing).await,
    ] {
        assert!(matches!(refused, Err(Error::ListingNotFound)));
    }

    sqlx::query(
        "UPDATE app.listings SET status = 'published', nightly_price_cents = 10000 WHERE id = $1",
    )
    .bind(listing)
    .execute(&superuser)
    .await
    .unwrap();
    let booking = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on)
         VALUES ($1, $2, $3, 'requested', current_date + 40, current_date + 43)",
    )
    .bind(booking)
    .bind(listing)
    .bind(guest)
    .execute(&superuser)
    .await
    .unwrap();
    assert_eq!(store.for_booking(guest, booking).await.unwrap(), None);
    sqlx::query("UPDATE app.bookings SET status = 'confirmed' WHERE id = $1")
        .bind(booking)
        .execute(&superuser)
        .await
        .unwrap();
    assert_eq!(
        store.for_booking(guest, booking).await.unwrap().as_deref(),
        Some(URL)
    );
    assert_eq!(store.for_booking(stranger, booking).await.unwrap(), None);
    assert_eq!(store.for_booking(host, booking).await.unwrap(), None);

    store.remove(host, listing).await.unwrap();
    assert_eq!(store.find(host, listing).await.unwrap(), None);
    assert_eq!(store.for_booking(guest, booking).await.unwrap(), None);
}
