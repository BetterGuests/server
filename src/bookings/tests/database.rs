use std::sync::Arc;

use async_trait::async_trait;
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::super::*;
use super::stubs::{later, today};
use crate::guest_tier::Tier;
use crate::host_discounts::{
    self, HostDiscountService, PostgresHostDiscountStore, TierChange, TierResolver,
};
use crate::listings::{
    self, Address, Amenity, CreateListingInput, ListingService, ListingType, MediaStore,
    PostgresListingStore, PropertyType,
};
use crate::pricing::{self, Change, Dates, PostgresPricingStore, PricingService};
use crate::{db, testing};

async fn draft_listing(pool: &PgPool, title: &str) -> (Uuid, Uuid) {
    let host_id = testing::signed_up_account(pool).await;
    let listing = ListingService::new(Arc::new(PostgresListingStore::new(pool.clone())))
        .create_listing(
            host_id,
            CreateListingInput {
                title: title.to_owned(),
                description: "A complete listing used by the booking database tests.".to_owned(),
                address: Address {
                    line1: format!("1 Test Way {}", testing::unique_street_code()),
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
        .expect("create listing");
    (host_id, listing.id)
}

async fn publish(pool: &PgPool, host_id: Uuid, listing_id: Uuid) {
    let mut tx = db::user_tx(pool, host_id).await.unwrap();
    sqlx::query("UPDATE app.listings SET status = 'published' WHERE id = $1")
        .bind(listing_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
}

async fn set_price(pool: &PgPool, host_id: Uuid, listing_id: Uuid, cents: i64) {
    PostgresListingStore::new(pool.clone())
        .set_price(host_id, listing_id, cents)
        .await
        .expect("set price");
}

async fn priced_listing(pool: &PgPool, title: &str) -> (Uuid, Uuid) {
    let (host_id, listing_id) = draft_listing(pool, title).await;
    publish(pool, host_id, listing_id).await;
    set_price(pool, host_id, listing_id, 20_000).await;
    (host_id, listing_id)
}

fn service(pool: &PgPool) -> BookingService {
    BookingService::new(Arc::new(PostgresBookingStore::new(pool.clone())))
}

fn input(listing_id: Uuid, from: u64, nights: u64) -> CreateBookingInput {
    let starts_on = later(today(), from);
    CreateBookingInput {
        listing_id,
        starts_on,
        ends_on: later(starts_on, nights),
        expected_total_cents: None,
        can_take_payment: false,
    }
}

#[tokio::test]
async fn concurrent_booking_attempts_only_one_wins() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let (host_id, listing_id) = draft_listing(&pool, "Concurrency Test House").await;
    publish(&pool, host_id, listing_id).await;

    let service = service(&pool);
    let mut guests = Vec::new();
    for _ in 0..5 {
        guests.push(testing::signed_up_account(&pool).await);
    }
    let outcomes = futures_util::future::join_all(
        guests
            .iter()
            .map(|guest| service.create_booking(*guest, input(listing_id, 7, 3))),
    )
    .await;

    let succeeded = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
    let overlapped = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, Err(Error::BookingOverlaps)))
        .count();
    assert_eq!((succeeded, overlapped), (1, 4), "{outcomes:?}");
}

#[tokio::test]
async fn non_overlapping_bookings_both_succeed() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let (host_id, listing_id) = draft_listing(&pool, "Back To Back House").await;
    publish(&pool, host_id, listing_id).await;
    for from in [30, 33] {
        let guest = testing::signed_up_account(&pool).await;
        service(&pool)
            .create_booking(guest, input(listing_id, from, 3))
            .await
            .expect("back to back bookings succeed");
    }
}

#[tokio::test]
async fn one_guest_cannot_race_two_trips_onto_the_same_dates() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let mut places = Vec::new();
    for _ in 0..4 {
        let (host_id, listing_id) = draft_listing(&pool, "One Trip House").await;
        publish(&pool, host_id, listing_id).await;
        places.push(listing_id);
    }
    let store = PostgresBookingStore::new(pool.clone());
    let service = service(&pool);
    let guest_id = testing::signed_up_account(&pool).await;
    let outcomes = futures_util::future::join_all(
        places
            .iter()
            .map(|place| service.create_booking(guest_id, input(*place, 40, 3))),
    )
    .await;

    let mut created = 0;
    for outcome in outcomes {
        match outcome {
            Ok(_) => created += 1,
            Err(Error::TripOverlaps) => {}
            Err(error) => panic!("unexpected error: {error}"),
        }
    }
    assert_eq!(created, 1);

    service
        .create_booking(guest_id, input(places[0], 43, 2))
        .await
        .expect("checking in on the checkout day works");
    assert_eq!(store.list_for_guest(guest_id).await.unwrap().len(), 2);
    let stay = input(places[0], 40, 3);
    let overlapping = store
        .list_overlapping(guest_id, stay.starts_on, stay.ends_on)
        .await
        .unwrap();
    assert_eq!(overlapping.len(), 1);
}

