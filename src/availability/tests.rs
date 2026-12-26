use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::extract::{Path, State};
use axum::http::{StatusCode, header};
use chrono::{DateTime, Days, TimeZone, Utc};
use http_body_util::BodyExt;
use sqlx::PgPool;
use uuid::Uuid;

use super::*;
use crate::bookings::{BookingService, CreateBookingInput, PostgresBookingStore};
use crate::listings::{
    Address, Amenity, CreateListingInput, ListingService, ListingType, PostgresListingStore,
    PropertyType,
};
use crate::{db, testing};

#[derive(Default)]
struct RecordingStore(Mutex<Option<(DateTime<Utc>, i32)>>);

#[async_trait]
impl Store for RecordingStore {
    async fn booked_ranges(
        &self,
        _: Uuid,
        earliest_checkout: DateTime<Utc>,
        limit: i32,
    ) -> Result<Vec<BookedRange>, Error> {
        *self.0.lock().unwrap() = Some((earliest_checkout, limit));
        Ok(Vec::new())
    }
}

#[tokio::test]
async fn stays_still_running_west_of_utc_are_included() {
    let store = Arc::new(RecordingStore::default());
    let mut service = AvailabilityService::new(store.clone());
    service.now = Arc::new(|| Utc.with_ymd_and_hms(2026, 12, 10, 3, 0, 0).unwrap());

    service.booked_ranges(Uuid::new_v4()).await.unwrap();

    let (earliest_checkout, limit) = store.0.lock().unwrap().unwrap();
    assert_eq!(earliest_checkout.date_naive().to_string(), "2026-12-09");
    assert_eq!(limit, MAX_BOOKED_RANGES);
}

#[tokio::test]
async fn the_route_answers_with_an_array_and_without_cache_headers() {
    let reader: Arc<dyn Reader> = Arc::new(AvailabilityService::new(Arc::new(
        RecordingStore::default(),
    )));
    for (listing_id, status, body) in [
        (
            Uuid::new_v4().to_string(),
            StatusCode::OK,
            "{\"booked\":[]}\n",
        ),
        (
            "nope".to_owned(),
            StatusCode::BAD_REQUEST,
            "{\"error\":\"invalid listing id\"}\n",
        ),
    ] {
        let response = list_booked_dates(State(reader.clone()), Path(listing_id)).await;
        assert_eq!(response.status(), status);
        assert!(response.headers().get(header::CACHE_CONTROL).is_none());
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        assert_eq!(bytes, body.as_bytes());
    }
}

async fn run_as(pool: &PgPool, actor_id: Uuid, statement: &'static str, id: Uuid) {
    let mut tx = db::user_tx(pool, actor_id).await.unwrap();
    sqlx::query(statement)
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn booked_dates_show_other_guests_holds_but_not_cancelled_stays() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let host_id = testing::signed_up_account(&pool).await;
    let listing = ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
        .create_listing(
            host_id,
            CreateListingInput {
                title: "Booked Dates House".to_owned(),
                description: "A complete listing used by the booked dates test.".to_owned(),
                address: Address {
                    line1: format!("3 Test Way {}", testing::unique_street_code()),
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
                amenities: vec![Amenity::WIFI],
                ..CreateListingInput::default()
            },
        )
        .await
        .unwrap();
    let service = AvailabilityService::new(Arc::new(PostgresAvailabilityStore::new(pool.clone())));

    assert!(matches!(
        service.booked_ranges(listing.id).await,
        Err(Error::ListingNotFound)
    ));
    run_as(
        &pool,
        host_id,
        "UPDATE app.listings SET status = 'published' WHERE id = $1",
        listing.id,
    )
    .await;

    let bookings = BookingService::new(Arc::new(PostgresBookingStore::new(pool.clone())));
    let first_day = Utc::now().date_naive() + Days::new(20);
    let book = async |guest_id, offset| {
        bookings
            .create_booking(
                guest_id,
                CreateBookingInput {
                    listing_id: listing.id,
                    starts_on: first_day + Days::new(offset),
                    ends_on: first_day + Days::new(offset + 3),
                    expected_total_cents: None,
                    can_take_payment: false,
                },
            )
            .await
            .unwrap()
    };
    book(testing::signed_up_account(&pool).await, 0).await;
    let cancelled_guest = testing::signed_up_account(&pool).await;
    let cancelled = book(cancelled_guest, 10).await;
    run_as(
        &pool,
        cancelled_guest,
        "UPDATE app.bookings SET status = 'cancelled' WHERE id = $1",
        cancelled.id,
    )
    .await;

    assert_eq!(
        service.booked_ranges(listing.id).await.unwrap(),
        [BookedRange {
            starts_on: first_day.to_string(),
            ends_on: (first_day + Days::new(3)).to_string(),
        }]
    );
}
