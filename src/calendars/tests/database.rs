use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use chrono::{Days, NaiveDate, TimeDelta, Utc};
use uuid::Uuid;

use super::super::*;
use super::{calendar_of, event_of};
use crate::availability::{AvailabilityService, PostgresAvailabilityStore};
use crate::bookings::{
    self, BookingService, CreateBookingInput, DetailStore, PostgresBookingStore,
};
use crate::listings::{
    Address, CreateListingInput, ListingService, ListingType, PostgresListingStore, PropertyType,
};
use crate::{db, testing};

struct FeedStub(Mutex<Vec<u8>>);

impl FeedStub {
    fn serve(&self, data: Vec<u8>) {
        *self.0.lock().unwrap() = data;
    }
}

#[async_trait]
impl Fetcher for FeedStub {
    async fn fetch(&self, _: &str) -> Result<Vec<u8>, Error> {
        Ok(self.0.lock().unwrap().clone())
    }
}

#[tokio::test]
async fn synced_dates_block_bookings_and_our_bookings_are_exported() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let host_id = testing::signed_up_account(&pool).await;
    let listing = ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
        .create_listing(
            host_id,
            CreateListingInput {
                title: "Calendar Sync House".to_owned(),
                description: "A complete listing used by the calendar sync test.".to_owned(),
                address: Address {
                    line1: format!("4 Test Way {}", testing::unique_street_code()),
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
            },
        )
        .await
        .expect("create listing");
    let mut tx = db::user_tx(&pool, host_id).await.unwrap();
    sqlx::query("UPDATE app.listings SET status = 'published' WHERE id = $1")
        .bind(listing.id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let first = Utc::now().date_naive() + Days::new(40);
    let date = |offset: u64| -> NaiveDate { first + Days::new(offset) };
    let stamp = |offset: u64| date(offset).format("%Y%m%d").to_string();
    let busy = |uid: &str, from: u64, to: u64| {
        calendar_of(&[event_of(&[
            uid,
            &format!("DTSTART:{}", stamp(from)),
            &format!("DTEND:{}", stamp(to)),
        ])])
    };
    let feed = Arc::new(FeedStub(Mutex::new(busy("UID:x", 0, 3))));
    let mut service = CalendarService::new(
        Arc::new(PostgresCalendarStore::new(pool.clone())),
        feed.clone(),
    );

    assert!(service.overview(Uuid::new_v4(), listing.id).await.is_err());
    let added = service
        .add_feed(
            host_id,
            listing.id,
            "Other site",
            &format!("https://other.test/{}.ics", Uuid::new_v4()),
        )
        .await
        .unwrap();
    assert_eq!(added.feeds.len(), 1);
    assert_eq!(added.feeds[0].blocked_nights, 3);
    assert_eq!(added.blocks.len(), 1);

    let booking_service = BookingService::new(Arc::new(PostgresBookingStore::new(pool.clone())));
    let book = async |from: u64, to: u64| {
        let guest = testing::signed_up_account(&pool).await;
        booking_service
            .create_booking(
                guest,
                CreateBookingInput {
                    listing_id: listing.id,
                    starts_on: date(from),
                    ends_on: date(to),
                    expected_total_cents: None,
                    can_take_payment: false,
                },
            )
            .await
    };
    assert!(matches!(
        book(1, 4).await,
        Err(bookings::Error::BookingOverlaps)
    ));
    let ours = book(3, 6).await.expect("booking on the checkout day");

    let booked = AvailabilityService::new(Arc::new(PostgresAvailabilityStore::new(pool.clone())))
        .booked_ranges(listing.id)
        .await
        .unwrap();
    assert_eq!(booked.len(), 2, "{booked:?}");

    let exported = |bytes: Vec<u8>| String::from_utf8(bytes).unwrap();
    let calendar = exported(service.export(&added.export_token).await.unwrap());
    assert!(calendar.contains(&ours.id.to_string()), "{calendar}");
    assert!(
        !calendar.contains(&format!("DTSTART;VALUE=DATE:{}", stamp(0))),
        "{calendar}"
    );
    let reset = service.reset_link(host_id, listing.id).await.unwrap();
    assert_ne!(reset.export_token, added.export_token);
    assert!(matches!(
        service.export(&added.export_token).await,
        Err(Error::CalendarUnknown)
    ));

    feed.serve(b"<html>".to_vec());
    let failed = service
        .refresh(host_id, listing.id, added.feeds[0].id)
        .await
        .unwrap();
    assert!(!failed.feeds[0].last_error.is_empty());
    assert_eq!(failed.blocks.len(), 1);

    feed.serve(busy("UID:y", 4, 8));
    service.now = Arc::new(|| Utc::now() + TimeDelta::hours(1));
    service.sweep().await.unwrap();
    let synced = service.overview(host_id, listing.id).await.unwrap();
    assert!(synced.feeds[0].last_error.is_empty());
    assert_eq!(synced.conflicts.len(), 1);
    let approval = PostgresBookingStore::new(pool.clone())
        .decide(
            host_id,
            ours.id,
            bookings::Status::Confirmed,
            "",
            Utc::now(),
        )
        .await;
    assert!(
        matches!(approval, Err(bookings::Error::BookingOverlaps)),
        "{approval:?}"
    );

    feed.serve(busy("UID:y", 4, 9));
    service.sync_listing(host_id, listing.id).await.unwrap();
    let resynced = service.overview(host_id, listing.id).await.unwrap();
    assert_eq!(resynced.feeds[0].blocked_nights, 5);
    book(0, 2).await.expect("freed dates are bookable");

    let day = |offset: u64| date(offset).format("%Y-%m-%d").to_string();
    assert!(matches!(
        service.block(host_id, listing.id, &day(3), &day(5)).await,
        Err(Error::DatesBooked)
    ));
    let blocked = service
        .block(host_id, listing.id, &day(20), &day(23))
        .await
        .unwrap();
    let mine = blocked
        .blocks
        .iter()
        .find(|block| !block.id.is_empty())
        .expect("the host block has an id")
        .id
        .clone();
    let mine_id: Uuid = mine.parse().unwrap();
    assert!(matches!(
        service.block(host_id, listing.id, &day(22), &day(24)).await,
        Err(Error::AlreadyBlocked)
    ));
    assert!(matches!(
        book(21, 22).await,
        Err(bookings::Error::BookingOverlaps)
    ));
    assert!(exported(service.export(&reset.export_token).await.unwrap()).contains(&mine));
    let own = booking_service
        .create_booking(
            host_id,
            CreateBookingInput {
                listing_id: listing.id,
                starts_on: date(30),
                ends_on: date(32),
                expected_total_cents: None,
                can_take_payment: false,
            },
        )
        .await;
    assert!(matches!(own, Err(bookings::Error::OwnListing)), "{own:?}");
    assert!(matches!(
        service.unblock(Uuid::new_v4(), listing.id, mine_id).await,
        Err(Error::ListingNotFound)
    ));
    service.unblock(host_id, listing.id, mine_id).await.unwrap();
    book(21, 22).await.expect("unblocked dates are bookable");

    let removed = service
        .remove_feed(host_id, listing.id, added.feeds[0].id)
        .await
        .unwrap();
    assert!(removed.feeds.is_empty());
    assert!(removed.blocks.is_empty());
}

struct TogetherFeed(tokio::sync::Barrier);

#[async_trait]
impl Fetcher for TogetherFeed {
    async fn fetch(&self, _: &str) -> Result<Vec<u8>, Error> {
        self.0.wait().await;
        Ok(calendar_of(&[]))
    }
}

#[tokio::test]
async fn racing_additions_cannot_pass_the_calendar_limit() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let host_id = testing::signed_up_account(&pool).await;
    let listing = ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
        .create_listing(
            host_id,
            CreateListingInput {
                title: "Calendar Limit House".to_owned(),
                description: "A complete listing used by the calendar limit test.".to_owned(),
                address: Address {
                    line1: format!("9 Test Way {}", testing::unique_street_code()),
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
            },
        )
        .await
        .expect("create listing");
    let service = CalendarService::new(
        Arc::new(PostgresCalendarStore::new(pool.clone())),
        Arc::new(TogetherFeed(tokio::sync::Barrier::new(12))),
    );
    let addresses: Vec<String> = (0..12)
        .map(|_| format!("https://other.test/{}.ics", Uuid::new_v4()))
        .collect();

    let outcomes = futures_util::future::join_all(
        addresses
            .iter()
            .map(|address| service.add_feed(host_id, listing.id, "Other site", address)),
    )
    .await;

    let refused = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, Err(Error::TooManyFeeds)))
        .count();
    assert_eq!(refused, 2, "{outcomes:?}");
    let kept = service.overview(host_id, listing.id).await.unwrap();
    assert_eq!(kept.feeds.len(), 10);
}