#[tokio::test]
async fn requests_are_listed_decided_and_cancelled_by_the_right_account() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let (host_id, listing_id) = priced_listing(&pool, "Decision House").await;
    let guest_id = testing::signed_up_account(&pool).await;
    let stranger = testing::signed_up_account(&pool).await;
    let store = PostgresBookingStore::new(pool.clone());
    let bookings = service(&pool).with_details(Arc::new(store.clone()));

    let own = bookings
        .create_booking(host_id, input(listing_id, 12, 2))
        .await;
    assert!(matches!(own, Err(Error::OwnListing)), "{own:?}");
    let first = bookings
        .create_booking(guest_id, input(listing_id, 12, 2))
        .await
        .unwrap();
    let second = bookings
        .create_booking(guest_id, input(listing_id, 20, 2))
        .await
        .unwrap();

    assert_eq!(
        store.list_requests_for_host(host_id).await.unwrap().len(),
        2
    );
    assert!(store.list_for_host(host_id).await.unwrap().is_empty());
    assert!(matches!(
        store.get(stranger, first.id).await,
        Err(Error::BookingNotFound)
    ));
    assert!(matches!(
        bookings.decline(stranger, first.id, "").await,
        Err(Error::BookingNotFound)
    ));
    assert!(matches!(
        store.cancel_by_guest(stranger, first.id).await,
        Err(Error::BookingNotFound)
    ));

    let approved = bookings.approve(host_id, first.id).await.unwrap();
    assert_eq!(approved.booking.status, Status::Confirmed);
    assert!(approved.booking.decided_at.is_some());
    assert_eq!((approved.nights, approved.total_cents), (2, 40_000));
    assert!(matches!(
        bookings.decline(host_id, first.id, "").await,
        Err(Error::NotAwaitingApproval)
    ));
    assert!(matches!(
        store.cancel_by_guest(guest_id, first.id).await,
        Err(Error::NotCancellable)
    ));

    let declined = bookings
        .decline(host_id, second.id, "Away that week.")
        .await
        .unwrap();
    assert_eq!(declined.decline_reason, "Away that week.");
    assert_eq!(store.list_for_host(host_id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn date_prices_are_quoted_locked_and_charged() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let (host_id, listing_id) = priced_listing(&pool, "Date Price House").await;
    let guest_id = testing::signed_up_account(&pool).await;
    let prices = PricingService::new(Arc::new(PostgresPricingStore::new(pool.clone())));
    let day = later(today(), 60);
    let second_night = Dates {
        from: later(day, 1),
        to: later(day, 2),
    };
    let price = |price_cents| Change {
        dates: second_night,
        price_cents: Some(price_cents),
        minimum_nights: None,
    };

    assert!(matches!(
        prices.set_rates(guest_id, listing_id, price(35_000)).await,
        Err(pricing::Error::NotListingOwner)
    ));
    let mut tx = db::user_tx(&pool, guest_id).await.unwrap();
    let written = sqlx::query(
        "INSERT INTO app.listing_night_rates (listing_id, night, price_cents) VALUES ($1, $2, 100)",
    )
    .bind(listing_id)
    .bind(day)
    .execute(&mut *tx)
    .await;
    assert!(written.is_err(), "the database let a guest write a price");
    drop(tx);
    prices
        .set_rates(host_id, listing_id, price(35_000))
        .await
        .unwrap();

    let stay = Dates {
        from: day,
        to: later(day, 3),
    };
    let quote = prices.quote(listing_id, stay).await.unwrap();
    assert_eq!((quote.stay_cents, quote.total_cents), (75_000, 75_000));
    assert_eq!(quote.nights.len(), 3);
    assert_eq!(quote.nights[1].price_cents, 35_000);

    let store = PostgresBookingStore::new(pool.clone());
    let bookings = service(&pool);
    let mut request = input(listing_id, 60, 3);
    request.expected_total_cents = Some(60_000);
    let stale = bookings.create_booking(guest_id, request).await;
    assert!(
        matches!(
            stale,
            Err(Error::PriceChanged {
                total_cents: 75_000
            })
        ),
        "{stale:?}"
    );
    request.expected_total_cents = Some(quote.total_cents);
    let booking = bookings.create_booking(guest_id, request).await.unwrap();
    prices
        .set_rates(host_id, listing_id, price(90_000))
        .await
        .unwrap();

    let detail = store.get(guest_id, booking.id).await.unwrap();
    assert_eq!((detail.stay_cents, detail.total_cents), (75_000, 75_000));

    let arrival = later(day, 10);
    prices
        .set_rates(
            host_id,
            listing_id,
            Change {
                dates: Dates {
                    from: arrival,
                    to: later(arrival, 1),
                },
                price_cents: None,
                minimum_nights: Some(3),
            },
        )
        .await
        .unwrap();
    let other = testing::signed_up_account(&pool).await;
    let short = bookings
        .create_booking(other, input(listing_id, 70, 2))
        .await;
    assert!(
        matches!(short, Err(Error::StayTooShort(3))),
        "the arrival date minimum was ignored: {short:?}"
    );

    let cleared = prices
        .set_rates(
            host_id,
            listing_id,
            Change {
                dates: Dates {
                    from: day,
                    to: later(arrival, 1),
                },
                price_cents: None,
                minimum_nights: None,
            },
        )
        .await
        .unwrap();
    assert!(cleared.rates.is_empty());
    assert_eq!(cleared.base_price_cents, 20_000);
}

#[tokio::test]
async fn a_price_change_after_the_request_does_not_change_what_the_guest_pays() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let (host_id, listing_id) = priced_listing(&pool, "Locked Price House").await;
    let store = PostgresBookingStore::new(pool.clone());
    let guest_id = testing::signed_up_account(&pool).await;
    let listing_store = Arc::new(PostgresListingStore::new(pool.clone()));
    let listing_service =
        ListingService::new(listing_store.clone()).with_media(listing_store, None);

    assert!(matches!(
        listing_service
            .set_minimum_nights(guest_id, listing_id, 5)
            .await,
        Err(listings::Error::NotListingOwner)
    ));
    let setup = listing_service
        .set_minimum_nights(host_id, listing_id, 3)
        .await
        .unwrap();
    assert_eq!(setup.minimum_nights, 3);
    let short = service(&pool)
        .create_booking(guest_id, input(listing_id, 40, 2))
        .await;
    assert!(matches!(short, Err(Error::StayTooShort(3))), "{short:?}");
    listing_service
        .set_minimum_nights(host_id, listing_id, 2)
        .await
        .unwrap();
    let booking = service(&pool)
        .create_booking(guest_id, input(listing_id, 40, 2))
        .await
        .unwrap();
    set_price(&pool, host_id, listing_id, 35_000).await;

    let detail = store.get(guest_id, booking.id).await.unwrap();
    assert_eq!(
        (detail.nightly_price_cents, detail.total_cents),
        (20_000, 40_000)
    );
}

struct FixedTier(Tier);

#[async_trait]
impl TierResolver for FixedTier {
    async fn tier_of(&self, _: Uuid) -> Result<Tier, host_discounts::Error> {
        Ok(self.0)
    }
}

#[tokio::test]
async fn a_host_funded_discount_is_quoted_locked_and_stored() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let (host_id, listing_id) = priced_listing(&pool, "Discount House").await;
    let guest_id = testing::signed_up_account(&pool).await;
    let discounts = Arc::new(HostDiscountService::new(
        Arc::new(PostgresHostDiscountStore::new(pool.clone())),
        Arc::new(FixedTier(Tier::Great)),
    ));
    let other_host = testing::signed_up_account(&pool).await;

    assert_eq!(discounts.tiers(host_id).await.unwrap().tiers[2].percent, 10);
    let changes =
        [("new", 0), ("good", 5), ("great", 12), ("top", 20)].map(|(tier, percent)| TierChange {
            tier: tier.to_owned(),
            percent,
        });
    discounts.set_tiers(host_id, &changes).await.unwrap();
    let saved = discounts.tiers(host_id).await.unwrap();
    assert_eq!((saved.tiers[2].percent, saved.tiers[3].percent), (12, 20));
    assert_eq!(
        discounts.tiers(other_host).await.unwrap().tiers[2].percent,
        10
    );

    let mut tx = db::user_tx(&pool, other_host).await.unwrap();
    let visible: i64 =
        sqlx::query_scalar("SELECT count(*) FROM app.host_discount_tiers WHERE host_id = $1")
            .bind(host_id)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(visible, 0);
    sqlx::query("UPDATE app.host_discount_tiers SET percent = 0 WHERE host_id = $1")
        .bind(host_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let mut tx = db::user_tx(&pool, other_host).await.unwrap();
    let written = sqlx::query(
        "INSERT INTO app.host_discount_tiers (host_id, tier, percent) VALUES ($1, 'good', 1)",
    )
    .bind(host_id)
    .execute(&mut *tx)
    .await;
    assert!(written.is_err(), "an account wrote another host's tiers");
    drop(tx);

    let day = later(today(), 40);
    let stay = Dates {
        from: day,
        to: later(day, 3),
    };
    let prices = PricingService::new(Arc::new(PostgresPricingStore::new(pool.clone())))
        .with_discounts(discounts.clone());
    let quote = prices
        .quote_for_guest(guest_id, listing_id, stay)
        .await
        .unwrap();
    assert_eq!(quote.guest_tier, "great");
    assert_eq!(quote.discount_percent, 12);
    assert_eq!(quote.stay_before_discount_cents, 60_000);
    assert_eq!(quote.discount_cents, 7_200);
    assert_eq!((quote.stay_cents, quote.total_cents), (52_800, 52_800));
    let plain = prices.quote(listing_id, stay).await.unwrap();
    assert_eq!((plain.discount_cents, plain.total_cents), (0, 60_000));
    assert_eq!(plain.guest_tier, "");

    let store = PostgresBookingStore::new(pool.clone());
    let mut request = input(listing_id, 40, 3);
    request.expected_total_cents = Some(quote.total_cents);
    let booking = service(&pool)
        .with_discounts(discounts)
        .create_booking(guest_id, request)
        .await
        .unwrap();

    let mut tx = db::user_tx(&pool, guest_id).await.unwrap();
    let row = sqlx::query(
        "SELECT discount_percent, discount_cents, stay_cents FROM app.bookings WHERE id = $1",
    )
    .bind(booking.id)
    .fetch_one(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        [0, 1, 2].map(|column| row.get::<i32, _>(column)),
        [12, 7_200, 52_800]
    );
    for (actor, role) in [(guest_id, Role::Guest), (host_id, Role::Host)] {
        let detail = store.get(actor, booking.id).await.unwrap();
        assert_eq!(detail.role, role);
        assert_eq!((detail.stay_cents, detail.total_cents), (52_800, 52_800));
        assert_eq!(detail.booking.discount_percent, 12);
        assert_eq!(detail.discount_cents, 7_200);
        assert_eq!(detail.stay_before_discount_cents, 60_000);
    }
}

#[tokio::test]
async fn the_database_never_discounts_a_hosts_own_booking() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let Some(admin) = testing::superuser_pool().await else {
        return;
    };
    let (host_id, listing_id) = draft_listing(&pool, "Own Discount House").await;
    set_price(&pool, host_id, listing_id, 20_000).await;
    let day = later(today(), 50);
    let row = sqlx::query(
        "INSERT INTO app.bookings (id, listing_id, guest_id, status, starts_on, ends_on, created_at, discount_percent)
		VALUES ($1, $2, $3, 'requested', $4, $5, now(), 15)
		RETURNING discount_percent, discount_cents",
    )
    .bind(Uuid::new_v4())
    .bind(listing_id)
    .bind(host_id)
    .bind(day)
    .bind(later(day, 2))
    .fetch_one(&admin)
    .await
    .unwrap();
    assert_eq!([0, 1].map(|column| row.get::<i32, _>(column)), [0, 0]);
}

#[tokio::test]
async fn racing_requests_cannot_pass_the_open_request_limit() {
    let Some(pool) = testing::pool().await else {
        return;
    };
    let (_, listing_id) = priced_listing(&pool, "Open Request Limit House").await;
    let guest = testing::signed_up_account(&pool).await;
    let service = service(&pool);

    let outcomes = futures_util::future::join_all(
        (0..8).map(|stay| service.create_booking(guest, input(listing_id, 10 + stay * 5, 2))),
    )
    .await;

    let succeeded = outcomes.iter().filter(|outcome| outcome.is_ok()).count();
    let refused = outcomes
        .iter()
        .filter(|outcome| matches!(outcome, Err(Error::TooManyOpenRequests)))
        .count();
    assert_eq!((succeeded, refused), (5, 3), "{outcomes:?}");
}
